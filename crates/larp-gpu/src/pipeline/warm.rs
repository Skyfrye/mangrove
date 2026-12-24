//! `LARP_PIPELINE_WARM=1` (off by default): the driver does its own work on a
//! host pipeline at the first `SetPipelineState` of it (up to 19 ms for a mesh
//! pipeline on an RTX 5080), which fell on the title's recording threads in
//! the middle of a frame. With the switch, the thread that created the
//! pipeline sets it once on a command list of its own, which is never
//! executed.
//!
//! Measured on an RTX 5080 (12-17, two runs each way): the first uses' time on
//! the recording threads fell from 1.4-1.6 s to 0.17-0.19 s over a 4 minute
//! drive, and from 0.47-0.50 to 0.15 s over a VIrage track; frames over 50 ms
//! did not change beyond the runs' scatter (on the track the long frames are
//! not first uses), and the card held 0.3-0.4 GB more, as every pipeline made
//! is warmed, used or not. Not for the tester profile as it stands.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12Device, ID3D12GraphicsCommandList, ID3D12PipelineState,
};

/// Pipelines recorded between two resets of a thread's allocator.
const PER_ALLOCATOR: u32 = 64;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PIPELINE_WARM").is_ok_and(|v| v.trim() == "1"))
}

/// Pipelines warmed and the time it took, ns.
static DONE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The figures so far, for `LARP_DRIVER_TIMES`' minute line.
pub(crate) fn done() -> (u64, u64) {
    (DONE[0].load(Relaxed), DONE[1].load(Relaxed))
}

struct Warmer {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    used: u32,
}

impl Warmer {
    fn new(device: &ID3D12Device) -> windows::core::Result<Warmer> {
        // SAFETY: a live device; the list is made open on the allocator and closed at once.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            Ok(Warmer { allocator, list, used: 0 })
        }
    }

    fn set(&mut self, pso: &ID3D12PipelineState) -> windows::core::Result<()> {
        // SAFETY: nothing of this allocator or list is ever executed, so both
        // may be reset as soon as the list is closed.
        unsafe {
            if self.used >= PER_ALLOCATOR {
                self.allocator.Reset()?;
                self.used = 0;
            }
            self.list.Reset(&self.allocator, None)?;
            self.list.SetPipelineState(pso);
            self.list.Close()?;
        }
        self.used += 1;
        Ok(())
    }
}

/// Sets `pso`, just created on `device`, on the calling thread's own list.
pub(crate) fn warm(device: &ID3D12Device, pso: &ID3D12PipelineState) {
    if !on() {
        return;
    }
    thread_local!(static MINE: RefCell<Option<Warmer>> = const { RefCell::new(None) });
    let began = Instant::now();
    MINE.with(|mine| {
        let mut mine = mine.borrow_mut();
        if mine.is_none() {
            match Warmer::new(device) {
                Ok(w) => *mine = Some(w),
                Err(e) => {
                    tracing::warn!("LARP_PIPELINE_WARM: no list of this thread's: {e}");
                    return;
                }
            }
        }
        match mine.as_mut().map(|w| w.set(pso)) {
            Some(Ok(())) => {
                DONE[0].fetch_add(1, Relaxed);
                DONE[1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            }
            // A list left open or a lost device: made again at the next pipeline.
            _ => *mine = None,
        }
    });
}
