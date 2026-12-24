//! How much of a buffer the title wrote in the write window that closes now.
//!
//! A close of a write lock sends a buffer the GPU owns up whole, and compares every page of a buffer
//! object with what it sent last. Some of the title's fills say how much they wrote: a count kept
//! beside the buffer, with nothing written past it.
//!
//! `LARP_FILLED_PART=1` (off by default): the close reads that part only.
//! - **Counted fills** ([`Count`]): title functions that fill the first items of one taken buffer.
//!   What reads the buffer reads below the count, so the rest of the copy may keep what it had.
//! - **The ray-traced scene's rings** ([`RingCount`]), filled by one title function that appends to
//!   each and counts: a page past the count is as it was when it was last sent, so what goes up is
//!   the same as with a look at every page. (With `LARP_CLOSE_HERE` only: [`crate::shadow`]'s closes.)
//!
//! `auto`: with 12 logical processors or more only. On 8 (RTX 5080, card-bound water, 12-23) the
//! middle frame stayed as it was; the slowest 1 % was longer in one run (+2.9 +- 0.9 ms, 8 pairs) and
//! not in the next (-0.9 +- 0.5, 4 pairs).
//!
//! `flag=nofp`: a bench probe turns it off inside a start with the switch on. Not in diagnostics
//! builds, whose check reads whole buffers.

use std::cell::Cell;
use std::sync::OnceLock;

use crate::wcheap::Resource;

/// Where a counted fill's object names the buffer it fills.
#[derive(Clone, Copy, Debug)]
pub enum To {
    /// The offset of a pointer to the buffer.
    Buffer(usize),
    /// The offset of a pointer to a ring, one of whose members it is.
    Ring(usize),
}

/// A counted fill: what its object (its first argument) says.
#[derive(Clone, Copy, Debug)]
pub struct Count {
    pub to: To,
    /// The offset of the count (a dword), and its bits.
    pub filled: usize,
    pub mask: u32,
    /// Bytes of an item.
    pub item: usize,
}

/// A ring the scene's fill appends to.
#[derive(Clone, Copy, Debug)]
pub struct RingCount {
    /// Where the pointer to the ring is.
    pub ring: usize,
    /// Where the counts of it are, each with its bytes (2 or 4): the least of them was written.
    pub counts: [(usize, u8); 2],
    /// Bytes of an item.
    pub item: usize,
}

static COUNTS: [OnceLock<Count>; 2] = [const { OnceLock::new() }; 2];
static RINGS: OnceLock<Vec<RingCount>> = OnceLock::new();

thread_local! {
    /// The counted fill open on this thread: which, and its object (0: none).
    static FILLING: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    /// The scene's fill is open on this thread.
    static SCENE: Cell<bool> = const { Cell::new(false) };
}

/// A buffer smaller than this goes up as at any close.
const LEAST: usize = 64 << 10;

/// Whether the switch is on. Asked before the title runs (its hooks are placed then or not at all).
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !cfg!(feature = "diagnostics") && crate::cpus::on_or_wide(std::env::var("LARP_FILLED_PART").ok().as_deref());
        if on {
            tracing::info!("LARP_FILLED_PART: a buffer whose fill says how much it wrote is read that far at its close");
        }
        on
    })
}

/// What counted fill `which` says. Told before the title runs.
pub fn counted(which: usize, count: Count) {
    let _ = COUNTS[which].set(count);
}

/// The rings of the scene's fill. Told before the title runs.
pub fn scene_rings(rings: Vec<RingCount>) {
    let _ = RINGS.set(rings);
}

/// Counted fill `which` of `object` runs on this thread for the length of `f`.
pub fn counted_filling<R>(which: usize, object: usize, f: impl FnOnce() -> R) -> R {
    let before = FILLING.with(|c| c.replace((which, object)));
    let result = f();
    FILLING.with(|c| c.set(before));
    result
}

/// The scene's fill runs on this thread for the length of `f`.
pub fn scene_filling<R>(f: impl FnOnce() -> R) -> R {
    let before = SCENE.with(|c| c.replace(true));
    let result = f();
    SCENE.with(|c| c.set(before));
    result
}

/// How many bytes from its start the fill under way on this thread wrote of `resource`, whose write
/// lock closes; `None` if none is under way, if it is another buffer's, or if that is all of it.
pub(crate) fn part(resource: &Resource) -> Option<u64> {
    if resource.len < LEAST {
        return None;
    }
    let (which, object) = FILLING.with(Cell::get);
    let scene = SCENE.with(Cell::get);
    if (object == 0 && !scene) || crate::perfprobe::word("nofp") {
        return None;
    }
    // SAFETY: the title's object, alive while its function runs on this thread, and the title's own
    // rings and counts, in its image and its heap, which that function reads and writes.
    unsafe {
        if object != 0
            && let Some(count) = COUNTS[which].get()
        {
            let ours = match count.to {
                To::Buffer(at) => memory_of(read(object + at)) == resource.memory,
                To::Ring(at) => has(read(object + at), resource.memory),
            };
            if ours {
                let filled = ((object + count.filled) as *const u32).read_unaligned() & count.mask;
                return bytes(filled as usize, count.item, resource.len);
            }
        }
        if scene && let Some(rings) = RINGS.get() {
            let ring = rings.iter().find(|r| has(read(r.ring), resource.memory))?;
            let filled = ring.counts.iter().map(|&(at, size)| match size {
                2 => (at as *const u16).read_volatile() as usize,
                _ => (at as *const u32).read_volatile() as usize,
            });
            return bytes(filled.min()?, ring.item, resource.len);
        }
    }
    None
}

/// `filled` items of `item` bytes, in whole blocks of 256 and one at least; `None` if that is all of
/// a buffer of `len` bytes, or more.
fn bytes(filled: usize, item: usize, len: usize) -> Option<u64> {
    let bytes = filled.checked_mul(item)?.max(1).checked_next_multiple_of(256)?;
    (bytes < len).then_some(bytes as u64)
}

/// The pointer at `at`.
///
/// # Safety
/// `at` is readable.
unsafe fn read(at: usize) -> usize {
    // SAFETY: by the contract.
    unsafe { (at as *const usize).read_unaligned() }
}

/// A title buffer's memory (`crate::wcheap::Resource`: +0x18), 0 for no buffer.
///
/// # Safety
/// `buffer` is null or a title buffer that is alive.
unsafe fn memory_of(buffer: usize) -> usize {
    // SAFETY: by the contract.
    if buffer == 0 { 0 } else { unsafe { read(buffer + 0x18) } }
}

/// Whether the buffer with that `memory` is a member of the title's `ring` (members +0, two of them,
/// or three with bit 1 of the flags at +0x18).
///
/// # Safety
/// `ring` is null or a title ring that is alive.
unsafe fn has(ring: usize, memory: usize) -> bool {
    // SAFETY: by the contract.
    unsafe {
        let members = if ring == 0 {
            0
        } else if ((ring + 0x18) as *const u32).read_unaligned() & 2 != 0 {
            3
        } else {
            2
        };
        memory != 0 && (0..members).any(|i| memory_of(read(ring + 8 * i)) == memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(memory: usize, len: usize) -> Resource {
        Resource { mem_flags: 0, bind: 0, memory, len }
    }

    #[test]
    fn a_part_is_whole_blocks_and_never_the_whole() {
        assert_eq!(bytes(0, 4, 1 << 20), Some(256));
        assert_eq!(bytes(64, 4, 1 << 20), Some(256));
        assert_eq!(bytes(65, 4, 1 << 20), Some(512));
        assert_eq!(bytes((1 << 18) - 1, 4, 1 << 20), None);
        assert_eq!(bytes(1 << 18, 4, 1 << 20), None);
        assert_eq!(bytes(usize::MAX, 4, 1 << 20), None);
    }

    #[test]
    fn a_fill_is_found_by_its_own_buffer_only() {
        const LEN: usize = 1 << 20;
        // Title buffers as the layer reads them: the memory at +0x18.
        let buffers: Vec<[usize; 4]> = (1..=6).map(|i| [0, 0, 0, i * 0x10_0000]).collect();
        let at = |i: usize| buffers[i].as_ptr() as usize;
        // Rings: members, then the flags at +0x18.
        let two = [at(0), at(1), at(2), 0];
        let three = [at(2), at(3), at(4), 2];
        let (two, three) = (two.as_ptr() as usize, three.as_ptr() as usize);
        // An object with a pointer to a buffer at 0 and to a ring at 8, and a count at 16.
        let object = [at(5), two, 0xF000_0000_0000_0100u64 as usize];
        let object = object.as_ptr() as usize;
        let (small, large) = (300u16, 7000u32);
        counted(0, Count { to: To::Buffer(0), filled: 16, mask: !0, item: 4 });
        counted(1, Count { to: To::Ring(8), filled: 16, mask: 0xF0, item: 64 });
        let holder = three;
        scene_rings(vec![RingCount {
            ring: &raw const holder as usize,
            counts: [(&raw const large as usize, 4), (&raw const small as usize, 2)],
            item: 116,
        }]);
        let part_of = |i: usize| part(&resource((i + 1) * 0x10_0000, LEN));
        assert_eq!(part_of(5), None);
        assert_eq!(counted_filling(0, object, || (part_of(5), part_of(0))), (Some(1024), None));
        // (The count's bits outside the mask are other things: 0x100 & 0xF0 is none.)
        assert_eq!(counted_filling(1, object, || [0, 1, 2, 5].map(part_of)), [Some(256), Some(256), None, None]);
        let scene = scene_filling(|| {
            let ring = [1, 2, 3, 4].map(part_of);
            // A counted fill inside it, and the scene's again behind it.
            let inside = counted_filling(0, object, || (part_of(5), part_of(3)));
            (ring, inside, part_of(3), part_of(5))
        });
        let want = Some((300u64 * 116).next_multiple_of(256));
        assert_eq!(scene, ([None, want, want, want], (Some(1024), want), want, None));
        assert_eq!((part_of(3), part_of(5)), (None, None));
        // A small buffer is not looked at.
        assert_eq!(scene_filling(|| part(&resource(4 * 0x10_0000, LEAST - 1))), None);
    }
}
