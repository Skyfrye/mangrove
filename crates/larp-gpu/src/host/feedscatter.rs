//! `LARP_FEED_SCATTER=1` (off by default): with `LARP_FEED_MIRROR=1` on a
//! host with no heaps in the card's memory that the CPU maps (no Resizable
//! BAR, or `LARP_NO_GPU_UPLOAD=1`), a submission's written ranges of the fed
//! graphics heap go from the mirror to the card's buffer in one compute
//! dispatch ([`Host::heap_scatter`]) instead of one `CopyBufferRegion` each
//! on the copy queue.
//!
//! Measured before it (12-18, runs nr-mir1/nr-mir3, RTX 5080 night street,
//! upload heaps taken away): ~19-20k copies a frame cost the submitting
//! thread 6.3 ms of `CopyBufferRegion` calls (~0.3 us each) and 8 ms of
//! recording in all; most gaps between ranges are under 256 bytes, which may
//! not be bridged (the card may write them).
//!
//! What is written: exactly the bytes of the ranges, no other. The ranges
//! (sorted, apart, `crate::heapfeed` joins them) are cut into pieces of at
//! most [`PIECE`] bytes at multiples of [`PIECE`] ([`plan`]), so a cut is on
//! a word boundary; a group of 64 lanes copies a piece: its whole words as
//! words, and each word it holds only some bytes of (a range's first or last
//! word) by a compare-exchange that replaces those bytes only, so another
//! range's bytes in the same word, or the card's own writes there, are kept
//! whatever runs beside it. The test `scatter_is_exact_on_the_card` checks
//! it byte for byte against the CPU.
//!
//! Where it runs: a compute queue of its own, spliced into the copy queue's
//! order. It waits for everything sent to the copy queue before it (the
//! copy fence signalled behind it), and the copy queue waits for the
//! scatter before anything sent to it after; host queues go behind the copy
//! fence as before ([`Host::behind_copies`]). So the scatter is where the
//! copies would have been on the copy queue: after every earlier copy of the
//! same bytes and every wait the copy queue was given, before every later
//! copy and before the submission's lists. Fewer ranges than
//! `LARP_FEED_SCATTER_MIN` (default [`LEAST`]) still go as copies.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use super::{COPIES_UNSIGNALLED, FINISHED, Host, fail, keep_small};

/// `LARP_FEED_SCATTER=1`.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FEED_SCATTER").is_ok_and(|v| v.trim() == "1"))
}

/// Below this many ranges a send goes as copies on the copy queue: the
/// splice's queue calls cost about as much as ~100 copies.
const LEAST: usize = 128;

/// `LARP_FEED_SCATTER_MIN=<ranges>` ([`LEAST`] unset).
fn least() -> usize {
    static LEAST_SET: OnceLock<usize> = OnceLock::new();
    *LEAST_SET.get_or_init(|| {
        std::env::var("LARP_FEED_SCATTER_MIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(LEAST)
    })
}

/// A piece's most bytes, and the grid pieces are cut on: 64 lanes, 4 words
/// each.
pub(crate) const PIECE: u64 = 1024;

/// Groups in x of a dispatch at most (the rest go in y).
const WIDTH: u32 = 65_535;

// Written for both compilers `D3DCompile` may be (see `crate::indirect`):
// structured word buffers on root descriptors, no `[allow_uav_condition]`.
pub(crate) const SOURCE: &str = r#"
cbuffer Scatter : register(b0) {
    uint pieces;
    uint width;
};
// The mirror and the heap from their first byte, as words; the pieces
// (first byte, bytes), sorted and apart, each inside one 1,024-byte block.
StructuredBuffer<uint> mirror : register(t0);
StructuredBuffer<uint2> list : register(t1);
RWStructuredBuffer<uint> heap : register(u0);

// Bytes [lo, hi) of word w (0 <= lo < hi <= 4, not the whole word): those
// bytes of the heap's word replaced by the mirror's, the others kept as
// whatever holds them when the exchange lands.
void part(uint w, uint lo, uint hi) {
    uint mask = ((1u << ((hi - lo) * 8u)) - 1u) << (lo * 8u);
    uint bytes = mirror[w] & mask;
    uint old = heap[w];
    [loop]
    for (uint tries = 0; tries < 65536; tries++) {
        uint seen;
        InterlockedCompareExchange(heap[w], old, (old & ~mask) | bytes, seen);
        if (seen == old) {
            break;
        }
        old = seen;
    }
}

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint piece = group.y * width + group.x;
    if (piece >= pieces) {
        return;
    }
    uint2 p = list[piece];
    uint a = p.x;
    uint b = p.x + p.y;
    // Its whole words [first, end).
    uint first = (a + 3u) >> 2;
    uint end = b >> 2;
    if (first < end) {
        [loop]
        for (uint w = first + lane; w < end; w += 64u) {
            heap[w] = mirror[w];
        }
        if (lane == 0u && (a & 3u) != 0u) {
            part(a >> 2, a & 3u, 4u);
        }
        if (lane == 1u && (b & 3u) != 0u) {
            part(b >> 2, 0u, b & 3u);
        }
    } else if (lane == 0u) {
        // No whole word: one word, or the ends of two.
        uint wa = a >> 2;
        uint wb = (b - 1u) >> 2;
        if (wa == wb) {
            part(wa, a & 3u, ((b - 1u) & 3u) + 1u);
        } else {
            part(wa, a & 3u, 4u);
            part(wb, 0u, b & 3u);
        }
    }
}
"#;

/// The scatter's root signature and pipeline.
pub(crate) struct Pipeline {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
}

impl Pipeline {
    /// Compiled and made on `device`: constants b0 (pieces, groups in x),
    /// SRVs t0 (mirror) and t1 (pieces), UAV u0 (heap).
    pub(crate) fn make(device: &ID3D12Device) -> windows::core::Result<Pipeline> {
        Self::make_from(device, SOURCE)
    }

    /// [`Pipeline::make`] of `source` (the tests' broken scatters).
    fn make_from(device: &ID3D12Device, source: &str) -> windows::core::Result<Pipeline> {
        let code = super::compile(source, s!("main"), s!("cs_5_1"))?;
        let root = super::root_signature_from_params(
            device,
            &[
                super::root_param_constants(0, 2),
                super::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
                super::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
                super::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            ],
        )?;
        // SAFETY: the code and root signature live through the call.
        let pso = unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?
        };
        Ok(Pipeline { root, pso })
    }

    /// Records the scatter of `pieces` pieces listed at `list` (words of
    /// [`plan`]) from the buffer at `from` to the buffer at `to`, both
    /// addressed from the heap's first byte.
    ///
    /// # Safety
    /// `list` is a compute or direct list, open; the addresses are live
    /// buffers' (the heap's a UAV buffer) holding every piece's bytes.
    pub(crate) unsafe fn record(&self, list: &ID3D12GraphicsCommandList, from: u64, pieces_at: u64, to: u64, pieces: u32) {
        if pieces == 0 {
            return;
        }
        let width = pieces.min(WIDTH);
        let height = pieces.div_ceil(WIDTH);
        let constants = [pieces, width];
        // SAFETY: as the caller says.
        unsafe {
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, from);
            list.SetComputeRootShaderResourceView(2, pieces_at);
            list.SetComputeRootUnorderedAccessView(3, to);
            list.Dispatch(width, height, 1);
        }
    }
}

/// `ranges` `(offset, len)`, sorted and apart, as pieces `[offset, len]` of
/// at most [`PIECE`] bytes cut at multiples of it, appended to `out` in
/// order. Each range ends at or below `limit` (at most `u32::MAX`), else
/// nothing is appended and `false` returned.
pub(crate) fn plan(ranges: &[(u64, u64)], limit: u64, out: &mut Vec<[u32; 2]>) -> bool {
    if limit > u64::from(u32::MAX) || ranges.iter().any(|&(at, len)| at.checked_add(len).is_none_or(|end| end > limit)) {
        return false;
    }
    for &(at, len) in ranges {
        let end = at + len;
        let mut from = at;
        while from < end {
            let to = ((from / PIECE + 1) * PIECE).min(end);
            out.push([from as u32, (to - from) as u32]);
            from = to;
        }
    }
    true
}

/// The scatter's queue, its fence and pipeline, made at the first scatter.
struct Gpu {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    pipeline: Pipeline,
    /// The last value signalled on `fence`.
    sent: AtomicU64,
    /// [`PUT`] as it was after the last scatter's splice: the copy queue got
    /// nothing since if it is the same.
    put_seen: AtomicU64,
}

// SAFETY: D3D12 queues, fences, root signatures and pipelines are
// free-threaded; the counters are atomics, used under the submission lock.
unsafe impl Send for Gpu {}
// SAFETY: as above.
unsafe impl Sync for Gpu {}

fn gpu(device: &ID3D12Device) -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| {
        let made = (|| -> windows::core::Result<Gpu> {
            let pipeline = Pipeline::make(device)?;
            // SAFETY: plain creation on our device.
            let (queue, fence) = unsafe {
                let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                (queue, fence)
            };
            super::name(&queue, || "the fed graphics heap's scatter queue (LARP_FEED_SCATTER)".into());
            Ok(Gpu { queue, fence, pipeline, sent: AtomicU64::new(0), put_seen: AtomicU64::new(u64::MAX) })
        })();
        match made {
            Ok(gpu) => {
                tracing::info!(
                    "the fed graphics heap's sends of {} ranges or more go from its mirror to the card in one compute \
                     dispatch on a queue of their own, spliced into the copy queue's order (LARP_FEED_SCATTER=1; \
                     LARP_FEED_SCATTER_MIN), not as one copy each",
                    least()
                );
                Some(gpu)
            }
            Err(e) => {
                tracing::warn!(error = %e, "the fed graphics heap's scatter (LARP_FEED_SCATTER=1) could not be made; copies as before");
                None
            }
        }
    })
    .as_ref()
}

/// Things put on the copy queue (lists sent, waits): counted where they are
/// put, under the submission lock. A scatter waits for the copy queue only
/// if it got something since the last scatter's splice.
pub(super) static PUT: AtomicU64 = AtomicU64::new(0);

/// An upload buffer for a scatter's pieces, mapped, kept with the
/// submission it went ahead of.
struct Listed {
    number: u64,
    buffer: ID3D12Resource,
    data: *mut u8,
    bytes: u64,
}

// SAFETY: the mapping is the buffer's, written only by the thread that took
// the entry out of the pool.
unsafe impl Send for Listed {}

static LISTED: Mutex<Vec<Listed>> = Mutex::new(Vec::new());

/// A pieces buffer of at least `bytes` whose last submission has finished,
/// or a new one.
fn listed(host: &Host, bytes: u64) -> Option<Listed> {
    let finished = FINISHED.load(Ordering::Acquire);
    {
        let mut pool = LISTED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = pool.iter().position(|l| l.number <= finished && l.bytes >= bytes) {
            return Some(pool.swap_remove(i));
        }
    }
    let bytes = bytes.next_power_of_two().max(64 << 10);
    let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?;
    super::name(&buffer, || "the fed graphics heap's scatter pieces (LARP_FEED_SCATTER)".into());
    Some(Listed { number: 0, buffer, data, bytes })
}

fn keep_listed(mut listed: Listed, number: u64) {
    listed.number = number;
    LISTED.lock().unwrap_or_else(|e| e.into_inner()).push(listed);
}

/// Since the last line: scatters, the ranges and pieces they carried, their
/// bytes; sends left to the copy queue as too few ranges; and scatters that
/// could not be made (copies instead).
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The scatter's line, per frame, at the frame line (`crate::heapfeed::line`).
pub(crate) fn line(frames: f64) {
    if !wanted() || frames <= 0.0 {
        return;
    }
    let c = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    tracing::info!(
        "the fed graphics heap's scatter (LARP_FEED_SCATTER=1), per frame: {:.1} dispatches of {:.0} ranges in {:.0} \
         pieces ({:.2} MB); {:.1} sends left as copies (fewer than {} ranges), {:.1} that could not be scattered",
        c[0],
        c[1],
        c[2],
        c[3] / 1e6,
        c[4],
        least(),
        c[5],
    );
}

impl Host {
    /// Ahead of submission `number`'s lists, under the submission lock, as
    /// [`Host::copy_send`]: the bytes of `ranges` (sorted, apart) copied from
    /// `from` (the mirror) to `to` (the fed heap's buffer) at the same
    /// offsets by one compute dispatch spliced into the copy queue's order
    /// ([`self`]). `limit`: the bytes both buffers have. `false` (nothing
    /// sent) where the switch is off, the ranges are fewer than
    /// `LARP_FEED_SCATTER_MIN`, or the scatter could not be made: the
    /// caller sends copies.
    pub(crate) fn heap_scatter(
        &self,
        number: u64,
        to: &ID3D12Resource,
        from: &ID3D12Resource,
        limit: u64,
        ranges: &[(u64, u64)],
    ) -> bool {
        if !wanted() {
            return false;
        }
        if ranges.len() < least() {
            COUNTS[4].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let began = crate::submitzones::mark();
        let sent = self.heap_scatter_send(number, to, from, limit, ranges);
        if !sent {
            COUNTS[5].fetch_add(1, Ordering::Relaxed);
        }
        crate::submitzones::add(crate::submitzones::Place::Scatter, began);
        sent
    }

    fn heap_scatter_send(
        &self,
        number: u64,
        to: &ID3D12Resource,
        from: &ID3D12Resource,
        limit: u64,
        ranges: &[(u64, u64)],
    ) -> bool {
        thread_local! {
            static PIECES: std::cell::RefCell<Vec<[u32; 2]>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let Some(gpu) = gpu(&self.device) else { return false };
        PIECES.with(|cell| {
            let mut pieces = cell.borrow_mut();
            pieces.clear();
            if !plan(ranges, limit, &mut pieces) || pieces.is_empty() {
                return false;
            }
            let bytes = (pieces.len() * std::mem::size_of::<[u32; 2]>()) as u64;
            let Some(listed) = listed(self, bytes) else { return false };
            // SAFETY: the buffer's mapping holds `bytes` or more; no
            // submission that may read it is running (its last finished).
            unsafe { std::ptr::copy_nonoverlapping(pieces.as_ptr().cast::<u8>(), listed.data, bytes as usize) };
            let Some((lease, list)) = self.small_list_of(true) else {
                keep_listed(listed, 0);
                return false;
            };
            // SAFETY: an open compute list; live buffers, the heap's a UAV
            // buffer, both `limit` bytes or more (`plan` checked the ends);
            // the pieces buffer is kept with the list.
            let recorded = unsafe {
                gpu.pipeline.record(
                    &list,
                    from.GetGPUVirtualAddress(),
                    listed.buffer.GetGPUVirtualAddress(),
                    to.GetGPUVirtualAddress(),
                    pieces.len() as u32,
                );
                list.Close()
            };
            if let Err(e) = recorded {
                tracing::warn!(error = %e, "the fed graphics heap's scatter: its list did not close; copies instead");
                keep_small(number, (lease, list), Vec::new());
                keep_listed(listed, number);
                return false;
            }
            let splice = crate::submitzones::mark();
            self.scatter_splice(gpu, &list);
            crate::submitzones::add(crate::submitzones::Place::ScatterSplice, splice);
            keep_small(number, (lease, list), Vec::new());
            keep_listed(listed, number);
            let moved: u64 = ranges.iter().map(|r| r.1).sum();
            for (count, n) in COUNTS.iter().zip([1, ranges.len() as u64, pieces.len() as u64, moved]) {
                count.fetch_add(n, Ordering::Relaxed);
            }
            crate::linkbytes::add(crate::linkbytes::Kind::CopyHeap, moved);
            true
        })
    }

    /// `list` (closed) on the scatter's queue, in the copy queue's order:
    /// behind everything the copy queue was given so far, ahead of
    /// everything it is given after, and so ahead of the host queues'
    /// next wait for the copy queue ([`Host::behind_copies`]).
    fn scatter_splice(&self, gpu: &Gpu, list: &ID3D12GraphicsCommandList) {
        let put = PUT.load(Ordering::Relaxed);
        if put != gpu.put_seen.load(Ordering::Relaxed) {
            // A fresh signal behind all of it (waits included), unless the
            // copy queue has nothing outstanding.
            COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
            self.signal_copies();
            let value = self.copy_sent.load(Ordering::Acquire);
            // SAFETY: a plain query.
            if unsafe { self.copy_fence.GetCompletedValue() } < value {
                // SAFETY: our queue and the copy fence, at a value whose
                // signal is on the copy queue.
                if let Err(e) = unsafe { gpu.queue.Wait(&self.copy_fence, value) } {
                    fail(format_args!("the fed heap's scatter queue could not be told to wait for the copy queue ({e})"));
                }
            }
        }
        let value = gpu.sent.load(Ordering::Relaxed) + 1;
        // SAFETY: a closed compute list for a compute queue; what it reads and
        // writes the caller keeps until the submission has finished.
        let cast = list.cast::<ID3D12CommandList>();
        match cast {
            Ok(list) => unsafe { crate::asyncres::execute(&gpu.queue, &[Some(list)]) },
            Err(e) => fail(format_args!("the fed heap's scatter list could not be sent ({e})")),
        }
        // SAFETY: our queue and fence.
        if let Err(e) = unsafe { gpu.queue.Signal(&gpu.fence, value) } {
            fail(format_args!("the fed heap's scatter fence could not be signalled ({e})"));
        }
        gpu.sent.store(value, Ordering::Relaxed);
        // SAFETY: the copy queue and the scatter's fence, at a value whose
        // signal is on the scatter queue.
        if let Err(e) = unsafe { self.copy_queue.Wait(&gpu.fence, value) } {
            fail(format_args!("the copy queue could not be told to wait for the fed heap's scatter ({e})"));
        }
        // The next host queue's wait for the copy queue is behind a signal
        // after this wait.
        COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
        gpu.put_seen.store(PUT.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::{PIECE, Pipeline, plan};

    /// The test's xorshift.
    fn rng(seed: u64) -> impl FnMut() -> u64 {
        let mut s = seed | 1;
        move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        }
    }

    /// Pieces cover exactly the ranges' bytes, each at most `PIECE` and
    /// inside one `PIECE` block, in order; a cut inside a range is on a
    /// word (and block) boundary.
    #[test]
    fn pieces_cover_exactly_the_ranges() {
        let mut next = rng(0x5EED_1218);
        for _ in 0..2000 {
            let mut ranges = Vec::new();
            let mut at = next() % 64;
            for _ in 0..(next() % 30) {
                let len = 1 + next() % if next().is_multiple_of(4) { 9000 } else { 300 };
                ranges.push((at, len));
                at += len + 1 + next() % 20;
            }
            let limit = at + 64;
            let mut pieces = Vec::new();
            assert!(plan(&ranges, limit, &mut pieces));
            let mut want = vec![false; limit as usize];
            for &(a, l) in &ranges {
                want[a as usize..(a + l) as usize].fill(true);
            }
            let mut got = vec![false; limit as usize];
            for w in pieces.windows(2) {
                assert!(w[0][0] + w[0][1] <= w[1][0], "in order and apart");
            }
            for &[a, l] in &pieces {
                let (a, l) = (u64::from(a), u64::from(l));
                assert!((1..=PIECE).contains(&l));
                assert_eq!(a / PIECE, (a + l - 1) / PIECE, "inside one block");
                assert!(!got[a as usize..(a + l) as usize].iter().any(|&b| b), "no byte twice");
                got[a as usize..(a + l) as usize].fill(true);
                // A piece's ends are its range's or block boundaries.
                let range = ranges.iter().find(|r| r.0 <= a && a < r.0 + r.1).expect("in a range");
                assert!(a == range.0 || a % PIECE == 0);
                assert!(a + l == range.0 + range.1 || (a + l) % PIECE == 0);
            }
            assert_eq!(got, want);
        }
    }

    #[test]
    fn ranges_past_the_limit_are_refused() {
        let mut pieces = Vec::new();
        assert!(!plan(&[(10, 5), (100, 29)], 128, &mut pieces));
        assert!(pieces.is_empty());
        assert!(plan(&[(10, 5), (100, 28)], 128, &mut pieces));
        assert!(!plan(&[(0, 1)], u64::from(u32::MAX) + 1, &mut Vec::new()));
        assert!(!plan(&[(u64::MAX, 2)], 128, &mut Vec::new()));
    }

    /// The scatter on the card, byte for byte against the CPU: a buffer in
    /// the card's memory filled with a pattern, a mirror in upload memory
    /// filled anew each round, and each round a random set of ranges (1 to
    /// 4,096 bytes, odd offsets, touching and nearly touching, a byte or a
    /// few apart so that two ranges share a word, runs of single bytes, the
    /// buffer's first and last bytes, long ranges cut into many pieces)
    /// joined as the feed joins them and scattered. Every byte of the buffer
    /// is compared after each round: the ranges' bytes are the mirror's,
    /// every other byte what it was.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn scatter_is_exact_on_the_card() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;

        let rounds: u64 = std::env::var("SCATTER_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(400);

        let adapter = crate::host::fastest_adapter();
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation.
        unsafe {
            match &adapter {
                Some(a) => D3D12CreateDevice(a, D3D_FEATURE_LEVEL_12_0, &mut device),
                None => D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device),
            }
        }
        .expect("D3D12CreateDevice");
        let device = device.expect("device");
        if let Some(a) = &adapter {
            // SAFETY: a plain query.
            let desc = unsafe { a.GetDesc1() }.expect("adapter desc");
            println!("scatter test on {}", String::from_utf16_lossy(&desc.Description).trim_end_matches('\0'));
        }
        let pipeline = Pipeline::make(&device).expect("the scatter's pipeline");
        match exact_rounds(&device, &pipeline, rounds, 0x0DD5_CA77) {
            Ok(said) => println!("{said}"),
            Err(said) => panic!("{said}"),
        }
        // The test tells a wrong scatter: one that writes a range's first and
        // last words whole, and one that leaves its first word's bytes out.
        for (what, from, to) in [
            (
                "edge words written whole",
                "InterlockedCompareExchange(heap[w], old, (old & ~mask) | bytes, seen);",
                "heap[w] = mirror[w]; seen = old;",
            ),
            ("first words left out", "if (lane == 0u && (a & 3u) != 0u) {", "if (lane == 99u) {"),
        ] {
            assert_eq!(super::SOURCE.matches(from).count(), 1, "{what}");
            let broken = Pipeline::make_from(&device, &super::SOURCE.replace(from, to)).expect("a broken scatter's pipeline");
            match exact_rounds(&device, &broken, 40, 0xBAD5_CA77) {
                Ok(said) => panic!("a broken scatter ({what}) passed: {said}"),
                Err(said) => println!("broken scatter ({what}) caught: {said}"),
            }
        }
    }

    /// `rounds` random rounds of the scatter with `pipeline` (seed `seed`)
    /// on a fresh heap, each compared byte for byte: what was done, or the
    /// first round that differs.
    fn exact_rounds(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, pipeline: &Pipeline, rounds: u64, seed: u64) -> Result<String, String> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        // An odd size: the last word of the heap has 1 byte.
        const BYTES: u64 = (1 << 20) + 4093;

        let buffer = |kind: D3D12_HEAP_TYPE, bytes: u64, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES| {
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
                .expect("CreateCommittedResource");
            made.expect("buffer")
        };
        let map = |b: &ID3D12Resource| -> *mut u8 {
            let mut p = std::ptr::null_mut();
            // SAFETY: a mappable buffer, mapped whole.
            unsafe { b.Map(0, None, Some(&mut p)) }.expect("Map");
            p.cast()
        };
        // The heap in the card's memory, as the fed heap's buffer is.
        let heap = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            BYTES,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        );
        let mirror = buffer(D3D12_HEAP_TYPE_UPLOAD, BYTES, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        let fill = buffer(D3D12_HEAP_TYPE_UPLOAD, BYTES, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        let back = buffer(D3D12_HEAP_TYPE_READBACK, BYTES, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let listed = buffer(D3D12_HEAP_TYPE_UPLOAD, 1 << 20, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        let (mirror_p, fill_p, back_p, listed_p) = (map(&mirror), map(&fill), map(&back), map(&listed));

        // SAFETY: plain creation.
        let (queue, allocator, list, fence, event) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() })
                .expect("queue");
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).expect("list");
            list.Close().expect("close");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            (queue, allocator, list, fence, event)
        };
        let mut value = 0u64;
        // Records with `body` on the list and runs it to the end.
        let mut run = |body: &dyn Fn(&ID3D12GraphicsCommandList)| {
            // SAFETY: the list's last run finished (waited below).
            unsafe {
                allocator.Reset().expect("allocator reset");
                list.Reset(&allocator, None).expect("list reset");
                body(&list);
                list.Close().expect("close");
                queue.ExecuteCommandLists(&[Some(list.cast().expect("list"))]);
                value += 1;
                queue.Signal(&fence, value).expect("signal");
                fence.SetEventOnCompletion(value, event).expect("event");
                WaitForSingleObject(event, INFINITE);
                device.GetDeviceRemovedReason().expect("the device is still there");
            }
        };

        let mut next = rng(seed);
        // The pattern, and what the heap should hold.
        let mut want: Vec<u8> = (0..BYTES).map(|i| (i.wrapping_mul(0x9E37_79B1) >> 7) as u8 ^ 0xA5).collect();
        // SAFETY: `fill` maps BYTES bytes.
        unsafe { std::ptr::copy_nonoverlapping(want.as_ptr(), fill_p, BYTES as usize) };
        run(&|l| unsafe { l.CopyBufferRegion(&heap, 0, &fill, 0, BYTES) });

        let mut mirror_bytes = vec![0u8; BYTES as usize];
        let (mut total_ranges, mut total_pieces, mut total_bytes, mut shared_words) = (0u64, 0u64, 0u64, 0u64);
        for round in 0..rounds {
            // The mirror anew: a byte never equal to the heap's at the same
            // place where the round writes nothing, so that a stray write
            // shows.
            for (i, b) in mirror_bytes.iter_mut().enumerate() {
                *b = want[i] ^ (1 + (next() % 255) as u8);
            }
            // SAFETY: `mirror` maps BYTES bytes; no run reads it now.
            unsafe { std::ptr::copy_nonoverlapping(mirror_bytes.as_ptr(), mirror_p, BYTES as usize) };

            let mut ranges: Vec<(u64, u64)> = Vec::new();
            let kind = round % 6;
            let count = 1 + next() % 400;
            let mut at = next() % 8192;
            for _ in 0..count {
                let len = match kind {
                    // Single bytes and a few bytes, a byte or a few apart.
                    0 => 1 + next() % 3,
                    // Up to a page, anywhere (overlaps joined).
                    1 => 1 + next() % 4096,
                    // Mostly small, some long (many pieces).
                    2 => 1 + if next().is_multiple_of(8) { next() % 20_000 } else { next() % 64 },
                    // Words and odd neighbours.
                    3 => [1, 2, 3, 4, 5, 7, 8, 9, 12, 15, 16, 17][(next() % 12) as usize],
                    _ => 1 + next() % 4096,
                };
                if kind == 1 {
                    at = next() % BYTES;
                }
                let len = len.min(BYTES - at);
                if len > 0 {
                    ranges.push((at, len));
                }
                // Touching (0), a byte to three apart (a shared word), or
                // further.
                let gap = match next() % 6 {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 => 3,
                    4 => 4 + next() % 8,
                    _ => next() % 300,
                };
                at = at + len + gap;
                if at >= BYTES {
                    at = next() % 64;
                }
            }
            // The heap's first and last bytes now and then.
            if round % 7 == 0 {
                ranges.push((0, 1 + next() % 6));
                ranges.push((BYTES - 1 - next() % 6, 1));
            }
            if round % 11 == 0 {
                let len = 1 + next() % 4096;
                ranges.push((BYTES - len, len));
            }
            crate::heapfeed::mirror::join(&mut ranges);
            for w in ranges.windows(2) {
                if (w[0].0 + w[0].1 - 1) / 4 == w[1].0 / 4 {
                    shared_words += 1;
                }
            }
            let mut pieces = Vec::new();
            assert!(plan(&ranges, BYTES, &mut pieces));
            assert!(pieces.len() * 8 <= 1 << 20);
            // SAFETY: `listed` maps 1 MiB; no run reads it now.
            unsafe { std::ptr::copy_nonoverlapping(pieces.as_ptr().cast::<u8>(), listed_p, pieces.len() * 8) };
            for &(a, l) in &ranges {
                want[a as usize..(a + l) as usize].copy_from_slice(&mirror_bytes[a as usize..(a + l) as usize]);
                total_bytes += l;
            }
            total_ranges += ranges.len() as u64;
            total_pieces += pieces.len() as u64;
            let n = pieces.len() as u32;
            // SAFETY: live buffers; the heap a UAV buffer of BYTES; ends checked by `plan`.
            run(&|l| unsafe {
                pipeline.record(l, mirror.GetGPUVirtualAddress(), listed.GetGPUVirtualAddress(), heap.GetGPUVirtualAddress(), n)
            });
            run(&|l| unsafe { l.CopyBufferRegion(&back, 0, &heap, 0, BYTES) });
            // SAFETY: `back` maps BYTES bytes, written by the finished run.
            let got = unsafe { std::slice::from_raw_parts(back_p, BYTES as usize) };
            if got != &want[..] {
                let wrong: Vec<usize> = (0..BYTES as usize).filter(|&i| got[i] != want[i]).take(16).collect();
                let inside = |i: usize| ranges.iter().any(|&(a, l)| (a as usize..(a + l) as usize).contains(&i));
                let said: Vec<String> = wrong
                    .iter()
                    .map(|&i| format!("{i}: {:#04x} want {:#04x} ({})", got[i], want[i], if inside(i) { "in a range" } else { "outside" }))
                    .collect();
                // SAFETY: our event.
                unsafe {
                    let _ = CloseHandle(event);
                }
                return Err(format!(
                    "round {round} (kind {kind}, {} ranges, {} pieces): {} bytes differ; first: {}",
                    ranges.len(),
                    pieces.len(),
                    (0..BYTES as usize).filter(|&i| got[i] != want[i]).count(),
                    said.join(", ")
                ));
            }
        }
        // SAFETY: our event.
        unsafe {
            let _ = CloseHandle(event);
        }
        Ok(format!(
            "scatter test: {rounds} rounds exact: {total_ranges} ranges ({shared_words} sharing a word with the next), \
             {total_pieces} pieces, {total_bytes} bytes; every byte of {BYTES} compared each round"
        ))
    }
}
