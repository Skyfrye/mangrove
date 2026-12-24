//! Bench study: what a command list of its own costs the card and the
//! submission. While a probe has the word `xe<n>` (1 or 2) every list sent
//! to a graphics queue is followed by `n` lists with nothing in them; with
//! `xl<n>` by `n` lists that only set the title's descriptor heaps, as each
//! of our lists does first. The time a frame gains, over the lists sent, is
//! the cost of one list, with no timer in the way. With `xc<n>` every
//! `ExecuteCommandLists` call is followed by `n` calls with one empty list:
//! the cost of a submission. Nothing in play.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Lists of each kind, used in turn: at two behind each of some 400 lists a
/// frame, five frames go by before one is sent again.
const KEPT: usize = 4096;

/// The heaps the title's lists set, as first seen while a probe was set.
static HEAPS: Mutex<Vec<Option<ID3D12DescriptorHeap>>> = Mutex::new(Vec::new());

/// A list set these heaps (`crate::draw`).
pub(crate) fn heaps_set(heaps: &[Option<ID3D12DescriptorHeap>]) {
    if crate::perfprobe::epoch() == 0 {
        return;
    }
    let mut kept = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    if kept.len() < heaps.len() {
        *kept = heaps.to_vec();
    }
}

struct Extra {
    lists: Vec<Option<ID3D12CommandList>>,
    /// What the lists were recorded on and set.
    _allocator: ID3D12CommandAllocator,
    _heaps: Vec<Option<ID3D12DescriptorHeap>>,
    next: AtomicUsize,
}

// SAFETY: closed lists and objects of the device, which any thread may use.
unsafe impl Send for Extra {}
// SAFETY: as above; `next` is an atomic.
unsafe impl Sync for Extra {}

fn make(queue: &ID3D12CommandQueue, heaps: Vec<Option<ID3D12DescriptorHeap>>) -> windows::core::Result<Extra> {
    // SAFETY: plain object creation; each list is closed before the next is
    // opened on the allocator.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        queue.GetDevice(&mut device)?;
        let device = device.ok_or_else(windows::core::Error::empty)?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let mut lists = Vec::with_capacity(KEPT);
        for _ in 0..KEPT {
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            if !heaps.is_empty() {
                list.SetDescriptorHeaps(&heaps);
            }
            list.Close()?;
            lists.push(Some(list.cast()?));
        }
        Ok(Extra { lists, _allocator: allocator, _heaps: heaps, next: AtomicUsize::new(0) })
    }
}

/// `lists`, each followed by the probe's lists, if a probe asks for any and
/// `queue` is a graphics queue.
pub(crate) fn padded(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) -> Option<Vec<Option<ID3D12CommandList>>> {
    if crate::perfprobe::epoch() == 0 {
        return None;
    }
    let (with_heaps, n) = match (crate::perfprobe::word_num("xl"), crate::perfprobe::word_num("xe")) {
        (Some(n), _) => (true, n),
        (None, Some(n)) => (false, n),
        _ => return None,
    };
    let n = usize::try_from(n).ok().filter(|n| (1..=2).contains(n))?;
    let extra = extra(queue, with_heaps)?;
    let mut all = Vec::with_capacity(lists.len() * (n + 1));
    for list in lists {
        all.push(list.clone());
        for _ in 0..n {
            all.push(extra.lists[extra.next.fetch_add(1, Ordering::Relaxed) % KEPT].clone());
        }
    }
    Some(all)
}

/// The probe's further calls behind one of ours, if it asks for any and
/// `queue` is a graphics queue.
pub(crate) fn more_calls(queue: &ID3D12CommandQueue) {
    let Some(n) = crate::perfprobe::word_num("xc") else {
        return;
    };
    let Some(extra) = extra(queue, false) else {
        return;
    };
    for _ in 0..n.min(2) {
        let list = extra.lists[extra.next.fetch_add(1, Ordering::Relaxed) % KEPT].clone();
        // SAFETY: a closed list of ours, not sent again within some frames.
        unsafe { queue.ExecuteCommandLists(&[list]) };
    }
}

/// The lists for a graphics queue, made at the first ask.
fn extra(queue: &ID3D12CommandQueue, with_heaps: bool) -> Option<&'static Extra> {
    // SAFETY: a plain query.
    if unsafe { queue.GetDesc() }.Type != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return None;
    }
    static MADE: [OnceLock<Option<Extra>>; 2] = [const { OnceLock::new() }; 2];
    MADE[usize::from(with_heaps)]
        .get_or_init(|| {
            let heaps = if with_heaps { HEAPS.lock().unwrap_or_else(|e| e.into_inner()).clone() } else { Vec::new() };
            let set = heaps.len();
            match make(queue, heaps) {
                Ok(extra) => {
                    tracing::info!(set, "list study: lists to send behind each of ours made (xe<n>, xl<n>)");
                    Some(extra)
                }
                Err(error) => {
                    tracing::warn!(%error, "list study: the lists could not be made");
                    None
                }
            }
        })
        .as_ref()
}
