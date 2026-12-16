//! The inputs of one compute program: a world of seeded random buffers, textures and
//! descriptors laid out as the translated program expects (the layout in `emit/mod.rs`), and
//! the execution of a translation in it on WARP.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use larp_shader::emit::{
    HostShader, MEMORY_FAULTS, MEMORY_PAGES, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, VIEW_INTEGER, VIEW_SIGNED,
};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::dxtext::{Analysis, Props, Site};
use super::plan::{LIST_ENTRIES, Rng, UserPlan};
use super::warp::{self, Warp};
use super::{HEAP_SLOTS, MEMORY_BASE_SLOT};

/// Where the harness keeps the title's own fixed slots (`set_view_title_limit`): the end of
/// the title's slots, the view of title memory in place and the loop report.
pub const TITLE_LIMIT: u32 = HEAP_SLOTS - 4;
pub const HEAP_VIEW_SLOT: u32 = HEAP_SLOTS - 3;
pub const LOOP_REPORT_SLOT: u32 = HEAP_SLOTS - 2;
/// Bytes of a buffer behind a heap view, and of a root view (a root view has no bounds).
const VIEW_BYTES: usize = 16 * 1024;
const ROOT_BYTES: usize = 1 << 20;
// (a probe of `shader-diff mesh` holds its loads from the title's buffers to so many bytes)
const _: () = assert!(VIEW_BYTES >= larp_shader::emit::probe::HELD_BYTES as usize && ROOT_BYTES >= VIEW_BYTES);
const _: () = assert!(CBV_BYTES >= larp_shader::emit::probe::CBV_BYTES as usize);
const _: () = assert!(larp_shader::emit::probe::HELD_SLOT + larp_shader::emit::probe::HELD_SLOTS <= MEMORY_BASE_SLOT);
const CBV_BYTES: usize = 64 * 1024;
const SAMPLERS: u32 = 2048;

#[derive(Debug, Clone)]
pub enum ResKind {
    Buffer { bytes: usize },
    /// DXIL resource kind (1 1D, 2 2D, 4 3D, 5 cube, 6 1D array, 7 2D array, 9 cube array), format.
    Texture { kind: u32, format: i32, w: u32, h: u32, d: u32, mips: u32, array: u32 },
}

#[derive(Debug, Clone)]
pub struct Res {
    pub name: String,
    pub kind: ResKind,
    pub seed: u64,
    /// Written by the program: UAV-capable and compared after the run.
    pub uav: bool,
    /// Filled with zeros instead of random data.
    pub zero: bool,
    /// Dwords set after the fill: (byte offset, value).
    pub patch: Vec<(usize, u32)>,
}

#[derive(Debug, Clone)]
pub enum View {
    None,
    NullRawSrv,
    NullRawUav,
    RawSrv(usize),
    RawUav(usize),
    StructSrv { res: usize, stride: u32 },
    StructUav { res: usize, stride: u32 },
    TypedSrv { res: usize, format: i32 },
    TypedUav { res: usize, format: i32 },
    TexSrv { res: usize, kind: u32 },
    TexUav { res: usize, kind: u32 },
    Cbv(usize),
}

#[derive(Debug, Clone, Copy)]
pub struct SamplerCfg {
    pub filter: i32,
    pub address: i32,
    pub comparison: bool,
}

pub struct World {
    /// Reads of one descriptor as two kinds were settled by guess (the notes say which).
    pub weak: bool,
    pub user: Vec<u32>,
    pub resources: Vec<Res>,
    pub heap: Vec<View>,
    pub samplers: Vec<SamplerCfg>,
    /// Root parameter slot -> resource.
    pub root_cbv: Vec<(u8, usize)>,
    pub root_srv: Vec<(u8, usize)>,
    pub root_uav: Vec<(u8, usize)>,
    pub table_cbv: Vec<usize>,
    pub lists: Vec<u32>,
    pub strides: Vec<u32>,
    pub dispatch: [u32; 3],
    /// What the world could not give the program as it wants (reported, the run goes on).
    pub notes: Vec<String>,
    /// The program is dispatched once for each log of a root UAV that holds several
    /// (`shader-diff mesh`), bound at that log; else once.
    pub logs: Option<Logs>,
    /// Buffers are filled with the mix for mesh programs ([`mesh_bytes`]).
    pub mesh_words: bool,
}

/// Logs in one root UAV buffer, one after the other ([`World::logs`]).
#[derive(Debug, Clone, Copy)]
pub struct Logs {
    /// The root UAV's slot.
    pub slot: u8,
    /// Bytes of one log.
    pub bytes: u64,
    pub count: u32,
}

/// Random data for a mesh program: as [`data_bytes`], with a share of dwords that read as a
/// primitive's word (three vertex numbers below 128 in ten bits each, one in eight with the
/// cull bit) and of dwords of four small bytes, so that primitives are live and name
/// different corners whatever the program packs them from.
pub fn mesh_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut r = Rng::new(seed);
    let mut out = Vec::with_capacity(len + 4);
    while out.len() < len {
        if let Some(v) = edge_dword(&mut r) {
            out.extend(v.to_le_bytes());
            continue;
        }
        let v = match r.below(16) {
            0..=3 => r.below(128) | r.below(128) << 10 | r.below(128) << 20 | if r.below(8) == 0 { 1 << 31 } else { 0 },
            4..=5 => r.u32() & 0x7f7f_7f7f,
            _ => r.data_dword(),
        };
        out.extend(v.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// An edge world's dword (`LARP_DIFF_EDGE`, a tool's switch; unset: none, the random worlds).
/// `zero`, `one` (the integer), `unit` (1.0), `neg` (negative floats, with zeros), `big`
/// (floats and integers at the ends of their ranges, with zeros and ones) or `mix` (one
/// dword in two of those, the others the random world's).
fn edge_dword(r: &mut Rng) -> Option<u32> {
    static KIND: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let pick = |r: &mut Rng, of: &[u32]| of[r.below(of.len() as u32) as usize];
    let neg = [(-1.0f32).to_bits(), (-0.5f32).to_bits(), (-2.0f32).to_bits(), (-0.0f32).to_bits(), 0];
    let big = [1.0e30f32.to_bits(), (-1.0e30f32).to_bits(), f32::MAX.to_bits(), f32::MIN_POSITIVE.to_bits(), 0x7fff_ffff, 0xffff_ffff, 0x8000_0000, 0, 1];
    match KIND.get_or_init(|| std::env::var("LARP_DIFF_EDGE").unwrap_or_default()).as_str() {
        "zero" => Some(0),
        "one" => Some(1),
        "unit" => Some(1.0f32.to_bits()),
        "neg" => Some(pick(r, &neg)),
        "big" => Some(pick(r, &big)),
        "mix" => match r.below(8) {
            0 => Some(0),
            1 => Some(pick(r, &[1, 1.0f32.to_bits()])),
            2 => Some(pick(r, &neg)),
            3 => Some(pick(r, &big)),
            _ => None,
        },
        _ => None,
    }
}

pub fn data_bytes(seed: u64, len: usize, zero: bool) -> Vec<u8> {
    if zero {
        return vec![0; len];
    }
    let mut r = Rng::new(seed);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let v = edge_dword(&mut r).unwrap_or_else(|| r.data_dword());
        out.extend(v.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// The DXGI format of a typed view or texture of this component type and count.
pub fn format_of(p: Props) -> Result<i32, String> {
    let n = p.comps().clamp(1, 4);
    let f = match (p.comp_type(), n) {
        (9, 1) => DXGI_FORMAT_R32_FLOAT,
        (9, 2) => DXGI_FORMAT_R32G32_FLOAT,
        (9, _) => DXGI_FORMAT_R32G32B32A32_FLOAT,
        (5, 1) => DXGI_FORMAT_R32_UINT,
        (5, 2) => DXGI_FORMAT_R32G32_UINT,
        (5, _) => DXGI_FORMAT_R32G32B32A32_UINT,
        (4, 1) => DXGI_FORMAT_R32_SINT,
        (4, 2) => DXGI_FORMAT_R32G32_SINT,
        (4, _) => DXGI_FORMAT_R32G32B32A32_SINT,
        (8, 1) => DXGI_FORMAT_R16_FLOAT,
        (8, 2) => DXGI_FORMAT_R16G16_FLOAT,
        (8, _) => DXGI_FORMAT_R16G16B16A16_FLOAT,
        (c, n) => return Err(format!("a typed view of component type {c} x{n}")),
    };
    Ok(f.0)
}

fn element_bytes(format: i32) -> u32 {
    match DXGI_FORMAT(format) {
        DXGI_FORMAT_R32G32B32A32_FLOAT | DXGI_FORMAT_R32G32B32A32_UINT | DXGI_FORMAT_R32G32B32A32_SINT => 16,
        DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R32G32_UINT | DXGI_FORMAT_R32G32_SINT | DXGI_FORMAT_R16G16B16A16_FLOAT => 8,
        DXGI_FORMAT_R16G16_FLOAT => 4,
        DXGI_FORMAT_R16_FLOAT => 2,
        _ => 4,
    }
}

/// What a heap slot must hold, as the sites that name it ask.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    Sampler,
    Buffer(Props),
    Texture(Props),
}

fn want_of(site: &Site) -> Result<Want, String> {
    let p = site.props;
    match p.kind() {
        14 => Ok(Want::Sampler),
        10..=13 => Ok(Want::Buffer(p)),
        1..=9 => Ok(Want::Texture(p)),
        16 => Err("a ray-tracing structure".to_owned()),
        k => Err(format!("a resource of kind {k}")),
    }
}

/// Whether two sites' demands of one descriptor can be met by one view.
fn compatible(a: Props, b: Props) -> bool {
    merged(a, b).is_some()
}

/// The one view that serves both reads: a descriptor the program reads as raw bytes and as
/// typed elements (the translation's typed-format loads from heap descriptors) is made raw.
fn merged(a: Props, b: Props) -> Option<Props> {
    if a.uav() != b.uav() {
        return None;
    }
    if a.kind() == b.kind() && (a.kind() == 11 || a.kind() == 13 || a.p1 == b.p1) {
        return Some(a);
    }
    let buffer = |k: u32| matches!(k, 10..=12);
    if buffer(a.kind()) && buffer(b.kind()) {
        return Some(if a.kind() == 11 { a } else if b.kind() == 11 { b } else { return None });
    }
    None
}

/// When two reads of one descriptor ask for different kinds and one is a raw read, the other is
/// the real use (the raw read is a path the program takes for descriptors held as bytes in
/// title memory, or reads a constant view's bytes): that kind serves, and the result is weak.
fn loose(a: Props, b: Props) -> Option<Props> {
    let raw = |p: Props| p.kind() == 11;
    match (raw(a), raw(b)) {
        (true, false) => Some(b),
        (false, true) => Some(a),
        _ => None,
    }
}

/// Builds the world for a program: its interface (`h`), the user-data plan and what its
/// heap reads (`analyses`: the analysis of every translation that will run in it).
pub fn build(hash: &str, seed: u64, h: &HostShader, up: &UserPlan, analyses: &[&Analysis]) -> Result<World, String> {
    let hs = super::plan::hash_str(hash) ^ seed.wrapping_mul(0x9e37_79b9);
    let mut w = World {
        weak: false,
        user: up.values.clone(),
        resources: Vec::new(),
        heap: vec![View::None; HEAP_SLOTS as usize],
        samplers: Vec::new(),
        root_cbv: Vec::new(),
        root_srv: Vec::new(),
        root_uav: Vec::new(),
        table_cbv: Vec::new(),
        lists: vec![0; (up.list_base.len().max(1) as u32 * LIST_ENTRIES) as usize],
        strides: vec![0; HEAP_SLOTS as usize],
        dispatch: [3, 2, 2],
        notes: Vec::new(),
        logs: None,
        mesh_words: false,
    };
    let mut add = |w: &mut World, name: String, kind: ResKind, uav: bool| -> usize {
        let seed = hs ^ super::plan::hash_str(&name);
        w.resources.push(Res { name, kind, seed, uav, zero: false, patch: Vec::new() });
        w.resources.len() - 1
    };
    for a in analyses {
        if let Some(u) = a.unsupported.iter().next() {
            return Err(format!("uses {u}"));
        }
        if a.int64_atomics {
            return Err("64-bit atomics".to_owned());
        }
    }
    // root views
    for &s in &h.root_cbvs {
        let r = add(&mut w, format!("root cbv b{s}"), ResKind::Buffer { bytes: CBV_BYTES }, false);
        w.root_cbv.push((s, r));
    }
    for &s in &h.root_srvs {
        match s {
            s if s == SLOT_TABLES || s == SLOT_SHIFTS || s == SLOT_STRIDES || s == SLOT_MEMORY => {}
            248..=251 => return Err("a ray-tracing structure (root SRV)".to_owned()),
            s => {
                let r = add(&mut w, format!("root srv t{s}"), ResKind::Buffer { bytes: ROOT_BYTES }, false);
                w.root_srv.push((s, r));
            }
        }
    }
    for &s in &h.root_uavs {
        match s {
            s if s == SLOT_FAULTS => {
                let r = add(&mut w, "faults u253".to_owned(), ResKind::Buffer { bytes: MEMORY_FAULTS as usize * 4 }, true);
                w.resources[r].zero = true;
                w.root_uav.push((s, r));
            }
            248..=252 | 254 => return Err(format!("a ray-tracing root UAV u{s}")),
            s => {
                let r = add(&mut w, format!("root uav u{s}"), ResKind::Buffer { bytes: ROOT_BYTES }, true);
                w.root_uav.push((s, r));
            }
        }
    }
    // the title's fixed slots
    let heap_view = add(&mut w, "title memory view".to_owned(), ResKind::Buffer { bytes: VIEW_BYTES }, false);
    w.heap[HEAP_VIEW_SLOT as usize] = View::RawSrv(heap_view);
    let report = add(&mut w, "loop report".to_owned(), ResKind::Buffer { bytes: VIEW_BYTES }, true);
    w.resources[report].zero = true;
    w.heap[LOOP_REPORT_SLOT as usize] = View::RawUav(report);
    w.heap[TITLE_LIMIT as usize] = View::NullRawSrv;
    w.heap[HEAP_SLOTS as usize - 1] = View::NullRawSrv;
    w.heap[MEMORY_BASE_SLOT as usize] = View::NullRawUav;
    // table constant views: one buffer each, also the raw view of that table entry
    let mut cbv_entry: BTreeMap<u32, usize> = BTreeMap::new();
    for (n, &(root, dword, _end)) in h.table_cbvs.iter().enumerate() {
        let r = add(&mut w, format!("table cbv b{n}"), ResKind::Buffer { bytes: CBV_BYTES }, false);
        w.table_cbv.push(r);
        if let Some(&base) = up.list_base.get(&root) {
            cbv_entry.insert(base + dword / 8, r);
        }
    }
    // the heap slots the tables' entries name, by what the sites ask
    let mut wants: BTreeMap<u32, Props> = BTreeMap::new();
    let mut fixed: BTreeMap<u32, Props> = BTreeMap::new();
    let mut sampler_fixed: BTreeMap<u32, bool> = BTreeMap::new();
    let mut dynamic: Vec<Props> = Vec::new();
    let mut dynamic_sampler = false;
    for a in analyses {
        for s in &a.sites {
            let want = want_of(s)?;
            if want == Want::Sampler {
                match s.fixed {
                    Some(i) => {
                        let e = sampler_fixed.entry(i).or_default();
                        *e |= s.props.flag8000();
                    }
                    None => dynamic_sampler = true,
                }
                continue;
            }
            if s.other || s.dyn_list {
                if !dynamic.contains(&s.props) {
                    dynamic.push(s.props);
                }
                continue;
            }
            if let Some(i) = s.fixed {
                if i == HEAP_VIEW_SLOT || i == LOOP_REPORT_SLOT || i == MEMORY_BASE_SLOT || i == TITLE_LIMIT {
                    continue;
                }
                let p = match fixed.get(&i) {
                    Some(old) => match merged(*old, s.props) {
                        Some(p) => p,
                        None => {
                            w.weak = true;
                            loose(*old, s.props).unwrap_or(*old)
                        }
                    },
                    None => s.props,
                };
                fixed.insert(i, p);
                continue;
            }
            for &d in &s.dwords {
                let p = match wants.get(&d) {
                    Some(old) => match merged(*old, s.props) {
                        Some(p) => p,
                        None => {
                            w.weak = true;
                            loose(*old, s.props).unwrap_or(*old)
                        }
                    },
                    None => s.props,
                };
                wants.insert(d, p);
            }
        }
    }
    // dynamic reads: one filler kind for every slot not otherwise assigned
    let mut filler: Option<Props> = None;
    for p in &dynamic {
        match filler {
            None => filler = Some(*p),
            Some(f) if compatible(f, *p) => {}
            Some(f) => match loose(f, *p) {
                Some(l) => {
                    w.weak = true;
                    filler = Some(l);
                }
                // two unrelated kinds: the first serves both, and the result is weak
                None => {
                    w.weak = true;
                    w.notes.push(format!("dynamic reads as {f:?} and {p:?}: one view for both"));
                }
            },
        }
    }
    if let Some(p) = filler {
        let r = realize_filler(&mut w, p, hs)?;
        for s in 0..MEMORY_BASE_SLOT.min(TITLE_LIMIT) {
            w.heap[s as usize] = r.clone();
        }
        w.notes.push(format!("filler {p:?} in every free slot"));
    }
    // the slots of the tables' entries: from slot 8 up, one per entry
    let mut next_slot = 8u32;
    let mut slot_of_dword: BTreeMap<u32, u32> = BTreeMap::new();
    for (&d, &p) in &wants {
        if next_slot >= MEMORY_BASE_SLOT - 1 {
            return Err("more table entries than heap slots".to_owned());
        }
        let slot = next_slot;
        next_slot += 1;
        slot_of_dword.insert(d, slot);
        let name = format!("list dword {d}");
        w.heap[slot as usize] = realize(&mut w, &name, p, hs, cbv_entry.get(&d).copied())?;
        if (d as usize) < w.lists.len() {
            w.lists[d as usize] = slot;
        } else {
            return Err("a table entry past the lists".to_owned());
        }
    }
    // every entry of a table constant view is a raw view of the same bytes
    for (&d, &r) in &cbv_entry {
        if !slot_of_dword.contains_key(&d) && (d as usize) < w.lists.len() {
            let slot = next_slot;
            next_slot += 1;
            w.heap[slot as usize] = View::RawSrv(r);
            w.lists[d as usize] = slot;
        }
    }
    for (&slot, &p) in &fixed {
        if slot >= HEAP_SLOTS {
            return Err(format!("fixed heap slot {slot} past the heap"));
        }
        let name = format!("fixed slot {slot}");
        w.heap[slot as usize] = realize(&mut w, &name, p, hs, None)?;
    }
    // table entries nothing reads by a fixed offset: a harmless raw view, so that an entry the
    // program reaches by an offset the analysis did not see names a view
    let spare = add(&mut w, "spare raw view".to_owned(), ResKind::Buffer { bytes: VIEW_BYTES }, false);
    for l in w.lists.iter_mut().enumerate() {
        if *l.1 == 0 {
            let _ = l.0;
            *l.1 = 5;
        }
    }
    w.heap[5] = View::RawSrv(spare);
    // strides, per slot
    for s in 0..HEAP_SLOTS as usize {
        w.strides[s] = match &w.heap[s] {
            View::StructSrv { stride, .. } | View::StructUav { stride, .. } => *stride,
            View::TypedSrv { format, .. } | View::TypedUav { format, .. } => {
                let int = matches!(DXGI_FORMAT(*format), DXGI_FORMAT_R32G32B32A32_UINT | DXGI_FORMAT_R32G32_UINT | DXGI_FORMAT_R32_UINT);
                let sint = matches!(DXGI_FORMAT(*format), DXGI_FORMAT_R32G32B32A32_SINT | DXGI_FORMAT_R32G32_SINT | DXGI_FORMAT_R32_SINT);
                element_bytes(*format) | if int || sint { VIEW_INTEGER } else { 0 } | if sint { VIEW_SIGNED } else { 0 }
            }
            View::RawSrv(_) | View::RawUav(_) => 4,
            _ => 0,
        };
    }
    // samplers: a fixed assortment; the ones the program picks for comparison are comparison samplers
    for i in 0..SAMPLERS {
        let mut r = Rng::new(hs ^ u64::from(i));
        let filter = [0, 0x14, 0x15, 0x55][r.below(4) as usize];
        let address = [1, 2, 3, 4][r.below(4) as usize];
        w.samplers.push(SamplerCfg { filter, address, comparison: false });
    }
    for (&i, &cmp) in &sampler_fixed {
        if let Some(s) = w.samplers.get_mut(i as usize) {
            if cmp {
                s.comparison = true;
                s.filter = 0x80 | 0x14;
            }
        }
    }
    if dynamic_sampler {
        w.notes.push("a sampler index computed from data".to_owned());
    }
    // dispatch: fewer groups for big groups
    if let Some(t) = analyses.iter().filter_map(|a| a.numthreads).next() {
        let n = t[0] * t[1] * t[2];
        w.dispatch = if n >= 512 { [2, 1, 1] } else if n >= 128 { [3, 2, 1] } else { [3, 2, 2] };
    }
    Ok(w)
}

fn realize_filler(w: &mut World, p: Props, hs: u64) -> Result<View, String> {
    let name = "filler".to_owned();
    realize(w, &name, p, hs, None)
}

/// A texture for each of a mesh probe's held textures (their `annotateHandle` properties),
/// at the probe's held heap slots, in the world [`build`] made for `hash` and `seed`.
pub fn hold_textures(w: &mut World, hash: &str, seed: u64, held: &[(u32, u32)]) -> Result<(), String> {
    use larp_shader::emit::probe::{HELD_SLOT, HELD_SLOTS};
    let hs = super::plan::hash_str(hash) ^ seed.wrapping_mul(0x9e37_79b9);
    if held.len() > HELD_SLOTS as usize {
        return Err("more textures than held slots".to_owned());
    }
    for (k, &(p0, p1)) in held.iter().enumerate() {
        let name = format!("held texture {k}");
        w.heap[HELD_SLOT as usize + k] = realize(w, &name, Props { p0, p1 }, hs, None)?;
    }
    Ok(())
}

/// The view (and its resource) for a site's demand.
fn realize(w: &mut World, name: &str, p: Props, hs: u64, cbv_buffer: Option<usize>) -> Result<View, String> {
    let add = |w: &mut World, name: String, kind: ResKind, uav: bool| -> usize {
        let seed = hs ^ super::plan::hash_str(&name);
        w.resources.push(Res { name, kind, seed, uav, zero: false, patch: Vec::new() });
        w.resources.len() - 1
    };
    let uav = p.uav();
    match p.kind() {
        11 => Ok(match cbv_buffer {
            Some(r) if !uav => View::RawSrv(r),
            _ => {
                let r = add(w, format!("{name} raw"), ResKind::Buffer { bytes: VIEW_BYTES }, uav);
                if uav { View::RawUav(r) } else { View::RawSrv(r) }
            }
        }),
        12 => {
            let stride = p.p1.max(4);
            let r = add(w, format!("{name} structured"), ResKind::Buffer { bytes: VIEW_BYTES }, uav);
            Ok(if uav { View::StructUav { res: r, stride } } else { View::StructSrv { res: r, stride } })
        }
        10 => {
            let format = format_of(p)?;
            let r = add(w, format!("{name} typed"), ResKind::Buffer { bytes: VIEW_BYTES }, uav);
            Ok(if uav { View::TypedUav { res: r, format } } else { View::TypedSrv { res: r, format } })
        }
        13 => {
            let r = cbv_buffer.unwrap_or_else(|| add(w, format!("{name} cbv"), ResKind::Buffer { bytes: CBV_BYTES }, false));
            Ok(View::Cbv(r))
        }
        k @ (1 | 2 | 4 | 5 | 6 | 7 | 9) => {
            let format = format_of(p)?;
            let (width, height, depth, array) = match k {
                1 => (16, 1, 1, 1),
                6 => (16, 1, 1, 2),
                2 => (16, 16, 1, 1),
                7 => (16, 16, 1, 2),
                4 => (16, 16, 4, 1),
                5 => (16, 16, 1, 6),
                _ => (16, 16, 1, 12),
            };
            let r = add(w, format!("{name} texture{k}"), ResKind::Texture { kind: k, format, w: width, h: height, d: depth, mips: 3, array }, uav);
            Ok(if uav { View::TexUav { res: r, kind: k } } else { View::TexSrv { res: r, kind: k } })
        }
        k => Err(format!("a resource of kind {k}")),
    }
}

// ---------------------------------------------------------------------------------------------
// Execution

pub struct Outputs {
    /// Name and bytes of every resource the program may write.
    pub parts: Vec<(String, Vec<u8>)>,
}

fn dev_err(e: windows::core::Error) -> String {
    warp::dev_err(e)
}

struct Made {
    resource: ID3D12Resource,
    /// A texture's footprints (offset, rows, row bytes, row pitch, depth) per subresource.
    layout: Vec<(u64, u32, u32, u32, u32)>,
    total: u64,
    texture: bool,
}

/// Runs `dxil` (the translation of `h`) in `w` and returns what it wrote.
macro_rules! tr {
    ($l:expr) => {
        if std::env::var_os("SHADER_DIFF_TRACE").is_some() {
            eprintln!("trace: {}", $l);
        }
    };
}

pub struct Prepared {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

/// The pipeline of `dxil` (the translation of `h`) on WARP.
pub fn prepare(warp: &Warp, h: &HostShader, dxil: &[u8]) -> Result<Prepared, String> {
    let mut h2 = h.clone();
    h2.dxil = dxil.to_vec();
    let (root, pso) = warp.host.compute_pipeline(&h2).map_err(|e| format!("WARP refused the pipeline: {e}"))?;
    tr!("pipeline made");
    Ok(Prepared { root, pso })
}

pub fn execute(warp: &Warp, w: &World, h: &HostShader, p: &Prepared, seconds: u64) -> Result<Outputs, String> {
    let d = warp.device();
    let (root, pso) = (&p.root, &p.pso);
    // resources
    let mut made: Vec<Made> = Vec::new();
    let mut staging: Vec<(ID3D12Resource, usize)> = Vec::new();
    for r in &w.resources {
        match &r.kind {
            ResKind::Buffer { bytes } => {
                let mut data = if w.mesh_words && !r.zero { mesh_bytes(r.seed, *bytes) } else { data_bytes(r.seed, *bytes, r.zero) };
                for &(at, v) in &r.patch {
                    data[at..at + 4].copy_from_slice(&v.to_le_bytes());
                }
                if r.uav {
                    let res = warp::buffer(d, *bytes as u64, D3D12_HEAP_TYPE_DEFAULT)?;
                    let up = warp::buffer(d, *bytes as u64, D3D12_HEAP_TYPE_UPLOAD)?;
                    warp::fill(&up, &data)?;
                    staging.push((up, made.len()));
                    made.push(Made { resource: res, layout: Vec::new(), total: *bytes as u64, texture: false });
                } else {
                    let res = warp::buffer(d, *bytes as u64, D3D12_HEAP_TYPE_UPLOAD)?;
                    warp::fill(&res, &data)?;
                    made.push(Made { resource: res, layout: Vec::new(), total: *bytes as u64, texture: false });
                }
            }
            ResKind::Texture { kind, format, w: tw, h: th, d: td, mips, array } => {
                let dim = if matches!(kind, 1 | 6) {
                    D3D12_RESOURCE_DIMENSION_TEXTURE1D
                } else if *kind == 4 {
                    D3D12_RESOURCE_DIMENSION_TEXTURE3D
                } else {
                    D3D12_RESOURCE_DIMENSION_TEXTURE2D
                };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: dim,
                    Width: u64::from(*tw),
                    Height: *th,
                    DepthOrArraySize: if *kind == 4 { *td as u16 } else { *array as u16 },
                    MipLevels: *mips as u16,
                    Format: DXGI_FORMAT(*format),
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    Flags: if r.uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
                    ..Default::default()
                };
                let n = u32::from(desc.MipLevels) * if *kind == 4 { 1 } else { *array };
                let mut layouts = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n as usize];
                let mut rows = vec![0u32; n as usize];
                let mut rowsz = vec![0u64; n as usize];
                let mut total = 0u64;
                // SAFETY: the arrays have `n` entries each.
                unsafe { d.GetCopyableFootprints(&desc, 0, n, 0, Some(layouts.as_mut_ptr()), Some(rows.as_mut_ptr()), Some(rowsz.as_mut_ptr()), Some(&mut total)) };
                let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
                let mut res: Option<ID3D12Resource> = None;
                // SAFETY: the description is initialized.
                unsafe { d.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut res) }.map_err(|e| format!("world.rs:{}: {}", line!(), dev_err(e)))?;
                let res = res.ok_or("no texture")?;
                let data = data_bytes(r.seed, total as usize, r.zero);
                let up = warp::buffer(d, total, D3D12_HEAP_TYPE_UPLOAD)?;
                warp::fill(&up, &data)?;
                staging.push((up, made.len()));
                let layout = (0..n as usize)
                    .map(|i| (layouts[i].Offset, rows[i], rowsz[i] as u32, layouts[i].Footprint.RowPitch, layouts[i].Footprint.Depth))
                    .collect();
                made.push(Made { resource: res, layout, total, texture: true });
                // (the footprints are kept for the copy: rebuilt below from the layout)
                let _ = layouts;
            }
        }
    }
    tr!("resources made");
    // descriptor heaps
    // SAFETY: plain D3D12 calls on live objects; every descriptor is written into the heap's range.
    unsafe {
        let heap: ID3D12DescriptorHeap = d
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: HEAP_SLOTS, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 })
            .map_err(|e| format!("world.rs:{}: {}", line!(), dev_err(e)))?;
        let sheap: ID3D12DescriptorHeap = d
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, NumDescriptors: SAMPLERS, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 })
            .map_err(|e| format!("world.rs:{}: {}", line!(), dev_err(e)))?;
        let step = d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step };
        let skip = std::env::var("SHADER_DIFF_SKIP").unwrap_or_default();
        for (i, v) in w.heap.iter().enumerate() {
            let name = format!("{v:?}");
            let name = name.split([' ', '(']).next().unwrap_or("").to_owned();
            if skip.split(',').any(|k| k == name) {
                continue;
            }
            write_view(d, w, &made, v, at(i))?;
            if std::env::var_os("SHADER_DIFF_TRACE").is_some() && !matches!(v, View::None) {
                eprintln!("trace: slot {i} {name}");
                if d.GetDeviceRemovedReason().is_err() {
                    eprintln!("trace: device removed after slot {i}");
                    break;
                }
            }
        }
        let sstep = d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize;
        let sstart = sheap.GetCPUDescriptorHandleForHeapStart().ptr;
        for (i, s) in w.samplers.iter().enumerate() {
            let desc = D3D12_SAMPLER_DESC {
                Filter: D3D12_FILTER(s.filter),
                AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address),
                AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address),
                AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address),
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: if s.comparison { D3D12_COMPARISON_FUNC_LESS_EQUAL } else { D3D12_COMPARISON_FUNC_NEVER },
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: 16.0,
            };
            d.CreateSampler(&desc, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: sstart + i * sstep });
        }
        tr!("descriptors written");
        // the special root buffers
        let lists_bytes: Vec<u8> = w.lists.iter().flat_map(|v| v.to_le_bytes()).collect();
        let lists = warp::buffer(d, (lists_bytes.len().max(4096)) as u64, D3D12_HEAP_TYPE_UPLOAD)?;
        warp::fill(&lists, &lists_bytes)?;
        let strides_bytes: Vec<u8> = w.strides.iter().flat_map(|v| v.to_le_bytes()).collect();
        let strides = warp::buffer(d, 1 << 16, D3D12_HEAP_TYPE_UPLOAD)?;
        warp::fill(&strides, &strides_bytes)?;
        let zeros = warp::buffer(d, 1 << 16, D3D12_HEAP_TYPE_UPLOAD)?;
        warp::fill(&zeros, &vec![0u8; 1 << 16])?;
        let memdir = if h.root_srvs.contains(&SLOT_MEMORY) {
            let b = warp::buffer(d, u64::from(MEMORY_PAGES) * 8, D3D12_HEAP_TYPE_UPLOAD)?;
            warp::fill(&b, &[0u8; 16])?;
            Some(b)
        } else {
            None
        };
        tr!("root buffers made");
        // the command list
        let alloc: ID3D12CommandAllocator = d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| format!("world.rs:{}: {}", line!(), dev_err(e)))?;
        let list: ID3D12GraphicsCommandList = d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, pso).map_err(|e| format!("world.rs:{}: {}", line!(), dev_err(e)))?;
        // copy the initial data in, then move every resource to the state the dispatch uses
        for (up, i) in &staging {
            let m = &made[*i];
            if m.texture {
                for (sub, &(offset, rows, rowbytes, pitch, depth)) in m.layout.iter().enumerate() {
                    let _ = (rows, rowbytes);
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(m.resource.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub as u32 },
                    };
                    let desc = m.resource.GetDesc();
                    let (mut sw, mut sh) = (0u64, 0u32);
                    let mip = sub as u32 % u32::from(desc.MipLevels);
                    sw = sw.max((desc.Width >> mip).max(1));
                    sh = sh.max((desc.Height >> mip).max(1));
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(up.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: offset,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: desc.Format, Width: sw as u32, Height: sh, Depth: depth, RowPitch: pitch },
                            },
                        },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                }
            } else {
                list.CopyBufferRegion(&m.resource, 0, up, 0, m.total);
            }
        }
        for (i, r) in w.resources.iter().enumerate() {
            if r.uav {
                warp::transition(&list, &made[i].resource, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            } else if matches!(r.kind, ResKind::Texture { .. }) {
                warp::transition(&list, &made[i].resource, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            }
        }
        list.SetDescriptorHeaps(&[Some(heap.clone()), Some(sheap.clone())]);
        list.SetComputeRootSignature(root);
        let n = h.user_data_dwords().max(1) as usize;
        let mut values = w.user.clone();
        values.resize(n.max(values.len()), 0);
        list.SetComputeRoot32BitConstants(0, n as u32, values.as_ptr().cast(), 0);
        // root views, in the root signature's order
        let mut views: Vec<(u8, u8)> = h.root_cbvs.iter().map(|&r| (r, 0)).chain(h.root_srvs.iter().map(|&r| (r, 1))).chain(h.root_uavs.iter().map(|&r| (r, 2))).collect();
        views.sort_unstable();
        views.dedup();
        let va = |r: &ID3D12Resource| warp::gpu_va(r);
        let mut logs = None;
        for (k, &(slot, kind)) in views.iter().enumerate() {
            let idx = 1 + k as u32;
            match kind {
                0 => {
                    let r = w.root_cbv.iter().find(|x| x.0 == slot).map(|x| &made[x.1].resource).ok_or("no root cbv")?;
                    list.SetComputeRootConstantBufferView(idx, va(r));
                }
                1 => {
                    let r: &ID3D12Resource = if slot == SLOT_TABLES {
                        &lists
                    } else if slot == SLOT_STRIDES {
                        &strides
                    } else if slot == SLOT_SHIFTS {
                        &zeros
                    } else if slot == SLOT_MEMORY {
                        memdir.as_ref().ok_or("no directory")?
                    } else {
                        &made[w.root_srv.iter().find(|x| x.0 == slot).ok_or("no root srv")?.1].resource
                    };
                    list.SetComputeRootShaderResourceView(idx, va(r));
                }
                _ => {
                    let r = w.root_uav.iter().find(|x| x.0 == slot).map(|x| &made[x.1].resource).ok_or("no root uav")?;
                    list.SetComputeRootUnorderedAccessView(idx, va(r));
                    if let Some(l) = w.logs.filter(|l| l.slot == slot) {
                        logs = Some((idx, va(r), l));
                    }
                }
            }
        }
        let base = 1 + views.len() as u32;
        for (n, &r) in w.table_cbv.iter().enumerate() {
            list.SetComputeRootConstantBufferView(base + n as u32, va(&made[r].resource));
        }
        tr!("recorded to dispatch");
        match logs {
            // (the logs are apart and the program writes nothing else: no barrier between the runs)
            Some((idx, first, l)) => {
                for k in 0..u64::from(l.count) {
                    list.SetComputeRootUnorderedAccessView(idx, first + k * l.bytes);
                    list.Dispatch(w.dispatch[0], w.dispatch[1], w.dispatch[2]);
                }
            }
            None => list.Dispatch(w.dispatch[0], w.dispatch[1], w.dispatch[2]),
        }
        // read back everything written
        let mut sizes: Vec<(usize, u64, u64)> = Vec::new();
        let mut total = 0u64;
        for (i, r) in w.resources.iter().enumerate() {
            if r.uav {
                let at = total.next_multiple_of(512);
                total = at + made[i].total;
                sizes.push((i, at, made[i].total));
            }
        }
        let readback = warp::buffer(d, total.max(16), D3D12_HEAP_TYPE_READBACK)?;
        for &(i, at, len) in &sizes {
            let m = &made[i];
            warp::transition(&list, &m.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
            if m.texture {
                let desc = m.resource.GetDesc();
                for (sub, &(offset, _rows, _rb, pitch, depth)) in m.layout.iter().enumerate() {
                    let mip = sub as u32 % u32::from(desc.MipLevels);
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(m.resource.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub as u32 },
                    };
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(readback.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: at + offset,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: desc.Format,
                                    Width: ((desc.Width >> mip).max(1)) as u32,
                                    Height: (desc.Height >> mip).max(1),
                                    Depth: depth,
                                    RowPitch: pitch,
                                },
                            },
                        },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                }
            } else {
                list.CopyBufferRegion(&readback, at, &m.resource, 0, len);
            }
        }
        tr!("recorded all");
        list.Close().map_err(|e| format!("world.rs:{}: {}", line!(), dev_err(e)))?;
        tr!("executing");
        warp::execute(warp, &list, seconds)?;
        tr!("executed");
        let all = warp::read(&readback, total as usize)?;
        let mut parts = Vec::new();
        for &(i, at, len) in &sizes {
            let raw = &all[at as usize..(at + len) as usize];
            let m = &made[i];
            let data = if m.texture {
                // only the rows' own bytes: the padding of a row pitch is no output
                let mut v = Vec::new();
                for &(offset, rows, rowbytes, pitch, depth) in &m.layout {
                    for z in 0..depth {
                        for r in 0..rows {
                            let o = offset as usize + (z * rows + r) as usize * pitch as usize;
                            v.extend_from_slice(&raw[o..o + rowbytes as usize]);
                        }
                    }
                }
                v
            } else {
                raw.to_vec()
            };
            // (the loop report is the translation's own bookkeeping, not a result)
            if w.resources[i].name != "loop report" {
                parts.push((w.resources[i].name.clone(), data));
            }
        }
        Ok(Outputs { parts })
    }
}

/// The set of root-signature slots a world binds, for diagnostics.
#[allow(dead_code)]
fn _unused(_: HashMap<u32, u32>, _: BTreeSet<u32>) {}

unsafe fn write_view(d: &ID3D12Device, w: &World, made: &[Made], v: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<(), String> {
    let raw_srv = |n: u32| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: n, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
    };
    let raw_uav = |n: u32| D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: n, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
    };
    let bytes = |r: usize| made[r].total as u32;
    // SAFETY: the descriptors name live resources and the handle is inside the heap.
    unsafe {
        match v {
            View::None | View::NullRawSrv => d.CreateShaderResourceView(None, Some(&raw_srv(4)), at),
            View::NullRawUav => d.CreateUnorderedAccessView(None, None, Some(&raw_uav(4)), at),
            View::RawSrv(r) => d.CreateShaderResourceView(Some(&made[*r].resource), Some(&raw_srv(bytes(*r) / 4)), at),
            View::RawUav(r) => d.CreateUnorderedAccessView(Some(&made[*r].resource), None, Some(&raw_uav(bytes(*r) / 4)), at),
            View::StructSrv { res, stride } => {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_UNKNOWN,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: bytes(*res) / stride, StructureByteStride: *stride, Flags: D3D12_BUFFER_SRV_FLAG_NONE } },
                };
                d.CreateShaderResourceView(Some(&made[*res].resource), Some(&desc), at)
            }
            View::StructUav { res, stride } => {
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_UNKNOWN,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: bytes(*res) / stride, StructureByteStride: *stride, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_NONE } },
                };
                d.CreateUnorderedAccessView(Some(&made[*res].resource), None, Some(&desc), at)
            }
            View::TypedSrv { res, format } => {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT(*format),
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: bytes(*res) / element_bytes(*format), StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_NONE } },
                };
                d.CreateShaderResourceView(Some(&made[*res].resource), Some(&desc), at)
            }
            View::TypedUav { res, format } => {
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT(*format),
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: bytes(*res) / element_bytes(*format), StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_NONE } },
                };
                d.CreateUnorderedAccessView(Some(&made[*res].resource), None, Some(&desc), at)
            }
            View::Cbv(r) => {
                let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: warp::gpu_va(&made[*r].resource), SizeInBytes: made[*r].total as u32 };
                d.CreateConstantBufferView(Some(&desc), at)
            }
            View::TexSrv { res, kind } => {
                let ResKind::Texture { format, mips, array, d: depth, .. } = &w.resources[*res].kind else { return Err("not a texture".into()) };
                let (dim, anon) = match kind {
                    1 => (D3D12_SRV_DIMENSION_TEXTURE1D, D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_SRV { MostDetailedMip: 0, MipLevels: *mips, ResourceMinLODClamp: 0.0 } }),
                    6 => (D3D12_SRV_DIMENSION_TEXTURE1DARRAY, D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1DArray: D3D12_TEX1D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: *mips, FirstArraySlice: 0, ArraySize: *array, ResourceMinLODClamp: 0.0 } }),
                    2 => (D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: *mips, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } }),
                    7 => (D3D12_SRV_DIMENSION_TEXTURE2DARRAY, D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: *mips, FirstArraySlice: 0, ArraySize: *array, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } }),
                    4 => (D3D12_SRV_DIMENSION_TEXTURE3D, D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MostDetailedMip: 0, MipLevels: *mips, ResourceMinLODClamp: 0.0 } }),
                    5 => (D3D12_SRV_DIMENSION_TEXTURECUBE, D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCube: D3D12_TEXCUBE_SRV { MostDetailedMip: 0, MipLevels: *mips, ResourceMinLODClamp: 0.0 } }),
                    _ => (D3D12_SRV_DIMENSION_TEXTURECUBEARRAY, D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV { MostDetailedMip: 0, MipLevels: *mips, First2DArrayFace: 0, NumCubes: *array / 6, ResourceMinLODClamp: 0.0 } }),
                };
                let _ = depth;
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT(*format), ViewDimension: dim, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: anon };
                d.CreateShaderResourceView(Some(&made[*res].resource), Some(&desc), at)
            }
            View::TexUav { res, kind } => {
                let ResKind::Texture { format, array, d: depth, .. } = &w.resources[*res].kind else { return Err("not a texture".into()) };
                let (dim, anon) = match kind {
                    1 => (D3D12_UAV_DIMENSION_TEXTURE1D, D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_UAV { MipSlice: 0 } }),
                    6 => (D3D12_UAV_DIMENSION_TEXTURE1DARRAY, D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture1DArray: D3D12_TEX1D_ARRAY_UAV { MipSlice: 0, FirstArraySlice: 0, ArraySize: *array } }),
                    2 => (D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } }),
                    4 => (D3D12_UAV_DIMENSION_TEXTURE3D, D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: *depth } }),
                    // (cubes are 2D arrays to a UAV)
                    _ => (D3D12_UAV_DIMENSION_TEXTURE2DARRAY, D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_UAV { MipSlice: 0, FirstArraySlice: 0, ArraySize: *array, PlaneSlice: 0 } }),
                };
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT(*format), ViewDimension: dim, Anonymous: anon };
                d.CreateUnorderedAccessView(Some(&made[*res].resource), None, Some(&desc), at)
            }
        }
    }
    Ok(())
}

