//! The fixed-function state a host list was last given, and title sets
//! equal to it left out (`LARP_GPU_SAME_STATE_ONCE`).
//!
//! The title sets its primitive topology, render targets, viewports,
//! scissors, blend factor, stencil reference and depth bounds on its list,
//! and the draw state passes each straight onto the host list
//! (`crate::draw::State::set_viewports` and the others): a set equal to
//! what the host list has costs the thread that records a host call and
//! changes nothing. [`Fixed`] keeps, per title list, what its host list
//! was last given of each, and says whether a set equals it.
//!
//! What the host list has is known only while nothing else set it. Where
//! anything does, [`Fixed::forget`] is called, and the next set of each
//! kind is passed whatever it is:
//!
//! - another host list (a reset, a cut at a wait, a part after a
//!   bottom-of-pipe write, a list given back and opened again): by its
//!   number ([`crate::host::HostList::id`], new at every reset and
//!   release), compared at every set;
//! - the draw state setting everything again on its host list
//!   (`crate::draw::State::set_again`: after a cut, after NGX, FSR, Ray
//!   Reconstruction's passes and the sharpening pass, after the pass that
//!   draws a depth plane's twin into the plane);
//! - that pass recorded and its state not yet replaced
//!   (`crate::host::HostList::pass_state_pending`): every set forgets
//!   first;
//! - the draw state cleared (a reset of the title's list, a state given
//!   back).
//!
//! The layer's own compute work on a title's host list (the clamp, the
//! check of indirect records, ray tracing's builds and copies) sets no
//! state kept here: compute pipelines and root signatures leave the
//! viewports, scissors, targets, topology, blend factor, stencil reference
//! and depth bounds as they were.
//!
//! Values are compared by their bits: a float set as -0 after 0, or one
//! NaN after another of other bits, is passed.
//!
//! The switch, read once:
//! - unset, or any value but the two below: every set is passed, nothing
//!   is compared or counted;
//! - `count`: every set is passed; those equal to what the host list has
//!   are counted;
//! - `1`: those are left out.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// What the switch asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// Unset: every set passed, nothing kept or counted.
    Passed,
    /// `count`: every set passed; equal ones counted.
    Counted,
    /// `1`: equal ones left out (and counted).
    Once,
}

/// The switch, read once:
/// - unset, or `1`: equal sets are left out (and counted);
/// - `0` (or `off` / `false`): every set is passed, nothing is compared or counted;
/// - `count`: every set is passed; those equal to what the host list has are counted.

impl Mode {
    fn of(value: Option<&str>) -> Mode {
        match value.map(str::trim) {
            None | Some("1") => Mode::Once,
            Some("count") => Mode::Counted,
            Some("0" | "off" | "false") => Mode::Passed,
            _ => Mode::Once,
        }
    }
}

fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = Mode::of(std::env::var("LARP_GPU_SAME_STATE_ONCE").ok().as_deref());
        match mode {
            Mode::Passed => {}
            Mode::Counted => tracing::info!(
                "fixed-function state: the title's sets equal to what its host list has are counted and passed all \
                 the same (LARP_GPU_SAME_STATE_ONCE=count)"
            ),
            Mode::Once => tracing::info!(
                "fixed-function state: the title's sets equal to what its host list has are left out \
                 (LARP_GPU_SAME_STATE_ONCE=1)"
            ),
        }
        mode
    })
}

/// Whether the switch is set (`count` or `1`): with it unset the draw state
/// takes none of the paths that ask [`Fixed`].
pub(crate) fn on() -> bool {
    mode() != Mode::Passed
}

/// The kinds of set, by their place in the counts.
const TOPOLOGY: usize = 0;
const TARGETS: usize = 1;
const VIEWPORTS: usize = 2;
const SCISSORS: usize = 3;
const BLEND: usize = 4;
const STENCIL: usize = 5;
const BOUNDS: usize = 6;
const KINDS: usize = 7;
const NAMES: [&str; KINDS] =
    ["topology", "targets", "viewports", "scissors", "blend factor", "stencil reference", "depth bounds"];

/// A view the host list is given as a render target or its depth target:
/// the host texture (its interface's address; 0 for a typed null view) and
/// the view's description as its six words (none: the texture's own).
pub(crate) type View = (usize, Option<[u32; 6]>);

/// One set of the title's, as the host list is to be given it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Set<'a> {
    /// The host's topology (after console topologies are mapped).
    Topology(i32),
    /// The colour targets in their slots, and the depth target.
    Targets(&'a [View], Option<View>),
    Viewports(&'a [D3D12_VIEWPORT]),
    Scissors(&'a [RECT]),
    /// None: the host's default factor.
    Blend(Option<&'a [f32; 4]>),
    Stencil(u32),
    DepthBounds(f32, f32),
}

impl Set<'_> {
    fn kind(&self) -> usize {
        match self {
            Set::Topology(_) => TOPOLOGY,
            Set::Targets(..) => TARGETS,
            Set::Viewports(_) => VIEWPORTS,
            Set::Scissors(_) => SCISSORS,
            Set::Blend(_) => BLEND,
            Set::Stencil(_) => STENCIL,
            Set::DepthBounds(..) => BOUNDS,
        }
    }
}

fn viewport_bits(v: &D3D12_VIEWPORT) -> [u32; 6] {
    [v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth].map(f32::to_bits)
}

fn rect_words(r: &RECT) -> [i32; 4] {
    [r.left, r.top, r.right, r.bottom]
}

/// What one set did ([`Fixed::ask_in`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Asked {
    /// The set equals what the host list was last given of its kind.
    pub(crate) equal: bool,
    /// It is not to be passed.
    pub(crate) left_out: bool,
}

/// What a host list was last given of each kind of set, while known
/// (the module header).
#[derive(Default)]
pub(crate) struct Fixed {
    /// The host list (`HostList::id`) the values are of; another: none
    /// is known.
    list: u64,
    /// The kinds whose value is known, one bit each by their place in the
    /// counts.
    known: u8,
    topology: i32,
    colour: Vec<View>,
    depth: Option<View>,
    viewports: Vec<[u32; 6]>,
    scissors: Vec<[i32; 4]>,
    blend: Option<[u32; 4]>,
    stencil: u32,
    bounds: [u32; 2],
}

impl Fixed {
    /// Nothing is known of what the host list has: the next set of each
    /// kind is passed. Counted when something was known.
    pub(crate) fn forget(&mut self) {
        if self.known != 0 {
            FORGOTTEN.fetch_add(1, Relaxed);
        }
        self.known = 0;
    }

    /// As a dropped and new one, keeping the vectors' room.
    pub(crate) fn clear(&mut self) {
        use crate::host::Reuse;
        self.list = 0;
        self.known = 0;
        self.colour.reuse();
        self.depth = None;
        self.viewports.reuse();
        self.scissors.reuse();
        self.blend = None;
    }

    /// Before `set` is passed to host list `list` (its number): whether it
    /// is to be left out, counted by kind. With the switch unset, false
    /// and nothing else.
    pub(crate) fn left_out(&mut self, list: u64, set: Set) -> bool {
        let mode = mode();
        if mode == Mode::Passed {
            return false;
        }
        let asked = self.ask_in(mode, list, set);
        let kind = set.kind();
        SENT[kind].fetch_add(u64::from(!asked.left_out), Relaxed);
        EQUAL[kind].fetch_add(u64::from(asked.equal), Relaxed);
        asked.left_out
    }

    /// [`Fixed::left_out`] under `mode`, uncounted: whether `set` equals
    /// what host list `list` was last given of its kind, and whether it is
    /// left out. A set that is passed is what the list has from here.
    pub(crate) fn ask_in(&mut self, mode: Mode, list: u64, set: Set) -> Asked {
        if mode == Mode::Passed {
            return Asked { equal: false, left_out: false };
        }
        if self.list != list {
            self.forget();
            self.list = list;
        }
        let bit = 1u8 << set.kind();
        let equal = self.known & bit != 0 && self.holds(&set);
        if equal && mode == Mode::Once {
            return Asked { equal, left_out: true };
        }
        if !equal {
            self.keep(&set);
        }
        self.known |= bit;
        Asked { equal, left_out: false }
    }

    /// Whether the kept value of `set`'s kind equals it.
    fn holds(&self, set: &Set) -> bool {
        match *set {
            Set::Topology(t) => self.topology == t,
            Set::Targets(colour, depth) => self.colour == colour && self.depth == depth,
            Set::Viewports(v) => {
                self.viewports.len() == v.len() && self.viewports.iter().zip(v).all(|(k, v)| *k == viewport_bits(v))
            }
            Set::Scissors(r) => {
                self.scissors.len() == r.len() && self.scissors.iter().zip(r).all(|(k, r)| *k == rect_words(r))
            }
            Set::Blend(f) => self.blend == f.map(|f| f.map(f32::to_bits)),
            Set::Stencil(s) => self.stencil == s,
            Set::DepthBounds(min, max) => self.bounds == [min.to_bits(), max.to_bits()],
        }
    }

    /// `set` is what the host list has of its kind from here.
    fn keep(&mut self, set: &Set) {
        match *set {
            Set::Topology(t) => self.topology = t,
            Set::Targets(colour, depth) => {
                self.colour.clear();
                self.colour.extend_from_slice(colour);
                self.depth = depth;
            }
            Set::Viewports(v) => {
                self.viewports.clear();
                self.viewports.extend(v.iter().map(viewport_bits));
            }
            Set::Scissors(r) => {
                self.scissors.clear();
                self.scissors.extend(r.iter().map(rect_words));
            }
            Set::Blend(f) => self.blend = f.map(|f| f.map(f32::to_bits)),
            Set::Stencil(s) => self.stencil = s,
            Set::DepthBounds(min, max) => self.bounds = [min.to_bits(), max.to_bits()],
        }
    }
}

/// Under the switch, since the last [`line`]: sets passed and sets equal
/// to what the host list had (left out with `1`), by kind; and how often
/// what a host list had was forgotten with something known.
static SENT: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static EQUAL: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static FORGOTTEN: AtomicU64 = AtomicU64::new(0);

/// For the frame line, under `LARP_GPU_SAME_STATE_ONCE` (nothing with it
/// unset): per frame and kind, the sets passed and those equal to what the
/// host list had, with what was done with them.
pub(crate) fn line(frames: f64) {
    let mode = mode();
    if mode == Mode::Passed {
        return;
    }
    let take = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / frames;
    let mut kinds = String::new();
    let (mut sent_all, mut equal_all) = (0.0, 0.0);
    for k in 0..KINDS {
        let (sent, equal) = (take(&SENT[k]), take(&EQUAL[k]));
        sent_all += sent;
        equal_all += equal;
        kinds.push_str(&format!("; {} {sent:.1} passed, {equal:.1} equal", NAMES[k]));
    }
    let forgotten = take(&FORGOTTEN);
    tracing::info!(
        "fixed-function state per frame (LARP_GPU_SAME_STATE_ONCE={}): {sent_all:.1} sets passed, {equal_all:.1} equal \
         to what the host list had, {}{kinds}; what a host list had forgotten {forgotten:.1} times",
        if mode == Mode::Once { "1" } else { "count" },
        if mode == Mode::Once { "left out" } else { "passed all the same" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vp(x: f32) -> D3D12_VIEWPORT {
        D3D12_VIEWPORT { TopLeftX: x, TopLeftY: 0.0, Width: 1920.0, Height: 1080.0, MinDepth: 0.0, MaxDepth: 1.0 }
    }

    fn rect(right: i32) -> RECT {
        RECT { left: 0, top: 0, right, bottom: 1080 }
    }

    /// Every kind, two sets each that differ.
    fn pairs() -> Vec<[Set<'static>; 2]> {
        static VP: [[D3D12_VIEWPORT; 1]; 2] = [
            [D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 1920.0, Height: 1080.0, MinDepth: 0.0, MaxDepth: 1.0 }],
            [D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 960.0, Height: 540.0, MinDepth: 0.0, MaxDepth: 1.0 }],
        ];
        static SC: [[RECT; 1]; 2] =
            [[RECT { left: 0, top: 0, right: 1920, bottom: 1080 }], [RECT { left: 0, top: 0, right: 960, bottom: 540 }]];
        static FACTOR: [[f32; 4]; 2] = [[1.0; 4], [0.5; 4]];
        static TARGETS: [[View; 2]; 2] = [[(0x1000, None), (0x2000, Some([28, 4, 0, 0, 0, 0]))], [(0x1000, None), (0x3000, None)]];
        vec![
            [Set::Topology(4), Set::Topology(5)],
            [Set::Targets(&TARGETS[0], None), Set::Targets(&TARGETS[1], None)],
            [Set::Viewports(&VP[0]), Set::Viewports(&VP[1])],
            [Set::Scissors(&SC[0]), Set::Scissors(&SC[1])],
            [Set::Blend(Some(&FACTOR[0])), Set::Blend(Some(&FACTOR[1]))],
            [Set::Stencil(0x80), Set::Stencil(0x81)],
            [Set::DepthBounds(0.0, 1.0), Set::DepthBounds(0.0, 0.5)],
        ]
    }

    #[test]
    fn the_switch_defaults_on_and_honors_zero_and_count() {
        assert_eq!(Mode::of(None), Mode::Once);
        assert_eq!(Mode::of(Some("1")), Mode::Once);
        assert_eq!(Mode::of(Some(" 1 ")), Mode::Once);
        assert_eq!(Mode::of(Some("count")), Mode::Counted);
        for off in ["0", " 0 ", "off", "false"] {
            assert_eq!(Mode::of(Some(off)), Mode::Passed, "{off:?}");
        }
    }

    #[test]
    fn unset_passes_every_set_and_keeps_nothing() {
        let mut f = Fixed::default();
        for [a, _] in pairs() {
            for _ in 0..3 {
                assert_eq!(f.ask_in(Mode::Passed, 1, a), Asked { equal: false, left_out: false });
            }
        }
        assert_eq!(f.known, 0);
    }

    #[test]
    fn the_first_set_of_each_kind_is_passed_and_a_repeat_left_out() {
        for mode in [Mode::Once, Mode::Counted] {
            let mut f = Fixed::default();
            for [a, b] in pairs() {
                assert_eq!(f.ask_in(mode, 7, a), Asked { equal: false, left_out: false }, "{a:?}");
                let again = f.ask_in(mode, 7, a);
                assert!(again.equal, "{a:?}");
                assert_eq!(again.left_out, mode == Mode::Once, "{a:?}");
                assert_eq!(f.ask_in(mode, 7, b), Asked { equal: false, left_out: false }, "{b:?}");
                assert_eq!(f.ask_in(mode, 7, a), Asked { equal: false, left_out: false }, "{a:?} after {b:?}");
            }
        }
    }

    #[test]
    fn kinds_are_kept_apart() {
        let mut f = Fixed::default();
        let pairs = pairs();
        for [a, _] in &pairs {
            f.ask_in(Mode::Once, 1, *a);
        }
        // A change of one kind leaves the others known.
        for (i, [_, b]) in pairs.iter().enumerate() {
            assert!(!f.ask_in(Mode::Once, 1, *b).left_out);
            for (j, [a, _]) in pairs.iter().enumerate() {
                if j > i {
                    assert!(f.ask_in(Mode::Once, 1, *a).left_out, "{a:?} after {b:?}");
                }
            }
        }
    }

    #[test]
    fn another_host_list_knows_nothing() {
        let mut f = Fixed::default();
        for [a, _] in pairs() {
            f.ask_in(Mode::Once, 1, a);
            assert!(f.ask_in(Mode::Once, 1, a).left_out);
        }
        for [a, _] in pairs() {
            assert_eq!(f.ask_in(Mode::Once, 2, a), Asked { equal: false, left_out: false }, "{a:?} on another list");
            assert!(f.ask_in(Mode::Once, 2, a).left_out);
        }
        // And back: the first list's number again is not taken as it was.
        for [a, _] in pairs() {
            assert!(!f.ask_in(Mode::Once, 1, a).left_out, "{a:?}");
        }
    }

    #[test]
    fn forget_and_clear_pass_the_next_set_of_every_kind() {
        let mut f = Fixed::default();
        for [a, _] in pairs() {
            f.ask_in(Mode::Once, 3, a);
        }
        f.forget();
        for [a, _] in pairs() {
            assert!(!f.ask_in(Mode::Once, 3, a).left_out, "{a:?} after forget");
            assert!(f.ask_in(Mode::Once, 3, a).left_out);
        }
        f.clear();
        for [a, _] in pairs() {
            assert!(!f.ask_in(Mode::Once, 3, a).left_out, "{a:?} after clear");
        }
    }

    #[test]
    fn lengths_count() {
        let mut f = Fixed::default();
        let two = [vp(0.0), vp(0.0)];
        assert!(!f.ask_in(Mode::Once, 1, Set::Viewports(&two[..1])).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Viewports(&two)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Viewports(&[])).left_out);
        assert!(f.ask_in(Mode::Once, 1, Set::Viewports(&[])).left_out);
        let rects = [rect(10), rect(10)];
        assert!(!f.ask_in(Mode::Once, 1, Set::Scissors(&rects)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Scissors(&rects[1..])).left_out);
        let colour = [(0x10, None), (0x20, None)];
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&colour, None)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&colour[..1], None)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&colour[..1], Some((0x30, None)))).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&[], Some((0x30, None)))).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&[], None)).left_out);
        assert!(f.ask_in(Mode::Once, 1, Set::Targets(&[], None)).left_out);
    }

    #[test]
    fn values_are_compared_by_their_bits() {
        let mut f = Fixed::default();
        assert!(!f.ask_in(Mode::Once, 1, Set::Viewports(&[vp(0.0)])).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Viewports(&[vp(-0.0)])).left_out);
        let nan = f32::from_bits(0x7fc0_0001);
        assert!(!f.ask_in(Mode::Once, 1, Set::Viewports(&[vp(nan)])).left_out);
        assert!(f.ask_in(Mode::Once, 1, Set::Viewports(&[vp(nan)])).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Viewports(&[vp(f32::from_bits(0x7fc0_0002))])).left_out);
        // The host's default blend factor is not taken for the same four
        // ones stated.
        assert!(!f.ask_in(Mode::Once, 1, Set::Blend(None)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Blend(Some(&[1.0; 4]))).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Blend(None)).left_out);
        assert!(f.ask_in(Mode::Once, 1, Set::Blend(None)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::DepthBounds(0.0, 1.0)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::DepthBounds(-0.0, 1.0)).left_out);
        // A view's description against none, and each word of it.
        let described = [(0x10, Some([28, 4, 0, 0, 0, 0]))];
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&described, None)).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&[(0x10, None)], None)).left_out);
        for word in 0..6 {
            assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&described, None)).left_out);
            let mut words = [28, 4, 0, 0, 0, 0];
            words[word] ^= 1;
            assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&[(0x10, Some(words))], None)).left_out, "word {word}");
        }
        // The same texture as depth or as a colour target.
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&[], Some((0x10, None)))).left_out);
        assert!(!f.ask_in(Mode::Once, 1, Set::Targets(&[(0x10, None)], None)).left_out);
    }

    /// Made-up runs of sets on made-up lists with forgets between: what
    /// `1` leaves out is what `count` counts, and every set left out
    /// equals the last one passed of its kind on its list since the last
    /// forget, as a model that keeps every set passed says.
    #[test]
    fn what_is_left_out_is_what_the_list_has() {
        let pairs = pairs();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..200 {
            let (mut once, mut counted) = (Fixed::default(), Fixed::default());
            // The model: per kind, the index of the last set passed on the
            // list, while known.
            let mut model: [Option<usize>; KINDS] = [None; KINDS];
            let mut list = 1;
            for _ in 0..300 {
                match next() % 20 {
                    0 => {
                        once.forget();
                        counted.forget();
                        model = [None; KINDS];
                    }
                    1 => {
                        list += 1;
                        model = [None; KINDS];
                    }
                    _ => {
                        let kind = (next() % KINDS as u64) as usize;
                        let which = (next() % 2) as usize;
                        let set = pairs[kind][which];
                        let a = once.ask_in(Mode::Once, list, set);
                        let c = counted.ask_in(Mode::Counted, list, set);
                        let held = model[kind] == Some(which);
                        assert_eq!(a.equal, held);
                        assert_eq!(c.equal, held);
                        assert_eq!(a.left_out, held);
                        assert!(!c.left_out);
                        model[kind] = Some(which);
                    }
                }
            }
        }
    }
}
