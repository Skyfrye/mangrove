//! Staged `DEFAULT`-heap VRAM copy of the 16 MiB raw-address directory for
//! non-ReBAR PCs where `Host::card_mapped_buffer` (`GPU_UPLOAD` heap) is
//! unavailable.
//!
//! ReBAR PCs never enter this path (`choose_directory_mode` picks `CardMapped`
//! unconditionally when `card_mapped_buffer` succeeds). On non-ReBAR PCs, this
//! path is on by default (`LARP_DIRECTORY_STAGED=0` falls back to `UPLOAD`
//! system RAM).
//!
//! Each shader-visible descriptor heap owns a versioned `StagedDirectory`
//! (a 16 MiB `DEFAULT`-heap buffer + its matching `COPIES + 1` descriptor run).
//! Lists hold `Arc<StagedDirectory>` for the version they recorded so occupied
//! descriptors and directory pages are never overwritten while older lists are
//! still in flight or queued. Dirty page entries are packed into a small
//! temporary upload buffer, coalesced into contiguous spans, and copied to VRAM
//! on the D3D12 copy queue (GPU-waiting on prior reader fences first, then
//! ordered ahead of the consuming graphics/compute list via `behind_copies`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use larp_shader::emit::MEMORY_PAGES;
use windows::Win32::Graphics::Direct3D12::{ID3D12DescriptorHeap, ID3D12Resource};

use crate::descriptor::host::HostHeap;
use crate::host::Host;
use crate::hostmem::Pool;
use crate::shadow::Shadow;

use super::COPIES;

pub(super) const ENTRY_BYTES: usize = size_of::<[u32; 2]>();

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Which backing path `memory.rs` selected for the 16 MiB address directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirectoryMode {
    /// Host supports `GPU_UPLOAD` (ReBAR): CPU-mapped directly in VRAM (unchanged).
    CardMapped,
    /// Non-ReBAR fallback: `DEFAULT`-heap VRAM copy updated via GPU copy queue.
    StagedVram,
    /// Non-ReBAR fallback with `LARP_DIRECTORY_STAGED=0`: `UPLOAD` heap in system RAM.
    UploadFallback,
}

pub(super) fn parse_directory_staged(env: Option<&str>) -> bool {
    env.is_none_or(|v| v.trim() != "0")
}

/// Decides the directory backing mode: ReBAR (`card_mapped_ok == true`) is
/// always unchanged (`CardMapped`); non-ReBAR (`card_mapped_ok == false`) uses
/// `StagedVram` unless `LARP_DIRECTORY_STAGED=0`.
pub(super) fn choose_directory_mode(card_mapped_ok: bool, staged_env: Option<&str>) -> DirectoryMode {
    if card_mapped_ok {
        DirectoryMode::CardMapped
    } else if parse_directory_staged(staged_env) {
        DirectoryMode::StagedVram
    } else {
        DirectoryMode::UploadFallback
    }
}

/// Whether `LARP_DIRECTORY_STAGED` allows staged VRAM fallback (on by default; `=0` off).
pub(super) fn choose_for_host(card_mapped_ok: bool) -> DirectoryMode {
    static ENV_ALLOWS: OnceLock<bool> = OnceLock::new();
    let allows = *ENV_ALLOWS.get_or_init(|| {
        parse_directory_staged(std::env::var("LARP_DIRECTORY_STAGED").ok().as_deref())
    });
    choose_directory_mode(card_mapped_ok, if allows { Some("1") } else { Some("0") })
}

/// Whether any staged VRAM directory has been created in this run.
/// Checked on the submit hot path (1 Acquire load; always `false` on ReBAR PCs).
#[inline]
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

#[derive(Default)]
struct StagedState {
    pending: BTreeMap<u32, [u32; 2]>,
    occupied: BTreeSet<u32>,
    readers: [u64; 2],
    /// Raw UAV descriptors do not themselves keep their backing `Shadow` buffers alive.
    copies: Vec<(u32, Arc<Shadow>)>,
}

impl StagedState {
    fn update(&mut self, page: u32, words: [u32; 2]) {
        self.pending.insert(page, words);
        if words[0] == 0 {
            self.occupied.remove(&page);
        } else {
            self.occupied.insert(page);
        }
    }

    /// Reseeds a recycled directory version once no list holds it anymore:
    /// queues `[0, 0]` clears for every previously occupied page that is no
    /// longer live, queues current `[copy_number, offset]` words for every live
    /// page, and resets reader fences and pinned shadows.
    fn reseed(&mut self, live_pages: &BTreeSet<u32>, entries: &[u32]) {
        for &stale in self.occupied.difference(live_pages) {
            self.pending.insert(stale, [0, 0]);
        }
        for &page in live_pages {
            self.pending.insert(page, entry_words(entries, page));
        }
        self.occupied.clone_from(live_pages);
        self.readers = [0; 2];
        self.copies.clear();
    }

    fn record_reader(&mut self, queue: usize, fence: u64) {
        if let Some(slot) = self.readers.get_mut(queue) {
            *slot = (*slot).max(fence);
        }
    }
}

#[inline]
fn entry_words(entries: &[u32], page: u32) -> [u32; 2] {
    let at = page as usize * 2;
    [entries[at], entries[at + 1]]
}

pub(crate) struct StagedDirectory {
    pub(crate) buffer: ID3D12Resource,
    pub(super) gpu: u64,
    pub(super) base: u32,
    /// Keeps the shader-visible descriptor heap alive while recorded lists bind this version.
    _heap: ID3D12DescriptorHeap,
    state: Mutex<StagedState>,
}

impl StagedDirectory {
    pub(super) fn new(host: &Host, heap: &HostHeap) -> Option<Arc<Self>> {
        // Committed `DEFAULT`-heap UAV buffer (created without CREATE_NOT_ZEROED -> zeroed by D3D12).
        let bytes = u64::from(MEMORY_PAGES) * ENTRY_BYTES as u64;
        let buffer = host.uav_buffer(Pool::Bind, bytes)?;
        let base = heap.dynamic(COPIES + 1)?;
        heap.null_raw_uav_at(base);
        crate::host::name(&buffer, || "title memory by address: directory, staged VRAM (DEFAULT heap)".into());
        // SAFETY: live device-local buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        ACTIVE.store(true, Ordering::Release);
        Some(Arc::new(Self {
            buffer,
            gpu,
            base,
            _heap: heap.heap.clone(),
            state: Mutex::default(),
        }))
    }

    pub(super) fn reseed(&self, live_pages: &BTreeSet<u32>, entries: &[u32]) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).reseed(live_pages, entries);
    }

    pub(super) fn changed(&self, dirty: &mut BTreeSet<u32>, entries: &[u32]) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for page in std::mem::take(dirty) {
            state.update(page, entry_words(entries, page));
        }
    }

    pub(super) fn hold_copies(&self, copies: impl Iterator<Item = (u32, Arc<Shadow>)>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.copies.clear();
        state.copies.extend(copies);
    }

    /// Clears descriptor slots before dropping pinned `Shadow` references on an
    /// idle retired version (`Arc::strong_count == 1`).
    pub(super) fn release_views(&self, heap: &HostHeap) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for (number, _) in state.copies.drain(..) {
            heap.null_raw_uav_at(self.base + 1 + number);
        }
    }

    /// Drains pending dirty page entries into a temporary upload buffer and
    /// returns coalesced copy spans together with the reader fence values the
    /// copy queue must wait for before overwriting `self.buffer`.
    pub(crate) fn prepare(&self, host: &Host) -> Option<Upload> {
        let (pending, readers) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.pending.is_empty() {
                return None;
            }
            (std::mem::take(&mut state.pending), state.readers)
        };
        let bytes = pending.len() * ENTRY_BYTES;
        let Some((buffer, mapping)) = host.upload_buffer(Pool::Upload, bytes as u64) else {
            crate::host::fail(format_args!(
                "title memory by address: could not allocate {bytes} bytes for staged directory updates"
            ));
        };
        let spans = pack(pending, |index, entry| {
            // SAFETY: `mapping` holds at least `bytes` writable upload bytes and
            // `index < pending.len()`.
            unsafe { mapping.add(index * ENTRY_BYTES).cast::<[u32; 2]>().write_unaligned(entry) };
        });
        Some(Upload { buffer, spans, readers })
    }

    pub(crate) fn read_by(&self, queue: usize, fence: u64) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).record_reader(queue, fence);
    }
}

pub(crate) struct Upload {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) spans: Vec<Span>,
    pub(crate) readers: [u64; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) from: u64,
    pub(crate) to: u64,
    pub(crate) len: u64,
}

/// Packs pending `(page -> [n, offset])` updates in ascending page order into
/// contiguous upload slots and coalesces adjacent pages into single copy spans.
pub(super) fn pack(pending: BTreeMap<u32, [u32; 2]>, mut write: impl FnMut(usize, [u32; 2])) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    let entry_bytes = ENTRY_BYTES as u64;
    for (index, (page, entry)) in pending.into_iter().enumerate() {
        write(index, entry);
        let to = u64::from(page) * entry_bytes;
        if let Some(last) = spans.last_mut()
            && last.to + last.len == to
        {
            last.len += entry_bytes;
        } else {
            spans.push(Span { from: index as u64 * entry_bytes, to, len: entry_bytes });
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_mode_leaves_rebar_unchanged_and_honors_disable_switch() {
        // ReBAR PCs (card_mapped_ok = true) stay on GPU_UPLOAD regardless of env var.
        assert_eq!(choose_directory_mode(true, None), DirectoryMode::CardMapped);
        assert_eq!(choose_directory_mode(true, Some("1")), DirectoryMode::CardMapped);
        assert_eq!(choose_directory_mode(true, Some("0")), DirectoryMode::CardMapped);

        // Non-ReBAR PCs (card_mapped_ok = false) stage in DEFAULT VRAM unless LARP_DIRECTORY_STAGED=0.
        assert_eq!(choose_directory_mode(false, None), DirectoryMode::StagedVram);
        assert_eq!(choose_directory_mode(false, Some("1")), DirectoryMode::StagedVram);
        assert_eq!(choose_directory_mode(false, Some("")), DirectoryMode::StagedVram);
        assert_eq!(choose_directory_mode(false, Some("0")), DirectoryMode::UploadFallback);
        assert_eq!(choose_directory_mode(false, Some(" 0 ")), DirectoryMode::UploadFallback);
    }

    #[test]
    fn pack_coalesces_adjacent_pages_and_keeps_latest_value() {
        let mut state = StagedState::default();
        state.update(7, [4, 0x2_0000]);
        state.update(2, [1, 0]);
        state.update(3, [2, 0x1_0000]);
        state.update(4, [2, 0x2_0000]);
        state.update(7, [0, 0]); // overwrite with clear

        let mut packed = Vec::new();
        let spans = pack(state.pending, |i, words| {
            assert_eq!(i, packed.len());
            packed.push(words);
        });
        assert_eq!(packed, vec![[1, 0], [2, 0x1_0000], [2, 0x2_0000], [0, 0]]);
        assert_eq!(
            spans,
            vec![
                Span { from: 0, to: 16, len: 24 },  // pages 2, 3, 4 joined
                Span { from: 24, to: 56, len: 8 },  // page 7 clear
            ]
        );
        assert_eq!(state.occupied, BTreeSet::from([2, 3, 4]));
    }

    #[test]
    fn reseed_clears_stale_pages_and_resets_readers() {
        let mut state = StagedState::default();
        state.update(1, [1, 0]);
        state.update(2, [2, 0]);
        state.update(2, [0, 0]); // cleared while still pending
        state.record_reader(0, 10);
        state.record_reader(1, 25);

        let entries = [0, 0, 0, 0, 0, 0, 3, 0x1_0000];
        state.reseed(&BTreeSet::from([3]), &entries);
        assert_eq!(
            state.pending,
            BTreeMap::from([(1, [0, 0]), (2, [0, 0]), (3, [3, 0x1_0000])])
        );
        assert_eq!(state.occupied, BTreeSet::from([3]));
        assert_eq!(state.readers, [0, 0]);
    }

    #[test]
    fn reader_fences_advance_monotonically_per_queue() {
        let mut state = StagedState::default();
        state.record_reader(0, 5);
        state.record_reader(0, 3); // older fence must not regress
        state.record_reader(1, 12);
        state.record_reader(0, 9);
        assert_eq!(state.readers, [9, 12]);
    }

    #[test]
    fn staged_bookkeeping_fuzz_oracle_matches_cpu_mirror_after_every_flush() {
        const PAGES: usize = 256;
        let mut seed = 0x57A6_ED17_2026_0505u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let mut mirror = vec![0u32; PAGES * 2];
        let mut occupied = BTreeSet::new();
        let mut vram = vec![0u8; PAGES * ENTRY_BYTES];
        let mut state = StagedState::default();

        for round in 0..400u64 {
            let ops = 1 + (next() as usize % 30);
            for _ in 0..ops {
                let page = (next() as usize % PAGES) as u32;
                let at = page as usize * 2;
                if next() % 3 == 0 {
                    mirror[at] = 0;
                    mirror[at + 1] = 0;
                    occupied.remove(&page);
                    state.update(page, [0, 0]);
                } else {
                    let n = 1 + (next() as u32 % 1023);
                    let off = (next() as u32 % 64) * 0x1_0000;
                    mirror[at] = n;
                    mirror[at + 1] = off;
                    occupied.insert(page);
                    state.update(page, [n, off]);
                }
            }

            // Periodically simulate recycling a version from a different state via reseed().
            if round % 25 == 24 {
                state.reseed(&occupied, &mirror);
            }

            // Simulate GPU copy execution of packed spans into `vram`.
            let pending = std::mem::take(&mut state.pending);
            let mut upload = vec![0u8; pending.len() * ENTRY_BYTES];
            let spans = pack(pending, |index, words| {
                let dst = &mut upload[index * ENTRY_BYTES..(index + 1) * ENTRY_BYTES];
                dst[0..4].copy_from_slice(&words[0].to_le_bytes());
                dst[4..8].copy_from_slice(&words[1].to_le_bytes());
            });
            for span in spans {
                let (from, to, len) = (span.from as usize, span.to as usize, span.len as usize);
                vram[to..to + len].copy_from_slice(&upload[from..from + len]);
            }

            // Verify every single page in simulated DEFAULT VRAM matches the CPU mirror.
            for page in 0..PAGES {
                let b = &vram[page * ENTRY_BYTES..(page + 1) * ENTRY_BYTES];
                let got_n = u32::from_le_bytes(b[0..4].try_into().unwrap());
                let got_off = u32::from_le_bytes(b[4..8].try_into().unwrap());
                assert_eq!(
                    (got_n, got_off),
                    (mirror[page * 2], mirror[page * 2 + 1]),
                    "round {round} page {page} diverged"
                );
            }
            assert_eq!(state.occupied, occupied, "round {round} occupied set mismatch");
        }
    }
}
