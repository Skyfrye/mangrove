//! The drain diet's model: what a command touches, what a barrier call
//! holds, and when two accesses meet. Pure: no D3D12, no globals, no locks.
// (Exact accesses and several reasons are first made by the parts after
// the count-only one: until then only the tests make them.)
#![allow(dead_code)]

/// The layout a texture is used in by an access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Tex {
    /// Bound as a colour or depth target: no shader reads it until a
    /// layout change, which is sent at once. Two such uses of one texture
    /// do not meet: draws into a target, and clears of it, run in the
    /// order they were recorded in with no barrier between them.
    Target,
    /// Written or read through an unordered view in an unordered-access
    /// layout.
    Unordered,
    /// Written by a copy, a clear or a resolve, or in a layout shaders may
    /// read with no layout change.
    Plain,
}

/// What an access touches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Res {
    /// A title address range: first byte, and the byte after its last.
    Range(u64, u64),
    /// A title texture, by its object, and the layout it is used in.
    Texture(usize, Tex),
    /// Every buffer and every `Plain` texture.
    Readable,
    /// All a shader can reach: `Readable` and every `Unordered` texture.
    Shader,
    /// Everything, targets too (the layer's own work, history).
    All,
}

impl Res {
    /// Whether the two can be the same memory.
    pub(crate) fn meets(self, other: Res) -> bool {
        use Res::*;
        match (self, other) {
            (All, _) | (_, All) => true,
            (Range(a, b), Range(c, d)) => a < d && c < b && a < b && c < d,
            // (Two uses as a target need no barrier between them: the
            // host keeps draws and clears of one target in their order.)
            (Texture(a, ta), Texture(b, tb)) => a == b && !(ta == Tex::Target && tb == Tex::Target),
            (Range(..), Texture(..)) | (Texture(..), Range(..)) => false,
            (Shader, Texture(_, tex)) | (Texture(_, tex), Shader) => tex != Tex::Target,
            (Readable, Texture(_, tex)) | (Texture(_, tex), Readable) => tex == Tex::Plain,
            (Shader | Readable, Range(..) | Shader | Readable) | (Range(..), Shader | Readable) => true,
        }
    }

    /// Whether it names its memory (a range or a texture), not a class.
    pub(crate) fn exact(self) -> bool {
        matches!(self, Res::Range(..) | Res::Texture(..))
    }
}

/// One access of a command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Acc {
    pub(crate) res: Res,
    pub(crate) write: bool,
}

impl Acc {
    pub(crate) const fn read(res: Res) -> Acc {
        Acc { res, write: false }
    }

    pub(crate) const fn write(res: Res) -> Acc {
        Acc { res, write: true }
    }

    /// Whether the order of the two matters: they meet and one writes.
    pub(crate) fn conflicts(self, other: Acc) -> bool {
        (self.write || other.write) && self.res.meets(other.res)
    }
}

/// What a command the tracker cannot look into touches: everything, read
/// and written.
pub(crate) const BLIND: [Acc; 2] = [Acc::read(Res::All), Acc::write(Res::All)];

/// One barrier value of a call as the host is given it: sync before and
/// after, access before and after (the four values of
/// `crate::barriers::Global`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Tuple {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

impl Tuple {
    /// The full barrier (the title's pipeline sync, and what an unreadable
    /// group becomes): everything before, everything after. It orders what
    /// any other tuple orders.
    pub(crate) const FULL: Tuple = Tuple { sync: [1, 1], access: [0, 0] };
}

/// Why a title barrier call goes to the host where the title made it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NowWhy {
    /// A texture entry changes a layout.
    Layout,
    /// Texture entries only between equal layouts (they could be owed
    /// one day: the what-if S3).
    SameLayoutTexture,
    /// A depth texture's twin is copied at the call.
    Twin,
    /// A texture is given zeros at the call.
    Zeros,
    /// A group that cannot be read, or a value outside the title's
    /// mappings: the host is given a full barrier.
    Unknown,
    /// The title's pipeline sync.
    Sync,
    /// A legacy `ResourceBarrier` call.
    Legacy,
}

impl NowWhy {
    pub(crate) const COUNT: usize = 7;
    pub(crate) const NAMES: [&'static str; NowWhy::COUNT] =
        ["layout", "same-layout texture", "twin", "zeros", "unknown", "sync", "legacy"];
}

/// What a title barrier call is to the tracker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CallClass {
    /// Buffer entries only, at least one kept: it may be owed.
    BufferOnly,
    /// Buffer entries only, none kept: the host is given nothing.
    Empty,
    /// It goes now.
    Now(NowWhy),
}

/// Why owed calls were sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    /// A command met what ran before the list (or before a cut), and an
    /// owed value was not sent since.
    History,
    /// A command met an earlier exact write.
    Write,
    /// A command writes what an earlier one read.
    ReadThenWrite,
    /// A command that reads a class of memory (not exact) met a write.
    BlindReader,
    /// A write to a class of memory (not exact) was met.
    BlindWriter,
    /// Work of the layer's own that the tracker does not model.
    OwnWork,
    /// An indirect execution's record or counter.
    Indirect,
    /// A wait, a value write, a query or any other call that cuts; also
    /// a call that goes now and cannot carry the owed calls (the pipeline
    /// sync, a legacy transition).
    Cut,
    /// The list's close.
    ListEnd,
    /// Too many calls or entries owed.
    Cap,
    /// A program the fallback table keeps blind.
    Keep,
    /// The bisect switch's budget is used up.
    Budget,
}

impl Why {
    pub(crate) const COUNT: usize = 12;
    pub(crate) const NAMES: [&'static str; Why::COUNT] = [
        "history",
        "write",
        "read-then-write",
        "blind reader",
        "blind writer",
        "own work",
        "indirect",
        "cut",
        "list end",
        "cap",
        "keep",
        "budget",
    ];
}

/// What the tracker decides of a title barrier call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Decision {
    /// The host is given nothing (an empty call).
    Nothing,
    /// Held back: sent later, before the first command it could matter for.
    Owe,
    /// Sent where the title made it, in one host call with the `with_owed`
    /// calls owed until now.
    SendNow { with_owed: u32 },
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: Res = Res::Range(0x1000, 0x2000);

    #[test]
    fn ranges_meet_by_intersection_and_never_a_texture() {
        assert!(R.meets(Res::Range(0x1fff, 0x3000)));
        assert!(R.meets(Res::Range(0x800, 0x1001)));
        assert!(R.meets(Res::Range(0x1400, 0x1401)));
        assert!(!R.meets(Res::Range(0x2000, 0x3000)));
        assert!(!R.meets(Res::Range(0x800, 0x1000)));
        // (An empty range is no memory.)
        assert!(!R.meets(Res::Range(0x1800, 0x1800)));
        for tex in [Tex::Target, Tex::Unordered, Tex::Plain] {
            assert!(!R.meets(Res::Texture(0x1800, tex)));
            assert!(!Res::Texture(0x1800, tex).meets(R));
        }
    }

    #[test]
    fn textures_meet_by_identity_unless_both_uses_are_as_a_target() {
        for a in [Tex::Target, Tex::Unordered, Tex::Plain] {
            for b in [Tex::Target, Tex::Unordered, Tex::Plain] {
                let both_targets = a == Tex::Target && b == Tex::Target;
                assert_eq!(Res::Texture(7, a).meets(Res::Texture(7, b)), !both_targets, "{a:?} {b:?}");
                assert!(!Res::Texture(7, a).meets(Res::Texture(8, b)));
            }
        }
        // Two draws into one target, or a clear and a draw: the host keeps
        // their order. A copy into it, or a shader's view of it, is not so.
        let target = Acc::write(Res::Texture(7, Tex::Target));
        assert!(!target.conflicts(target));
        assert!(target.conflicts(Acc::write(Res::Texture(7, Tex::Plain))));
        assert!(target.conflicts(Acc::read(Res::Texture(7, Tex::Unordered))));
    }

    #[test]
    fn the_classes_meet_what_they_name() {
        let texture = |tex| Res::Texture(7, tex);
        // All: everything, targets too.
        for other in [R, texture(Tex::Target), texture(Tex::Unordered), texture(Tex::Plain), Res::Readable, Res::Shader, Res::All] {
            assert!(Res::All.meets(other) && other.meets(Res::All));
        }
        // Shader: buffers, unordered and plain textures, never a target.
        for (other, meets) in [
            (R, true),
            (texture(Tex::Target), false),
            (texture(Tex::Unordered), true),
            (texture(Tex::Plain), true),
            (Res::Readable, true),
            (Res::Shader, true),
        ] {
            assert_eq!(Res::Shader.meets(other), meets, "{other:?}");
            assert_eq!(other.meets(Res::Shader), meets, "{other:?}");
        }
        // Readable: buffers and plain textures.
        for (other, meets) in [
            (R, true),
            (texture(Tex::Target), false),
            (texture(Tex::Unordered), false),
            (texture(Tex::Plain), true),
            (Res::Readable, true),
        ] {
            assert_eq!(Res::Readable.meets(other), meets, "{other:?}");
            assert_eq!(other.meets(Res::Readable), meets, "{other:?}");
        }
    }

    #[test]
    fn two_accesses_conflict_when_they_meet_and_one_writes() {
        assert!(!Acc::read(R).conflicts(Acc::read(R)));
        assert!(Acc::read(R).conflicts(Acc::write(R)));
        assert!(Acc::write(R).conflicts(Acc::read(R)));
        assert!(Acc::write(R).conflicts(Acc::write(R)));
        assert!(!Acc::write(R).conflicts(Acc::write(Res::Range(0x2000, 0x3000))));
        assert!(!Acc::write(Res::Texture(7, Tex::Target)).conflicts(Acc::read(Res::Shader)));
        assert!(Acc::write(Res::Texture(7, Tex::Target)).conflicts(Acc::read(Res::All)));
    }

    #[test]
    fn the_names_are_in_the_order_of_the_reasons() {
        assert_eq!(NowWhy::NAMES[NowWhy::Legacy as usize], "legacy");
        assert_eq!(NowWhy::NAMES[NowWhy::SameLayoutTexture as usize], "same-layout texture");
        assert_eq!(Why::NAMES[Why::Budget as usize], "budget");
        assert_eq!(Why::NAMES[Why::ListEnd as usize], "list end");
        assert_eq!(Why::NAMES[Why::OwnWork as usize], "own work");
    }
}
