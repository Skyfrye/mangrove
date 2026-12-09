//! The colour of a presented frame without the title's interface, for
//! frame generation's UI exclusion (`LARP_FG_HUDLESS`; on under Streamline's
//! DLSS-G unless set otherwise).
//!
//! Where the title presents its interface as a plane of its own
//! (`crate::planes`), frame generation already works on the picture alone
//! (`crate::dlssfg`). Where it presents one plane, it draws its interface
//! into a target of its own and lays it over the frame's colour with one
//! fullscreen triangle of a known pipeline ([`INTERFACE_COMPOSITE`]), the
//! frame's last draw into the texture it presents: then the picture frame
//! generation is given has the interface in it, and the interface is moved
//! with the scene in the generated frames (the HUD wobbles). With this on,
//! the texture as it is just before that draw, the frame without the
//! interface, is copied into a texture of ours, in the title's list in front
//! of the draw, and the present after that list's submission hands the copy
//! to the generator as its colour without the interface (DLSS-G's
//! `HUDLess`, through Streamline; FSR's `hudless`).
//!
//! A copy is recorded by [`before_target_draw`], called from `crate::draw`
//! before a draw into a single colour target with no depth, while frame
//! generation is on ([`wanted`]): the target is one the title presents
//! ([`SHOWN`]) and the draw is the interface composite (`triangle`: one
//! triangle, one instance). The copy's barriers go from and back to the
//! layout a barrier of the title's in the same list left the target in
//! (`crate::host::HostList::stated_layout`); where the list has none, no
//! copy is made (the layout the list starts it in is only known at its
//! submission). One copy a list ([`crate::host::HostList::hudless`]); a
//! list that recorded one has it taken at its submission ([`submitted`],
//! from `crate::host`), and the present of its target ([`presented`], from
//! `crate::dlssfg`) takes the first copy submitted for it since the
//! target's last present. Streamline's DLSS-G gets it as the `HUDLess`
//! colour it is given already (there the picture copied at the present,
//! which has the interface in it where the interface is no plane); FSR's
//! as its `hudless` input.
//!
//! From larp-amd d2a20dea (larp-amd-fix), a port of gamingwithhomie/larp
//! 0739949 (SophieTheDoe, PR #84) and 334be94 (gamingwithhomie, the
//! `LARP_FG_HUDLESS` switch); there on by default. Here it is on under
//! Streamline's DLSS-G by default (the NVIDIA path that generated the
//! interface otherwise) and off for FSR, where a report of a hang at a
//! cutscene's start with it on kept it off. `LARP_FG_HUDLESS=0` turns it off
//! anywhere; `=1` turns it on for every generator.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;

/// The title's interface composite where the interface is no plane of the
/// present: one triangle that blends the interface target over the frame's
/// colour, the frame's last draw into the texture it presents. Its two
/// shaders' hashes (`crate::pipeline` `Shader::hash`).
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// `LARP_FG_HUDLESS`, as set: `1` (or `on`) captures the colour without the
/// interface, any other value does not; `None` when unset.
fn set_switch() -> Option<bool> {
    static SET: OnceLock<Option<bool>> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("LARP_FG_HUDLESS").ok().map(|v| matches!(v.trim(), "1" | "on"));
        tracing::info!(
            set = ?set,
            "frame generation: the colour without the title's interface is copied in front of its interface \
             composite and given to Streamline's DLSS-G (unset: on under Streamline; LARP_FG_HUDLESS=0 off)"
        );
        set
    })
}

/// Whether the capture is on. Set, as `LARP_FG_HUDLESS` says. Unset, on
/// while Streamline's DLSS-G presents (it generates the interface along
/// with the scene otherwise: larpcity/larp #3369, #1971); off for the other
/// generators, as before (a report of a hang at a cutscene's start with it
/// on, AMD, FSR frame generation).
fn enabled() -> bool {
    set_switch().unwrap_or_else(crate::dlssfg::streamline_presenting)
}

/// Whether draws are looked at for the colour without the interface: the
/// capture is on and frame generation is on (`crate::dlssfg`).
#[inline]
pub(crate) fn wanted() -> bool {
    crate::dlssfg::generated_each() != 0 && enabled()
}

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// A copy of a presented texture taken in front of the interface composite.
struct Copied {
    id: u64,
    /// The host texture copied (its address).
    target: usize,
    texture: ID3D12Resource,
}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// The textures the copies go to in turn (a present reads one while later
/// lists may already be recorded), with their size and format.
struct Textures {
    size: [u32; 2],
    format: i32,
    textures: [ID3D12Resource; 4],
}

static TEXTURES: Mutex<Option<Textures>> = Mutex::new(None);

// Since the last line about it (every ten seconds): copies recorded,
// presents tagged with one, presents with frame generation on that had
// none, composite draws, those after a copy in their list, draws of other
// pipelines into a presented texture, copies with no free texture,
// composites in a list that stated no layout for the target, copies in
// lists not run.
static COUNTS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const COPIES: usize = 0;
const TAGGED: usize = 1;
const MISSING: usize = 2;
const COMPOSITES: usize = 3;
const AGAIN: usize = 4;
const OTHERS: usize = 5;
const BUSY: usize = 6;
const NO_LAYOUT: usize = 7;
const NOT_RUN: usize = 8;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a pipeline with shaders `hashes` drawing `triangle` (one
/// triangle, one instance) is the interface composite.
fn composite<'a>(hashes: impl Iterator<Item = &'a str> + Clone, triangle: bool) -> bool {
    triangle
        && INTERFACE_COMPOSITE
            .iter()
            .all(|hash| hashes.clone().any(|h| h == *hash))
}

/// Before a draw of title pipeline `pipeline` into `target` alone (no
/// depth), with frame generation: if `target` is a texture the title
/// presents and the draw is its interface composite
/// ([`INTERFACE_COMPOSITE`]; `triangle`: one triangle, one instance), the
/// target as it is now, the frame without the interface, is copied into a
/// texture of ours, recorded into `list` in front of the draw; the present
/// after the list's submission takes it as the colour without the
/// interface. One copy a list. Other pipelines that draw into a presented
/// texture are named in the log once each with their shader hashes (up to
/// 24): the interface is in the copy if one of them draws it before the
/// composite, and the hashes say whether the composite's are still
/// [`INTERFACE_COMPOSITE`]'s.
pub(crate) fn before_target_draw(list: &HostList, target: This, pipeline: This, triangle: bool) {
    let Some(texture) = crate::resource::host_resource(target) else {
        return;
    };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown) {
        return;
    }
    let hashes = crate::pipeline::shader_hashes(pipeline);
    if !composite(hashes.clone(), triangle) {
        COUNTS[OTHERS].fetch_add(1, Ordering::Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = pipeline as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            let hashes: Vec<&str> = hashes.collect();
            tracing::info!(
                triangle,
                hashes = ?hashes,
                after_the_copy_in_its_list = list.hudless() != 0,
                "frame generation: this pipeline draws into the texture the title presents (an interface drawn \
                 here before the interface composite would be in the colour without the interface)"
            );
        }
        return;
    }
    COUNTS[COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if list.hudless() != 0 {
        COUNTS[AGAIN].fetch_add(1, Ordering::Relaxed);
        return;
    }
    // The target's host copy and the layout a barrier of the title's in
    // this list left it in: the copy's barriers go from and back to it.
    let Some(host_texture) = crate::resource::host_copy(target) else {
        return;
    };
    let Some(layout) = list
        .stated_layout(&host_texture)
        .filter(|&l| l != crate::barriers::LAYOUT_UNDEFINED)
    else {
        COUNTS[NO_LAYOUT].fetch_add(1, Ordering::Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(
                "frame generation: no barrier of the title's in the interface composite's list states the \
                 presented texture's layout (or it has more than one subresource); no colour without the \
                 interface is copied there (said once; counted)"
            );
        }
        return;
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(copy) = texture_for(texture, id) else {
        return;
    };
    // To a layout that holds the copy's read, the copy, back to the layout
    // the draw finds it in.
    let [to, back] = crate::barriers::around(
        texture,
        crate::barriers::WHOLE,
        layout,
        crate::barriers::ACCESS_COPY_SOURCE,
    );
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&to));
    // SAFETY: an open list; the source is in a copy-source layout in it,
    // ours is a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(&copy, texture) };
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&back));
    list.keep(&copy);
    // The host copy outlives the title's release of its resource until the
    // list has run.
    list.hold(Box::new(host_texture));
    let mut pending = lock(&PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied {
        id,
        target: shown,
        texture: copy,
    });
    drop(pending);
    list.mark_hudless(id);
    COUNTS[COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        // SAFETY: a live texture.
        let desc = unsafe { texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            layout,
            "frame generation: the colour without the interface is copied in front of the title's interface \
             composite (first time)"
        );
    }
}

/// One of the four textures the colour without the interface is copied to
/// (the first of them, from `id` on, that no pending or submitted copy
/// still names), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown, or all four
/// are in use.
fn texture_for(target: &ID3D12Resource, id: u64) -> Option<ID3D12Resource> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let Some(format) = crate::host::swap_format(desc.Format).filter(|_| plain) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the interface; \
                 none is given (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut slot = lock(&TEXTURES);
    if slot
        .as_ref()
        .is_none_or(|t| t.size != size || t.format != format.0)
    {
        let mut ours = desc;
        ours.Format = format;
        ours.Flags = D3D12_RESOURCE_FLAG_NONE;
        ours.Alignment = 0;
        let textures = (0..4)
            .map(|_| crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST))
            .collect::<Option<Vec<_>>>()?;
        let textures: [ID3D12Resource; 4] = textures.try_into().ok()?;
        // The ones before are held by the lists and presents that name them.
        *slot = Some(Textures {
            size,
            format: format.0,
            textures,
        });
    }
    let textures = &slot.as_ref()?.textures;
    // A texture a copy still to be presented names is not written over.
    let pending = lock(&PENDING);
    let submitted = lock(&SUBMITTED);
    let busy = |t: &ID3D12Resource| {
        let at = t.as_raw() as usize;
        pending
            .iter()
            .chain(submitted.iter())
            .any(|c| c.texture.as_raw() as usize == at)
    };
    for i in 0..4 {
        let pick = (id as usize + i) % 4;
        if !busy(&textures[pick]) {
            return Some(textures[pick].clone());
        }
    }
    drop((pending, submitted));
    COUNTS[BUSY].fetch_add(1, Ordering::Relaxed);
    None
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn submitted(id: u64) {
    if id == 0 {
        return;
    }
    let copied = {
        let mut pending = lock(&PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// A host list that recorded copy `id` was not run (given back with
/// nothing recorded since): its copy is no one's.
pub(crate) fn not_run(id: u64) {
    if id == 0 {
        return;
    }
    lock(&PENDING).retain(|c| c.id != id);
    COUNTS[NOT_RUN].fetch_add(1, Ordering::Relaxed);
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface (in the copy
/// destination state). Called for every present, frame generation or not:
/// a copy is never left for a later frame's present to take. Nothing with
/// `LARP_FG_HUDLESS` off.
pub(crate) fn presented(shown: &ID3D12Resource) -> Option<ID3D12Resource> {
    if !enabled() {
        return None;
    }
    let shown_at = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown_at) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()]
            .store(shown_at, Ordering::Relaxed);
    }
    let first = {
        let mut submitted = lock(&SUBMITTED);
        if submitted.is_empty() && !wanted() {
            return None;
        }
        let first = submitted
            .iter()
            .position(|c| c.target == shown_at)
            .map(|i| submitted.remove(i));
        submitted.retain(|c| c.target != shown_at);
        first
    };
    if first.is_some() {
        COUNTS[TAGGED].fetch_add(1, Ordering::Relaxed);
    } else if wanted() {
        COUNTS[MISSING].fetch_add(1, Ordering::Relaxed);
    }
    // Every ten seconds: where the copies stand.
    static REPORT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut report = lock(&REPORT);
    let now = std::time::Instant::now();
    if report.is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(10)) {
        *report = Some(now);
        drop(report);
        let take = |n: usize| COUNTS[n].swap(0, Ordering::Relaxed);
        tracing::debug!(
            copies = take(COPIES),
            tagged = take(TAGGED),
            missing = take(MISSING),
            composites = take(COMPOSITES),
            again = take(AGAIN),
            others = take(OTHERS),
            busy = take(BUSY),
            no_layout = take(NO_LAYOUT),
            not_run = take(NOT_RUN),
            "frame generation: copies of the colour without the interface, last ten seconds"
        );
    }
    first.map(|c| c.texture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_composite_is_its_two_shaders_drawing_one_triangle() {
        let [a, b] = INTERFACE_COMPOSITE;
        assert!(composite([a, b].into_iter(), true));
        assert!(composite([b, a].into_iter(), true));
        assert!(!composite([a, b].into_iter(), false), "not one triangle");
        assert!(!composite([a, "0123456789abcdef"].into_iter(), true));
        assert!(!composite([a].into_iter(), true));
        assert!(!composite(std::iter::empty(), true));
    }
}
