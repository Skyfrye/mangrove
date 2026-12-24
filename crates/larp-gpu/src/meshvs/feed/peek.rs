//! `LARP_MESHVS_FEED_DUMP=<file>` (for measuring, off by default): the index data of the first
//! [`STEPS`] steps after the bench's first hold begins, for work on the order of its triangles.
//! The file: a step's groups, then 384 words of each, step after step.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_HEAP_TYPE_READBACK, ID3D12GraphicsCommandList, ID3D12Resource};

use super::{GROUP_BYTES, STATE_BYTES, Step, buffer_in};

const STEPS: u32 = 24;
/// The most groups kept of a step.
const MOST: u64 = 4_096;

/// Steps still to copy; `u32::MAX`: not begun.
static LEFT: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIES: Mutex<Vec<Copied>> = Mutex::new(Vec::new());

struct Copied(ID3D12Resource);
// SAFETY: a free-threaded D3D12 buffer.
unsafe impl Send for Copied {}

fn file() -> Option<&'static str> {
    static FILE: OnceLock<Option<String>> = OnceLock::new();
    FILE.get_or_init(|| std::env::var("LARP_MESHVS_FEED_DUMP").ok().filter(|f| !f.is_empty() && super::asked())).as_deref()
}

/// A hold begins: the first one's steps are copied.
pub(crate) fn begin() {
    if file().is_some() {
        let _ = LEFT.compare_exchange(u32::MAX, STEPS, Relaxed, Relaxed);
    }
}

/// Behind a step's last wait on the list: its counters and index data copied, if asked for.
///
/// # Safety
/// `list` is recording, the step's buffers readable by copies.
pub(super) unsafe fn copy(list: &ID3D12GraphicsCommandList, step: &Step) {
    let Some(file) = file().filter(|_| step.turns.is_none()) else { return };
    let Ok(left) = LEFT.fetch_update(Relaxed, Relaxed, |n| (n != 0 && n != u32::MAX).then(|| n - 1)) else { return };
    let Some(host) = crate::host::host() else { return };
    let Ok(back) = buffer_in(&host.device, D3D12_HEAP_TYPE_READBACK, STATE_BYTES + MOST * GROUP_BYTES) else { return };
    // SAFETY: by the caller; the copy lives in `COPIES` until it was read.
    unsafe {
        list.CopyBufferRegion(&back, 0, &step.state, 0, STATE_BYTES);
        list.CopyBufferRegion(&back, STATE_BYTES, &step.corners, 0, MOST * GROUP_BYTES);
    }
    COPIES.lock().unwrap_or_else(|e| e.into_inner()).push(Copied(back));
    if left == 1 {
        std::thread::spawn(move || {
            // (long after the card has run them)
            std::thread::sleep(std::time::Duration::from_secs(4));
            write(file);
        });
    }
}

fn write(file: &str) {
    let copies = std::mem::take(&mut *COPIES.lock().unwrap_or_else(|e| e.into_inner()));
    let mut all: Vec<u8> = Vec::new();
    for Copied(back) in &copies {
        let mut at = std::ptr::null_mut();
        // SAFETY: a read-back buffer of this size the card has written; unmapped by its release.
        let bytes = unsafe {
            if back.Map(0, None, Some(&mut at)).is_err() {
                continue;
            }
            std::slice::from_raw_parts(at.cast::<u8>(), (STATE_BYTES + MOST * GROUP_BYTES) as usize)
        };
        let groups = u32::from_le_bytes(bytes[4..8].try_into().unwrap()).min(MOST as u32);
        all.extend_from_slice(&groups.to_le_bytes());
        all.extend_from_slice(&bytes[STATE_BYTES as usize..][..groups as usize * GROUP_BYTES as usize]);
    }
    let done = std::fs::write(file, &all);
    tracing::warn!(steps = copies.len(), bytes = all.len(), ok = done.is_ok(), "meshvs: LARP_MESHVS_FEED_DUMP written");
}
