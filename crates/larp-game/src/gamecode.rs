//! Processor-time patches in the title's own code (`apps/larp`
//! `gamecode.rs`, each behind its own `LARP_GC_*` switch, all off by
//! default): where each one goes and the bytes that must stand there
//! before anything is written. Offsets are for one exact executable.

use crate::hooks::Function;

/// The places of one build.
#[derive(Debug, Clone, Copy)]
pub struct GameCode {
    /// BLAKE3 of the executable, hex.
    pub blake3: &'static str,
    /// `timed_spin_advance(counter, step, limit) -> bool` (0x144DAA230):
    /// adds `step` to `*counter` and, while the sum is under `limit`, burns
    /// `step` microseconds reading the performance counter. Two job loops
    /// (0x140340B60, 0x140573880) call it between looks at their item
    /// rings.
    pub timed_spin: Function,
    /// The 15-thread job pool's worker loop (0x14221C1F0), where it goes to
    /// sleep.
    pub worker_sleep: WorkerSleep,
    /// `global_float_read_locked() -> f32` (0x140070E00): takes and drops a
    /// global reader lock around the load of one aligned 32-bit float.
    pub float_read: Function,
    /// That float.
    pub float_read_value: usize,
    /// What the count of the draw record build reads (`LARP_GC_DRAWBUILD_COUNT`).
    pub draw_build: DrawBuild,
}

/// The draw record build `drawpacket_build(batch, entity, extra, pass, byte)`
/// (0x1435A3B80, in `hooks::HeapEvents`) as its count reads it. One call
/// fills one batch: an entity in one draw list. It takes two or three blocks
/// from the frame heap, the last of them the part table, walks the entity's
/// part lists into that table, writes the table back, then its header range.
/// The table has a short form (four bytes a part: the batch's flag, or the
/// entity's kind) and a long one (twelve bytes a part).
#[derive(Debug, Clone, Copy)]
pub struct DrawBuild {
    /// `frameheap_alloc_wrap(size, heap, align) -> address` (0x144E319C0):
    /// the build's allocator, and 17 other functions'. Its last call before
    /// the table's write-back is where the part walk starts.
    pub alloc: Function,
    pub batch_model_at: usize,
    pub batch_context_at: usize,
    /// A dword; the four view bits start at `batch_views_shift`.
    pub batch_views_at: usize,
    pub batch_views_shift: u32,
    pub batch_flags_at: usize,
    /// The flag that picks the short table, taken from another allocator and
    /// not written back.
    pub batch_flag_short: u32,
    pub batch_short_table_at: usize,
    pub batch_short_bytes_at: usize,
    pub batch_long_table_at: usize,
    pub batch_long_bytes_at: usize,
    /// Not 0 once the long table is built with counted parts.
    pub batch_long_count_at: usize,
    /// A byte; `entity_kind_short` picks the short table too.
    pub entity_kind_at: usize,
    pub entity_kind_short: u8,
    /// The pass ids (first, last) whose records are written `repeat` times.
    pub repeat_passes: &'static [(u32, u32)],
    pub repeat: u32,
}

impl DrawBuild {
    /// How many times a pass's records are written.
    pub fn repeat_of(&self, pass: u32) -> u32 {
        if self.repeat_passes.iter().any(|&(first, last)| (first..=last).contains(&pass)) { self.repeat } else { 1 }
    }
}

/// The sleep of a job worker. The loop holds its worker record in `rsi`
/// (+8 the pool, +0x10 the awake flag the waker counts and sets, +0x18 the
/// event) and the pool in `rdi` (+8 the priority rings, 0x6008 bytes each,
/// empty when the two dwords at +0 and +4 are equal; +0x18 the top ring's
/// index; +0x20 non-zero while the pool runs; +0x30 a second pool it also
/// takes jobs from). With no job it zeroes the flag, looks once more, then
/// loads the event and calls `wait_infinite(event)`.
#[derive(Debug, Clone, Copy)]
pub struct WorkerSleep {
    /// `mov rcx, [rsi+18h]` then the call.
    pub load: usize,
    pub load_old: &'static [u8],
    /// `mov rcx, rsi` and a no-op: the hook gets the worker record.
    pub load_new: &'static [u8],
    pub call: usize,
    pub call_old: [u8; 5],
    /// `wait_infinite(event)`, what the call named.
    pub wait: usize,
    pub wait_entry: &'static [u8],
    pub record_pool_at: usize,
    pub record_awake_at: usize,
    pub record_event_at: usize,
    pub pool_rings_at: usize,
    pub pool_top_at: usize,
    pub pool_running_at: usize,
    pub pool_second_at: usize,
    pub ring_size: usize,
}

const GAMECODE: &[GameCode] = &[GameCode {
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    timed_spin: Function {
        rva: 0x4DA_A230,
        entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x48, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x30],
        rip_relative: &[],
    },
    worker_sleep: WorkerSleep {
        load: 0x221_C3B9,
        load_old: &[0x48, 0x8B, 0x4E, 0x18],
        load_new: &[0x48, 0x89, 0xF1, 0x90],
        call: 0x221_C3BD,
        call_old: [0xE8, 0x0E, 0xC1, 0xF5, 0xFD],
        wait: 0x17_84D0,
        wait_entry: &[0xBA, 0xFF, 0xFF, 0xFF, 0xFF, 0x48, 0xFF, 0x25],
        record_pool_at: 0x8,
        record_awake_at: 0x10,
        record_event_at: 0x18,
        pool_rings_at: 0x8,
        pool_top_at: 0x18,
        pool_running_at: 0x20,
        pool_second_at: 0x30,
        ring_size: 0x6008,
    },
    float_read: Function {
        rva: 0x7_0E00,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40],
        rip_relative: &[],
    },
    float_read_value: 0x6DC_C3D0,
    draw_build: DrawBuild {
        alloc: Function { rva: 0x4E3_19C0, entry: &[0x48, 0x83, 0xEC, 0x28, 0x89, 0xD0], rip_relative: &[] },
        batch_model_at: 0,
        batch_context_at: 128,
        batch_views_at: 160,
        batch_views_shift: 15,
        batch_flags_at: 164,
        batch_flag_short: 4,
        batch_short_table_at: 104,
        batch_short_bytes_at: 112,
        batch_long_table_at: 136,
        batch_long_bytes_at: 144,
        batch_long_count_at: 148,
        entity_kind_at: 312,
        entity_kind_short: 8,
        repeat_passes: &[(22, 28), (48, 48), (85, 85)],
        repeat: 4,
    },
}];

/// The places of the build with this BLAKE3 hash, if we have them.
pub fn gamecode(blake3_hex: &str) -> Option<&'static GameCode> {
    GAMECODE.iter().find(|g| g.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sleep's call follows its load and names `wait_infinite`; the new
    /// load is as long as the old; every replaced entry holds a jump.
    #[test]
    fn the_table_is_consistent() {
        for g in GAMECODE {
            let s = &g.worker_sleep;
            assert_eq!(s.load + s.load_old.len(), s.call);
            assert_eq!(s.load_old.len(), s.load_new.len());
            let to = i32::from_le_bytes(s.call_old[1..].try_into().unwrap());
            assert_eq!((s.call + 5).wrapping_add_signed(to as isize), s.wait);
            assert!(g.timed_spin.entry.len() >= 5 && g.float_read.entry.len() >= 5);
            assert!(crate::hooks::hooks(g.blake3).is_some());
            let d = &g.draw_build;
            assert!(d.alloc.entry.len() >= 5);
            assert_eq!((d.repeat_of(21), d.repeat_of(22), d.repeat_of(28), d.repeat_of(48), d.repeat_of(84)), (1, 4, 4, 4, 1));
            // The build itself is hooked by the heap events, which the count rides on.
            assert!(crate::hooks::hooks(g.blake3).and_then(|h| h.heap_events).is_some());
        }
    }
}
