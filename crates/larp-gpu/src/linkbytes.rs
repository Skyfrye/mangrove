//! `LARP_LINK_BYTES=1` (off by default): the bytes the layer sends across
//! the PCIe link to the card, and back, counted by kind, said once every
//! [`EVERY`] as megabytes a frame.
//!
//! On the console the CPU and the GPU share one memory; on a PC whatever
//! the title's CPU-side code writes for the card has to cross the link.
//! The kinds, by how they cross:
//!
//! - (a) the CPU writes into card memory it maps (GPU upload heaps, a large
//!   BAR): the fed graphics heap written straight ([`Kind::FedDirect`]),
//!   title memory windows mapped on the card ([`Kind::WindowsMapped`]), the
//!   lists' scratch ([`Kind::ScratchMapped`]) and the address directory
//!   ([`Kind::DirectoryMapped`]);
//! - (b) copies from upload memory (in the PC's memory) to the card, on the
//!   copy queue or a graphics list ([`Kind::CopyHeap`] to
//!   [`Kind::ListUploads`]);
//! - (c) the card reading the PC's memory: copies of title memory left in
//!   the PC's memory, by the ranges submissions are said to read
//!   ([`Kind::PcCopiesAsked`]: an estimate, each range read once), and the
//!   lists' scratch in upload memory ([`Kind::ScratchPc`]). What the CPU
//!   wrote into those copies ([`Kind::PcCopiesWritten`]) stays in the PC's
//!   memory and is said apart, not in the total;
//! - (d) back to the CPU: what shaders wrote fetched from copies on the
//!   card, readback objects, texture levels read back, and the CPU's reads
//!   of card memory it maps.
//!
//! What no kind counts (the driver's own traffic, DLSS and Streamline, the
//! swap chain, page faults of the card's memory) is the difference from
//! the driver's figure (`nvidia-smi dmon -s t`).
//!
//! When off, a count is one load of a flag read once.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const NAME: &str = "LARP_LINK_BYTES";

/// How often the line is said.
const EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// What crossed the link: see the module's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    FedDirect = 0,
    WindowsMapped,
    ScratchMapped,
    DirectoryMapped,
    CopyHeap,
    CopyObject,
    CopyTaken,
    CopyPieces,
    CopyDirectory,
    CardSides,
    ReadbackObjectsUp,
    StreamedTextures,
    TextureObjects,
    ListUploads,
    PcCopiesAsked,
    ScratchPc,
    PcCopiesWritten,
    Fetched,
    ReadbackObjects,
    TextureReadback,
    MappedRead,
}

/// How many [`Kind`]s there are.
const KINDS: usize = Kind::MappedRead as usize + 1;

/// Which of (a) to (d) a kind is, and whether it counts in the totals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Mapped,
    Copied,
    CardReads,
    /// In the PC's memory only: said, not in a total.
    PcOnly,
    Back,
}

/// Each kind's group and its words in the line.
const KIND_INFO: [(Group, &str); KINDS] = [
    (Group::Mapped, "fed graphics heap written straight"),
    (Group::Mapped, "title memory windows mapped on the card"),
    (Group::Mapped, "list scratch"),
    (Group::Mapped, "address directory"),
    (Group::Copied, "fed graphics heap"),
    (Group::Copied, "buffer objects"),
    (Group::Copied, "taken buffers"),
    (Group::Copied, "geometry pieces"),
    (Group::Copied, "address directory"),
    (Group::Copied, "big title buffers' card sides"),
    (Group::Copied, "readback objects up"),
    (Group::Copied, "streamed textures"),
    (Group::Copied, "texture objects"),
    (Group::Copied, "list uploads"),
    (Group::CardReads, "copies of title memory in the PC's memory, ranges read"),
    (Group::CardReads, "list scratch in upload memory"),
    (Group::PcOnly, "written into copies in the PC's memory"),
    (Group::Back, "shader writes fetched"),
    (Group::Back, "readback objects"),
    (Group::Back, "texture levels read back"),
    (Group::Back, "CPU reads of mapped card memory"),
];

static BYTES: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// Whether the counts are on (read once, said once when on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    static FAST: AtomicBool = AtomicBool::new(false);
    if FAST.load(Ordering::Relaxed) {
        return true;
    }
    let on = *ON.get_or_init(|| {
        let on = std::env::var(NAME).is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "{NAME}=1: the bytes the layer sends across the PCIe link to the card and back are counted by kind, \
                 said every {} s as MB a frame",
                EVERY.as_secs()
            );
        }
        on
    });
    if on {
        FAST.store(true, Ordering::Relaxed);
    }
    on
}

/// Counts `bytes` of `kind`.
#[inline]
pub(crate) fn add(kind: Kind, bytes: u64) {
    if bytes != 0 && on() {
        BYTES[kind as usize].fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Whether DXGI format `format` (its number) is block-compressed (BC1 to
/// BC7): its footprint's rows are of 4x4 blocks.
fn block_compressed(format: i32) -> bool {
    // DXGI_FORMAT_BC1_TYPELESS (70) to DXGI_FORMAT_BC5_SNORM (84),
    // DXGI_FORMAT_BC6H_TYPELESS (94) to DXGI_FORMAT_BC7_UNORM_SRGB (99).
    (70..=84).contains(&format) || (94..=99).contains(&format)
}

/// The bytes a copy of placed footprint `(format, row_pitch, height,
/// depth)` moves: its rows (of blocks, for a block-compressed format) at
/// its row pitch, for each slice.
pub(crate) fn footprint_bytes(format: i32, row_pitch: u32, height: u32, depth: u32) -> u64 {
    let rows = if block_compressed(format) { height.div_ceil(4) } else { height };
    u64::from(row_pitch) * u64::from(rows) * u64::from(depth.max(1))
}

/// [`footprint_bytes`] of a D3D12 placed footprint, counted as `kind`.
pub(crate) fn add_footprint(kind: Kind, footprint: &windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT) {
    if on() {
        let f = &footprint.Footprint;
        add(kind, footprint_bytes(f.Format.0, f.RowPitch, f.Height, f.Depth));
    }
}

/// The window's frames and its start.
struct Window {
    frames: u64,
    since: std::time::Instant,
}

static WINDOW: std::sync::Mutex<Option<Window>> = std::sync::Mutex::new(None);

/// A presented frame: once every [`EVERY`], the line.
pub(crate) fn frame() {
    if !on() {
        return;
    }
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let w = window.get_or_insert_with(|| Window { frames: 0, since: std::time::Instant::now() });
    w.frames += 1;
    let elapsed = w.since.elapsed();
    if elapsed < EVERY {
        return;
    }
    let frames = w.frames;
    *w = Window { frames: 0, since: std::time::Instant::now() };
    drop(window);
    let bytes: [u64; KINDS] = std::array::from_fn(|i| BYTES[i].swap(0, Ordering::Relaxed));
    tracing::info!("{}", line(&bytes, frames, elapsed.as_secs_f64()));
}

/// Megabytes (10^6 bytes) a frame of `bytes` over `frames`.
fn mb_per_frame(bytes: u64, frames: u64) -> f64 {
    if frames == 0 { 0.0 } else { bytes as f64 / 1e6 / frames as f64 }
}

/// The sums of `bytes` by group: (a) mapped, (b) copied, (c) card reads,
/// PC-only, (d) back; then the total to the card (a + b + c) and back.
fn sums(bytes: &[u64; KINDS]) -> ([u64; 5], u64, u64) {
    let mut groups = [0u64; 5];
    for (i, &(group, _)) in KIND_INFO.iter().enumerate() {
        let g = match group {
            Group::Mapped => 0,
            Group::Copied => 1,
            Group::CardReads => 2,
            Group::PcOnly => 3,
            Group::Back => 4,
        };
        groups[g] += bytes[i];
    }
    let up = groups[0] + groups[1] + groups[2];
    (groups, up, groups[4])
}

/// The line for `bytes` over `frames` frames in `seconds`.
fn line(bytes: &[u64; KINDS], frames: u64, seconds: f64) -> String {
    let (groups, up, back) = sums(bytes);
    let fps = if seconds > 0.0 { frames as f64 / seconds } else { 0.0 };
    let mb = |v: u64| mb_per_frame(v, frames);
    let of = |group: Group| -> String {
        KIND_INFO
            .iter()
            .enumerate()
            .filter(|(_, (g, _))| *g == group)
            .map(|(i, (_, words))| format!("{words} {:.2}", mb(bytes[i])))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "link bytes ({NAME}), MB a frame over {frames} frames ({fps:.1} fps): to the card {:.2} ({:.0} MB/s), back {:.2} \
         ({:.0} MB/s); (a) the CPU's writes into card memory it maps {:.2}: {}; (b) copies from upload memory {:.2}: {}; \
         (c) the card's reads of the PC's memory {:.2}: {}; (d) back to the CPU {:.2}: {}; in the PC's memory only, not \
         counted above: {}",
        mb(up),
        up as f64 / 1e6 * fps / frames.max(1) as f64,
        mb(back),
        back as f64 / 1e6 * fps / frames.max(1) as f64,
        mb(groups[0]),
        of(Group::Mapped),
        mb(groups[1]),
        of(Group::Copied),
        mb(groups[2]),
        of(Group::CardReads),
        mb(groups[4]),
        of(Group::Back),
        of(Group::PcOnly),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_its_words() {
        assert_eq!(KIND_INFO.len(), KINDS);
        assert_eq!(Kind::MappedRead as usize, KINDS - 1);
        assert_eq!(KIND_INFO[Kind::FedDirect as usize].0, Group::Mapped);
        assert_eq!(KIND_INFO[Kind::DirectoryMapped as usize].0, Group::Mapped);
        assert_eq!(KIND_INFO[Kind::CopyHeap as usize].0, Group::Copied);
        assert_eq!(KIND_INFO[Kind::ListUploads as usize].0, Group::Copied);
        assert_eq!(KIND_INFO[Kind::PcCopiesAsked as usize].0, Group::CardReads);
        assert_eq!(KIND_INFO[Kind::ScratchPc as usize].0, Group::CardReads);
        assert_eq!(KIND_INFO[Kind::PcCopiesWritten as usize].0, Group::PcOnly);
        assert_eq!(KIND_INFO[Kind::Fetched as usize].0, Group::Back);
        assert_eq!(KIND_INFO[Kind::MappedRead as usize].0, Group::Back);
    }

    #[test]
    fn megabytes_a_frame() {
        assert_eq!(mb_per_frame(0, 0), 0.0);
        assert_eq!(mb_per_frame(5_000_000, 0), 0.0);
        assert!((mb_per_frame(120_000_000, 2) - 60.0).abs() < 1e-9);
        assert!((mb_per_frame(1_500_000, 3) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn sums_leave_out_the_pc_only_kind() {
        let mut bytes = [0u64; KINDS];
        bytes[Kind::FedDirect as usize] = 10;
        bytes[Kind::ScratchMapped as usize] = 5;
        bytes[Kind::CopyObject as usize] = 20;
        bytes[Kind::StreamedTextures as usize] = 7;
        bytes[Kind::PcCopiesAsked as usize] = 3;
        bytes[Kind::PcCopiesWritten as usize] = 1000;
        bytes[Kind::Fetched as usize] = 4;
        bytes[Kind::MappedRead as usize] = 2;
        let (groups, up, back) = sums(&bytes);
        assert_eq!(groups, [15, 27, 3, 1000, 6]);
        assert_eq!(up, 45);
        assert_eq!(back, 6);
    }

    #[test]
    fn footprints_count_rows_of_blocks() {
        // R8G8B8A8_UNORM (28): 256 texels a row at 1024 bytes, 64 rows.
        assert_eq!(footprint_bytes(28, 1024, 64, 1), 65_536);
        // BC1_UNORM (71): 64 rows of texels are 16 rows of blocks.
        assert_eq!(footprint_bytes(71, 256, 64, 1), 4_096);
        // BC7_UNORM (98), a height not a multiple of 4: rounded up.
        assert_eq!(footprint_bytes(98, 256, 6, 1), 512);
        // BC6H (95), a volume of 4 slices.
        assert_eq!(footprint_bytes(95, 512, 8, 4), 4_096);
        // Depth 0 counts as one slice.
        assert_eq!(footprint_bytes(28, 256, 1, 0), 256);
        // Not block-compressed at the range's edges.
        assert!(!block_compressed(69));
        assert!(block_compressed(70));
        assert!(block_compressed(84));
        assert!(!block_compressed(85));
        assert!(!block_compressed(93));
        assert!(block_compressed(94));
        assert!(block_compressed(99));
        assert!(!block_compressed(100));
    }

    #[test]
    fn the_line_says_totals_and_rates() {
        let mut bytes = [0u64; KINDS];
        bytes[Kind::FedDirect as usize] = 270_000_000;
        bytes[Kind::CopyObject as usize] = 220_000_000;
        bytes[Kind::Fetched as usize] = 10_000_000;
        // 10 frames in 0.2 s: 50 fps; 49 MB a frame up is 2450 MB/s.
        let text = line(&bytes, 10, 0.2);
        assert!(text.contains("over 10 frames (50.0 fps)"), "{text}");
        assert!(text.contains("to the card 49.00 (2450 MB/s), back 1.00 (50 MB/s)"), "{text}");
        assert!(text.contains("fed graphics heap written straight 27.00"), "{text}");
        assert!(text.contains("(b) copies from upload memory 22.00: fed graphics heap 0.00, buffer objects 22.00"), "{text}");
    }
}
