//! `LARP_PSO_DEDUP` (off by default): one host pipeline, and one host root
//! signature, for title pipelines whose host description is the same.
//!
//! A title pipeline has its own key (`make::key_of`: the containers'
//! hashes and the title's state), and each key gets a host pipeline of its
//! own. Two keys can still give the same host description: containers
//! apart only by bytes the translator does not read give the same host
//! code, and states apart only by what the host is not given (a depth bias
//! the draws set) give the same host state. Their blob on disk already has
//! one name (`blobs::name`: a hash of the root signature, the code and the
//! state as the host is given them). In the title's blob folder of
//! 2026-12-15, 84,564 keys have 75,266 names: 9,298 host pipelines (11.0 %)
//! are a second object for a description that has one.
//!
//! The host's runtime hands out one object for two identical root
//! signatures and does not for two identical pipelines (measured by
//! `crate::indirect`'s probe test on D3D12Core of Windows 10.0.26300). So a
//! bind that goes from one such pipeline to its twin sets the pipeline
//! again (`crate::draw`'s `bind` goes by the host object).
//!
//! - unset: nothing here runs past one read of the mode.
//! - `count`: nothing is shared. Counted: pipelines made whose name one
//!   alive has, root signatures made twice, and in `bind` the pipeline and
//!   root signature sets that would not be made were they shared.
//! - `1`: [`shared`] gives a pipeline alive under the same name in place of
//!   a creation, and [`root`] the root signature made from the same bytes.
//!   Every title pipeline keeps its own `HostPipeline` (its stages, its
//!   programs' hashes, its bias): only the two host objects are one.
//!
//! A shared pipeline lives while one of its sharers does: each
//! `HostPipeline` holds its own reference, as before, and the table here
//! one more, let go with the last sharer ([`released`], from
//! `host::Alive`'s drop). Root signatures are kept for the run (they hold
//! no code; the runtime keeps the identical ones as one already).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::{ID3D12PipelineState, ID3D12RootSignature};
use windows::core::Interface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Count,
    Share,
}

fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("1") => Mode::Share,
        Some("count") => Mode::Count,
        _ => Mode::Off,
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static MODE_FOR_TEST: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

/// `LARP_PSO_DEDUP`, read once.
pub(crate) fn mode() -> Mode {
    #[cfg(test)]
    if let Some(mode) = MODE_FOR_TEST.get() {
        return mode;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var("LARP_PSO_DEDUP").ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                "LARP_PSO_DEDUP: title pipelines with the same host description (count: counted, nothing shared; 1: \
                 they share one host pipeline and one host root signature)"
            );
        }
        mode
    })
}

/// What the sharers of each name hold: `T` is the host object.
struct Shares<T> {
    by_name: HashMap<String, (T, u32)>,
}

impl<T: Clone> Shares<T> {
    /// The object alive under `name`, with one more sharer.
    fn get(&mut self, name: &str) -> Option<T> {
        let (object, sharers) = self.by_name.get_mut(name)?;
        *sharers += 1;
        Some(object.clone())
    }

    /// `made` under `name` with its first sharer; or, if another thread made
    /// one of this name meanwhile, that one with one more sharer (`made` is
    /// then let go by the caller's drop of it). Whether it was the other.
    fn put(&mut self, name: &str, made: T) -> (T, bool) {
        if let Some(other) = self.get(name) {
            return (other, true);
        }
        self.by_name.insert(name.to_owned(), (made.clone(), 1));
        (made, false)
    }

    /// One sharer of `name` less; the table's own reference is given back
    /// with the last.
    fn release(&mut self, name: &str) -> Option<T> {
        let (_, sharers) = self.by_name.get_mut(name)?;
        *sharers -= 1;
        if *sharers == 0 {
            return self.by_name.remove(name).map(|(object, _)| object);
        }
        None
    }
}

/// A host object in a table of the process.
struct Free<T>(T);
// SAFETY: D3D12 pipeline states and root signatures are immutable and
// free-threaded.
unsafe impl<T> Send for Free<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for Free<T> {}
impl<T: Clone> Clone for Free<T> {
    fn clone(&self) -> Self {
        Free(self.0.clone())
    }
}

/// `1`: the pipelines alive, by blob name.
static PIPELINES: Mutex<Option<Shares<Free<ID3D12PipelineState>>>> = Mutex::new(None);
/// `count`: per blob name, how many pipelines are alive and the address of
/// the first.
static SEEN: Mutex<Option<HashMap<String, (u32, usize)>>> = Mutex::new(None);
/// `1`: the root signatures made, by the hash of their serialized bytes.
/// `count`: the address each was made at.
static ROOTS: Mutex<Option<HashMap<[u8; 32], (Option<Free<ID3D12RootSignature>>, usize)>>> = Mutex::new(None);
/// `count`: what description each host object alive has (the first 8 bytes
/// of its name, or of its bytes' hash), by address: [`set_seen`].
static IDS: RwLock<Option<HashMap<usize, u64>>> = RwLock::new(None);

const MADE: usize = 0;
/// Made (or asked for) with one of the same name alive.
const TWINS: usize = 1;
/// Of those, the ones the host gave at the address of the one alive.
const HOST_SAME: usize = 2;
/// Sets in `bind`, and those between two objects of one description.
const SETS: usize = 3;
const SETS_SAME: usize = 4;
/// [`MADE`] and the others but [`SETS`], for pipelines then root signatures.
static COUNTS: [[AtomicU64; 5]; 2] = [const { [const { AtomicU64::new(0) }; 5] }; 2];
/// [`SETS`] of pipelines and of root signatures: counted at every one of
/// every recording thread (`LARP_COUNT_APART`).
static SET: crate::recordcpu::Apart<2> = crate::recordcpu::Apart::new();
const PIPELINE: usize = 0;
const ROOT: usize = 1;

thread_local! {
    /// The name (and with `count` the address) of the pipeline [`shared`]
    /// or [`made`] last gave on this thread, until the `HostPipeline` made
    /// of it takes it ([`taken`]).
    static GIVEN: std::cell::RefCell<Option<Box<(String, usize)>>> = const { std::cell::RefCell::new(None) };
}

/// Before a creation on this thread (`blobs::pipeline`): a pipeline given
/// here that no `HostPipeline` took is no one's.
pub(crate) fn begin() {
    if mode() == Mode::Off {
        return;
    }
    if let Some(left) = GIVEN.take() {
        released(&left);
    }
}

/// With `1`: the pipeline alive under `name`, in place of a creation.
pub(crate) fn shared(name: &str) -> Option<ID3D12PipelineState> {
    if mode() != Mode::Share {
        return None;
    }
    let pso = PIPELINES.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.get(name)?.0;
    COUNTS[PIPELINE][TWINS].fetch_add(1, Relaxed);
    GIVEN.set(Some(Box::new((name.to_owned(), 0))));
    Some(pso)
}

/// `pso` was created under `name`: itself, or with `1` the one another
/// thread made under that name meanwhile.
pub(crate) fn made(name: &str, pso: ID3D12PipelineState) -> ID3D12PipelineState {
    match mode() {
        Mode::Off => pso,
        Mode::Count => {
            let address = pso.as_raw() as usize;
            COUNTS[PIPELINE][MADE].fetch_add(1, Relaxed);
            {
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                let (alive, first) = seen.get_or_insert_with(HashMap::new).entry(name.to_owned()).or_insert((0, address));
                if *alive == 0 {
                    *first = address;
                } else {
                    COUNTS[PIPELINE][TWINS].fetch_add(1, Relaxed);
                    if *first == address {
                        COUNTS[PIPELINE][HOST_SAME].fetch_add(1, Relaxed);
                    }
                }
                *alive += 1;
            }
            IDS.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(address, id(name.as_bytes()));
            GIVEN.set(Some(Box::new((name.to_owned(), address))));
            pso
        }
        Mode::Share => {
            COUNTS[PIPELINE][MADE].fetch_add(1, Relaxed);
            let (pso, other) = PIPELINES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(|| Shares { by_name: HashMap::new() })
                .put(name, Free(pso));
            if other {
                COUNTS[PIPELINE][TWINS].fetch_add(1, Relaxed);
            }
            GIVEN.set(Some(Box::new((name.to_owned(), 0))));
            pso.0
        }
    }
}

/// The first 8 bytes of a hex name as a number (or of anything else, its
/// hash).
fn id(name: &[u8]) -> u64 {
    std::str::from_utf8(name)
        .ok()
        .and_then(|n| u64::from_str_radix(n.get(..16)?, 16).ok())
        .unwrap_or_else(|| u64::from_le_bytes(blake3::hash(name).as_bytes()[..8].try_into().unwrap()))
}

/// What the `HostPipeline` being made on this thread shares, for its
/// [`released`] (`host::Alive`).
pub(crate) fn taken() -> Option<Box<(String, usize)>> {
    if mode() == Mode::Off {
        return None;
    }
    GIVEN.take()
}

/// A sharer is gone.
pub(crate) fn released(share: &(String, usize)) {
    let (name, address) = share;
    match mode() {
        Mode::Off => {}
        Mode::Count => {
            if let Some(seen) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                && let Some((alive, _)) = seen.get_mut(name)
            {
                *alive = alive.saturating_sub(1);
                if *alive == 0 {
                    seen.remove(name);
                }
            }
            if let Some(ids) = IDS.write().unwrap_or_else(|e| e.into_inner()).as_mut() {
                ids.remove(address);
            }
        }
        Mode::Share => {
            // (the table's reference is dropped outside the lock)
            let last = PIPELINES.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|p| p.release(name));
            drop(last);
        }
    }
}

/// The root signature of the serialized `bytes`: by `create`, or with `1`
/// the one made from the same bytes before.
pub(crate) fn root(
    bytes: &[u8],
    create: impl FnOnce() -> windows::core::Result<ID3D12RootSignature>,
) -> windows::core::Result<ID3D12RootSignature> {
    let mode = mode();
    if mode == Mode::Off {
        return create();
    }
    let key = *blake3::hash(bytes).as_bytes();
    COUNTS[ROOT][MADE].fetch_add(1, Relaxed);
    if mode == Mode::Share
        && let Some((Some(had), _)) = ROOTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|r| r.get(&key))
    {
        COUNTS[ROOT][TWINS].fetch_add(1, Relaxed);
        return Ok(had.0.clone());
    }
    let made = create()?;
    let address = made.as_raw() as usize;
    let mut roots = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
    let roots = roots.get_or_insert_with(HashMap::new);
    match roots.get(&key) {
        // (`1`: another thread made it meanwhile)
        Some((Some(had), _)) => {
            COUNTS[ROOT][TWINS].fetch_add(1, Relaxed);
            return Ok(had.0.clone());
        }
        Some((None, first)) => {
            COUNTS[ROOT][TWINS].fetch_add(1, Relaxed);
            if *first == address {
                COUNTS[ROOT][HOST_SAME].fetch_add(1, Relaxed);
            }
        }
        None => {
            roots.insert(key, ((mode == Mode::Share).then(|| Free(made.clone())), address));
        }
    }
    if mode == Mode::Count {
        IDS.write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(address, u64::from_le_bytes(key[..8].try_into().unwrap()));
    }
    Ok(made)
}

/// `bind` sets a pipeline (or with `root` a root signature) at address
/// `now` on a list that had the one at `had` (0: none). Counted, and with
/// `count` whether the two have one description: a set that sharing takes
/// away.
pub(crate) fn set_seen(root: bool, had: usize, now: usize) {
    let mode = mode();
    if mode == Mode::Off {
        return;
    }
    let counts = &COUNTS[usize::from(root)];
    SET.add(usize::from(root), 1);
    if mode == Mode::Count && had != 0 && had != now {
        let ids = IDS.read().unwrap_or_else(|e| e.into_inner());
        if let Some(ids) = ids.as_ref()
            && let (Some(a), Some(b)) = (ids.get(&had), ids.get(&now))
            && a == b
        {
            counts[SETS_SAME].fetch_add(1, Relaxed);
        }
    }
}

/// For the minute's line (`make::say_every_minute`): the counts so far, and
/// the sets a frame since the line before.
pub(crate) fn line() -> Option<String> {
    let mode = mode();
    if mode == Mode::Off {
        return None;
    }
    static LAST: Mutex<(u64, [[u64; 2]; 2])> = Mutex::new((0, [[0; 2]; 2]));
    let load = |kind: usize, what: usize| if what == SETS { SET.read(kind) } else { COUNTS[kind][what].load(Relaxed) };
    let frame = crate::frame::current();
    let now = [PIPELINE, ROOT].map(|kind| [load(kind, SETS), load(kind, SETS_SAME)]);
    let (frames, since) = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let frames = frame.saturating_sub(last.0).max(1) as f64;
        let since = [PIPELINE, ROOT].map(|kind| [0, 1].map(|i| now[kind][i].saturating_sub(last.1[kind][i]) as f64 / frames));
        *last = (frame, now);
        (frames, since)
    };
    Some(text(mode, [PIPELINE, ROOT].map(|kind| [load(kind, MADE), load(kind, TWINS), load(kind, HOST_SAME)]), frames, since))
}

/// [`line`]'s text: `made` is made, twins and host-same for pipelines then
/// root signatures; `since` the sets and same-description sets a frame.
fn text(mode: Mode, made: [[u64; 3]; 2], frames: f64, since: [[f64; 2]; 2]) -> String {
    let [p, r] = made;
    let [ps, rs] = since;
    match mode {
        Mode::Count => format!(
            "pipeline sharing (LARP_PSO_DEDUP=count, nothing shared): {} host pipelines made, {} of them with the \
             description of one alive (would share; the host gave the same object for {}); {} root signatures made, \
             {} of them a second of their bytes (the host gave the same object for {}); over the last {frames:.0} \
             frames a frame set {:.1} pipelines, {:.1} of them to one of the same description (would go), and {:.1} \
             root signatures, {:.1} of them to one of the same bytes (would go)",
            p[0], p[1], p[2], r[0], r[1], r[2], ps[0], ps[1], rs[0], rs[1]
        ),
        _ => format!(
            "pipeline sharing (LARP_PSO_DEDUP=1): {} host pipelines made, {} more shared one alive; {} root \
             signatures asked for, {} of them shared one made; over the last {frames:.0} frames a frame set {:.1} \
             pipelines and {:.1} root signatures",
            p[0], p[1], r[0], r[1], ps[0], rs[0]
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn the_switch_is_off_unless_it_says_count_or_1() {
        assert_eq!(parse(None), Mode::Off);
        for other in ["", "0", "off", "true", "2", "share"] {
            assert_eq!(parse(Some(other)), Mode::Off, "{other:?}");
        }
        assert_eq!(parse(Some("count")), Mode::Count);
        assert_eq!(parse(Some(" 1 ")), Mode::Share);
    }

    /// Two creations of one name give one object; another name gives another.
    #[test]
    fn two_of_one_name_share_one_object() {
        let mut shares = Shares { by_name: HashMap::new() };
        let first = Arc::new(1);
        assert!(shares.get("a").is_none());
        let (a, other) = shares.put("a", first.clone());
        assert!(!other && Arc::ptr_eq(&a, &first));
        let twin = shares.get("a").expect("alive under its name");
        assert!(Arc::ptr_eq(&twin, &first));
        // Made by another thread meanwhile: the one in the table is given.
        let late = Arc::new(2);
        let (given, other) = shares.put("a", late.clone());
        assert!(other && Arc::ptr_eq(&given, &first));
        let (b, other) = shares.put("b", late.clone());
        assert!(!other && Arc::ptr_eq(&b, &late));
    }

    /// The release of one of two sharers keeps the object; the last
    /// sharer's lets the table's reference go.
    #[test]
    fn a_shared_object_lives_until_its_last_sharer_is_released() {
        let mut shares = Shares { by_name: HashMap::new() };
        let object = Arc::new(());
        let (first, _) = shares.put("a", object.clone());
        let second = shares.get("a").unwrap();
        // The test's, the two sharers' and the table's.
        assert_eq!(Arc::strong_count(&object), 4);
        drop(first);
        assert!(shares.release("a").is_none());
        // The other sharer still has it, and a third still finds it.
        assert_eq!(Arc::strong_count(&object), 3);
        let third = shares.get("a").expect("kept while one sharer lives");
        drop(second);
        assert!(shares.release("a").is_none());
        drop(third);
        // The table's own, given back to be let go.
        assert_eq!(Arc::strong_count(&object), 2);
        drop(shares.release("a").expect("the last sharer"));
        assert_eq!(Arc::strong_count(&object), 1);
        assert!(shares.get("a").is_none());
        assert!(shares.release("a").is_none());
    }

    #[test]
    fn the_lines_say_what_would_go_and_what_went() {
        let count = text(Mode::Count, [[100, 11, 0], [100, 60, 60]], 600.0, [[2665.0, 300.5], [900.0, 0.0]]);
        assert!(count.contains("100 host pipelines made, 11 of them with the description of one alive"), "{count}");
        assert!(count.contains("a frame set 2665.0 pipelines, 300.5 of them to one of the same description"), "{count}");
        let share = text(Mode::Share, [[89, 11, 0], [100, 60, 0]], 600.0, [[2364.5, 0.0], [900.0, 0.0]]);
        assert!(share.contains("89 host pipelines made, 11 more shared one alive"), "{share}");
        assert!(share.contains("a frame set 2364.5 pipelines and 900.0 root signatures"), "{share}");
    }

    /// With the switch off nothing is kept: a pipeline made is given back
    /// as it is, no name is left for a `HostPipeline` to take, and no
    /// creation is replaced. (The objects here are null pointers never
    /// used: only their path through the tables is tested.)
    #[test]
    fn off_keeps_nothing() {
        MODE_FOR_TEST.set(Some(Mode::Off));
        begin();
        assert!(shared("off-test-name").is_none());
        assert!(taken().is_none());
        set_seen(false, 1, 2);
        assert!(line().is_none());
        let mut called = false;
        let made = root(b"off-test-bytes", || {
            called = true;
            Err(windows::core::Error::empty())
        });
        assert!(called && made.is_err());
        MODE_FOR_TEST.set(None);
    }

    /// The names and keys the caches go by are made as before, whatever the
    /// switch says: the values are those of the base (branch perf1215,
    /// 7dc6545), where this test was first run.
    #[test]
    fn the_cache_names_and_keys_are_the_bases_in_every_mode() {
        for mode in [Mode::Off, Mode::Count, Mode::Share] {
            MODE_FOR_TEST.set(Some(mode));
            let name = crate::pipeline::blobs::name("graphics", b"root bytes", &[b"vertex code", b"pixel code"], "state text");
            let compute = crate::pipeline::blobs::name("compute", b"root bytes", &[b"compute code"], "");
            let key = crate::pipeline::make::key_of([("vertex", "0123456789abcdef"), ("pixel", "fedcba9876543210")].into_iter(), None);
            assert_eq!([name.as_str(), compute.as_str(), key.as_str()], ["02e04a91a209e6ab65a7e8a61bfdcaef", "e05aee5da5ef5d6232a7a49359cfbe77", "fcbbf58271757aad7df17350de53915c"], "{mode:?}");
        }
        MODE_FOR_TEST.set(None);
    }

    /// On a device: two creations of one name are two host objects with
    /// the switch off (and with `count`), and one with `1`; the object
    /// outlives the first sharer's release; two identical root signatures
    /// are one object with `1` whatever the runtime does.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn one_name_is_one_host_pipeline_only_with_the_switch_on() {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::core::s;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("D3D12CreateDevice failed");
        let device = device.expect("a device");
        let source = "[numthreads(1,1,1)] void main() {}";
        let mut code: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call.
        unsafe { D3DCompile(source.as_ptr().cast(), source.len(), s!("dedup"), None, None, s!("main"), s!("cs_5_0"), 0, 0, &mut code, None) }
            .expect("compiled");
        let code = code.expect("code");
        let desc = D3D12_ROOT_SIGNATURE_DESC::default();
        let mut blob: Option<ID3DBlob> = None;
        // SAFETY: an empty description; the blobs' bytes are read while the blobs live.
        let (root_bytes, code_bytes) = unsafe {
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).expect("serialized");
            let blob = blob.expect("blob");
            (
                std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec(),
                std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()).to_vec(),
            )
        };
        // SAFETY: the serialized bytes of a root signature.
        let new_root = || root(&root_bytes, || unsafe { device.CreateRootSignature(0, &root_bytes) }).expect("root signature");
        let new_pipeline = |name: &str| {
            let root = new_root();
            crate::pipeline::blobs::pipeline(&device, name, "compute", |_| {
                // SAFETY: the description points at live data.
                unsafe {
                    device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code_bytes.as_ptr().cast(), BytecodeLength: code_bytes.len() },
                        ..Default::default()
                    })
                }
            })
            .expect("pipeline")
        };
        let mut addresses = Vec::new();
        for mode in [Mode::Off, Mode::Count, Mode::Share] {
            MODE_FOR_TEST.set(Some(mode));
            let name = format!("dedup-device-test-{mode:?}");
            let a = new_pipeline(&name);
            let first = taken();
            let b = new_pipeline(&name);
            let second = taken();
            assert_eq!(first.is_some(), mode != Mode::Off);
            assert_eq!(a.as_raw() == b.as_raw(), mode == Mode::Share, "{mode:?}");
            addresses.push(a.as_raw() as usize);
            if mode == Mode::Share {
                assert_eq!(new_root().as_raw(), new_root().as_raw());
                // The first sharer is released (a title pipeline let go):
                // the second still has a live object, and a third shares it.
                let address = a.as_raw();
                drop(a);
                released(&first.unwrap());
                let c = new_pipeline(&name);
                let third = taken().unwrap();
                assert_eq!(c.as_raw(), address);
                // SAFETY: a live pipeline.
                assert!(unsafe { b.GetCachedBlob() }.is_ok());
                released(&second.unwrap());
                released(&third);
                assert!(shared(&name).is_none(), "the table lets go with the last sharer");
            } else {
                first.iter().chain(&second).for_each(|s| released(s));
            }
        }
        MODE_FOR_TEST.set(None);
        println!("addresses: {addresses:x?}");
    }
}
