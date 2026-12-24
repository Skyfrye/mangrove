//! Limit-study probes (`LARP_PERF_PROBE`, `LARP_PERF_CENSUS`): the frame measured with parts of
//! it taken away. Off by default; nothing here is for play, the picture is wrong with any of it on.
//!
//! A probe is a text, set at the start by `LARP_PERF_PROBE` and changed while the title runs by
//! [`set`] (the bench's scenario line `probe <text>`, `larp_hle::bench`): actions separated by
//! `;`, each `action=term+term...`:
//!
//! - `drop`: the title's draw, mesh dispatch or compute dispatch is left out before any of the
//!   layer's work for it (no pipeline, table or buffer reaches the host list for it);
//! - `idle`: everything is bound on the host list as for a real one (pipeline, root signature,
//!   tables, buffers, targets) and only the host's draw or dispatch call is left out;
//! - `cut`: a draw or mesh dispatch runs under an empty scissor rectangle: its vertex or mesh
//!   program runs, nothing is rasterised and no pixel is shaded;
//! - `twice`: the host's draw call is made twice with the same state (draws and mesh dispatches
//!   only: a compute dispatch run twice writes its outputs twice);
//! - `keep`: programs no action applies to;
//! - `flag`: words read by other modules through [`flag`] (`nodlss`: the upscaler's evaluation
//!   is left out, `crate::dlss`; `feedserial`: `LARP_FEED_PARALLEL` set aside, `crate::heapfeed`).
//!
//! A term is a kind (`draw`: vertex pipelines, `mesh`, `compute`, `all`), a part of a program
//! name as the title's containers carry it (`CascadeShadows`; any stage of the pipeline), or
//! both as `kind/part`. Example: `drop=compute/ScreenProbes+compute/Gather;twice=draw+mesh`.
//!
//! Each title pipeline keeps its verdict for the current probe (`crate::pipeline::probe`), so
//! with no probe ever set a draw pays one load of [`EPOCH`].
//!
//! `LARP_PERF_CENSUS=1`: the host's draw and dispatch calls counted per pipeline, written per
//! bench stop by [`census_dump`] (`census-<stop>.txt` beside the bench's summary).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub(crate) const DROP: u8 = 1;
pub(crate) const IDLE: u8 = 2;
pub(crate) const CUT: u8 = 4;
pub(crate) const TWICE: u8 = 8;

pub(crate) const DRAW: u8 = 0;
pub(crate) const MESH: u8 = 1;
pub(crate) const COMPUTE: u8 = 2;
const KINDS: [&str; 3] = ["draw", "mesh", "compute"];

/// 0 until a probe is first set; then the number of the current one.
static EPOCH: AtomicU32 = AtomicU32::new(0);
static RULES: RwLock<Vec<Rule>> = RwLock::new(Vec::new());
static NODLSS: AtomicBool = AtomicBool::new(false);
static FEEDSERIAL: AtomicBool = AtomicBool::new(false);
/// Every `flag` word of the current probe (for [`word`]).
static WORDS: RwLock<Vec<String>> = RwLock::new(Vec::new());

struct Rule {
    /// The action's bit, 0 for `keep`.
    action: u8,
    kind: Option<u8>,
    part: String,
}

/// Whether a probe was ever set (`LARP_PERF_PROBE` is read at the first ask).
#[inline]
pub(crate) fn active() -> bool {
    static READ: std::sync::Once = std::sync::Once::new();
    READ.call_once(|| {
        if let Ok(text) = std::env::var("LARP_PERF_PROBE")
            && !text.trim().is_empty()
        {
            set(&text);
        }
    });
    EPOCH.load(Relaxed) != 0
}

/// Sets the probe (empty: none). One line in the log each time.
pub fn set(text: &str) {
    let mut rules = Vec::new();
    let mut nodlss = false;
    let mut feedserial = false;
    let mut words: Vec<String> = Vec::new();
    for part in text.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let (action, terms) = part.split_once('=').unwrap_or((part, ""));
        let bit = match action {
            "drop" => DROP,
            "idle" => IDLE,
            "cut" => CUT,
            "twice" => TWICE,
            "keep" => 0,
            "flag" => {
                nodlss |= terms.split('+').any(|t| t == "nodlss");
                feedserial |= terms.split('+').any(|t| t == "feedserial");
                words.extend(terms.split('+').filter(|t| !t.is_empty()).map(str::to_owned));
                continue;
            }
            _ => {
                tracing::warn!(action, "perf probe: an action that is not drop, idle, cut, twice, keep or flag is ignored");
                continue;
            }
        };
        for term in terms.split('+').filter(|t| !t.is_empty()) {
            let (kind, name) = match term.split_once('/') {
                Some((k, n)) => (k, n),
                None if term == "all" || KINDS.contains(&term) => (term, ""),
                None => ("all", term),
            };
            let kind = KINDS.iter().position(|k| *k == kind).map(|k| k as u8);
            rules.push(Rule { action: bit, kind, part: name.to_owned() });
        }
    }
    let count = rules.len();
    *RULES.write().unwrap_or_else(|e| e.into_inner()) = rules;
    NODLSS.store(nodlss, Relaxed);
    FEEDSERIAL.store(feedserial, Relaxed);
    crate::draw::TABLE_LAZY_WORD.store(words.iter().any(|w| w == "tablelazy"), Relaxed);
    crate::draw::TABLE_WHOLE_WORD.store(words.iter().any(|w| w == "tablewhole"), Relaxed);
    *WORDS.write().unwrap_or_else(|e| e.into_inner()) = words;
    let epoch = EPOCH.fetch_add(1, Relaxed) + 1;
    tracing::warn!("perf probe {epoch}: `{text}` ({count} terms; a measurement, the picture is wrong while one is set)");
}

/// The `flag=feedserial` word of the current probe: with `LARP_FEED_PARALLEL=1` the fed heap's
/// announcements go one at a time under the feed's lock again while it is set
/// (`crate::heapfeed`), so one run measures both ways.
pub(crate) fn feedserial() -> bool {
    FEEDSERIAL.load(Relaxed)
}

/// Which probe is set, counted from 1 (0: none was ever set): for a caller
/// that reads the words once a probe.
pub(crate) fn epoch() -> u32 {
    EPOCH.load(Relaxed)
}

/// Whether the current probe has the `flag` word `name` (a study switch turned on inside one
/// start, base and lever in turn). False, with one load, while no probe was ever set.
pub fn word(name: &str) -> bool {
    if EPOCH.load(Relaxed) == 0 {
        return false;
    }
    WORDS.read().unwrap_or_else(|e| e.into_inner()).iter().any(|w| w == name)
}

/// The number after `prefix` in a `flag` word of the current probe (`spinflip500`: 500), if one
/// is there.
pub fn word_num(prefix: &str) -> Option<u64> {
    if EPOCH.load(Relaxed) == 0 {
        return None;
    }
    WORDS.read().unwrap_or_else(|e| e.into_inner()).iter().find_map(|w| w.strip_prefix(prefix)?.parse().ok())
}

/// Study words `<prefix><us>` (`spintick`, `spinflip`, `spinrp`, `spinpresent`): a spin of that
/// many microseconds where the caller stands, on that thread. Whether time added to one thread's
/// work there is added to the frame tells whether that work is on the path that ends the frame
/// (the slope test). Nothing while no probe is set.
pub fn study_spin(prefix: &str) {
    if let Some(us) = word_num(prefix).filter(|&us| us > 0 && us < 20_000) {
        let end = std::time::Instant::now() + std::time::Duration::from_micros(us);
        while std::time::Instant::now() < end {
            std::hint::spin_loop();
        }
    }
}

/// The `flag=nodlss` word of the current probe.
pub(crate) fn nodlss() -> bool {
    NODLSS.load(Relaxed)
}

/// The actions' bits for a pipeline of `kind` whose programs are named `names()`, kept in `cell`
/// for the current probe.
pub(crate) fn verdict(cell: &AtomicU32, kind: u8, names: impl FnOnce() -> String) -> u8 {
    let epoch = EPOCH.load(Relaxed);
    let kept = cell.load(Relaxed);
    if kept >> 8 == epoch & 0xff_ffff {
        return kept as u8;
    }
    let names = names();
    let rules = RULES.read().unwrap_or_else(|e| e.into_inner());
    let hit = |r: &Rule| r.kind.is_none_or(|k| k == kind) && (r.part.is_empty() || names.contains(r.part.as_str()));
    let verdict = if rules.iter().any(|r| r.action == 0 && hit(r)) {
        0
    } else {
        rules.iter().filter(|r| hit(r)).fold(0, |v, r| v | r.action)
    };
    // (`twice` is for draws: a dispatch run twice writes twice.)
    let verdict = if kind == COMPUTE { verdict & !(TWICE | CUT) } else { verdict };
    cell.store((epoch & 0xff_ffff) << 8 | u32::from(verdict), Relaxed);
    verdict
}

/// `LARP_PERF_CENSUS=1`, read once.
#[inline]
pub(crate) fn census() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PERF_CENSUS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!("LARP_PERF_CENSUS=1: the host's draw and dispatch calls are counted per pipeline (census-<stop>.txt per bench stop)");
        }
        on
    })
}

/// One pipeline's counts.
pub(crate) struct Entry {
    kind: u8,
    names: String,
    calls: AtomicU64,
    /// Mesh groups, thread groups, or vertices times instances, where the call says them.
    work: AtomicU64,
}

static ENTRIES: Mutex<Vec<Arc<Entry>>> = Mutex::new(Vec::new());

/// A new pipeline's entry.
pub(crate) fn entry(kind: u8, names: String) -> Arc<Entry> {
    let e = Arc::new(Entry { kind, names, calls: AtomicU64::new(0), work: AtomicU64::new(0) });
    ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).push(e.clone());
    e
}

impl Entry {
    pub(crate) fn count(&self, work: u64) {
        self.calls.fetch_add(1, Relaxed);
        self.work.fetch_add(work, Relaxed);
    }
}

/// Clears the counts (the bench, where a stop's hold begins).
pub fn census_reset() {
    if census() {
        for e in ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            e.calls.store(0, Relaxed);
            e.work.store(0, Relaxed);
        }
    }
}

/// Writes the counts since the last call as `census-<label>.txt` in `dir`, per frame over
/// `frames`, and clears them. With the census off: nothing.
pub fn census_dump(dir: &std::path::Path, label: &str, frames: u64) {
    if !census() {
        return;
    }
    let frames = frames.max(1) as f64;
    let mut rows: Vec<(u8, String, u64, u64)> = Vec::new();
    for e in ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let (calls, work) = (e.calls.swap(0, Relaxed), e.work.swap(0, Relaxed));
        if calls != 0 {
            rows.push((e.kind, e.names.clone(), calls, work));
        }
    }
    let mut text = format!("# census {label}: host calls a frame over {frames} frames; {} pipelines drawn\n", rows.len());
    for kind in 0..3u8 {
        let of: Vec<_> = rows.iter().filter(|r| r.0 == kind).collect();
        let calls: u64 = of.iter().map(|r| r.2).sum();
        text.push_str(&format!("# {}: {} pipelines, {:.1} calls a frame\n", KINDS[kind as usize], of.len(), calls as f64 / frames));
    }
    rows.sort_by(|a, b| b.2.cmp(&a.2));
    for (kind, names, calls, work) in rows {
        text.push_str(&format!("{}\t{:.2}\t{:.1}\t{names}\n", KINDS[kind as usize], calls as f64 / frames, work as f64 / frames));
    }
    if let Err(e) = std::fs::write(dir.join(format!("census-{label}.txt")), text) {
        tracing::warn!("perf census: not written: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_gives_each_kind_its_verdict() {
        set("drop=compute/Gather+mesh;twice=draw;keep=Tree;flag=nodlss");
        let v = |kind, names: &str| verdict(&AtomicU32::new(0), kind, || names.to_owned());
        assert_eq!(v(COMPUTE, "CS_Gather_Classified_2"), DROP);
        assert_eq!(v(COMPUTE, "CS_SkyMain"), 0);
        assert_eq!(v(MESH, "MS_VS_Transform PS_Textured"), DROP);
        assert_eq!(v(MESH, "MS_VS_Tree PS_Tree"), 0);
        assert_eq!(v(DRAW, "VS_Blit PS_Blit"), TWICE);
        assert!(nodlss());
        set("");
        assert_eq!(v(MESH, "MS_VS_Transform"), 0);
        assert!(!nodlss());
    }
}
