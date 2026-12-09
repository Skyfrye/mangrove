//! The graphics and mesh pipelines draws asked for, across runs: the next
//! start makes these first at its menu and keeps them (`make`'s keeping),
//! where larp otherwise passes over a listed pipeline whose blob is on disk
//! and makes it on the first draw that asks, on the title's thread. Entering
//! a new area asked for hundreds at once that way, each made from its blob
//! while every draw waited: freezes of 1 to 4 s. The idea is our VIctory
//! engine's `warm --used`, which made at its start the pipelines earlier
//! runs had used rather than every one listed.
//!
//! A pipeline is named by the key a title pipeline has across runs
//! (`make::key_of`), as the list of creations (`super::created`) and the
//! quad mask list name them; the host pipeline is then made from its blob.
//! Each has two counts: the runs it was drawn in, and the frames.
//!
//! One file beside the list of creations, [`FILE`]: [`TAG`], then records
//! of [`RECORD`] bytes: the key (its 32 hex digits as 16 bytes), the runs
//! and the frames added since the key's record before, and a check of
//! those 24 bytes. A save appends the counts the run added ([`save`]); a
//! start reads the file whole and sums them by key ([`rank_of`]). As with
//! the list of creations, the reading ends at the first record that is cut
//! short or fails its check (a kill mid-write), and the next append writes
//! over it. Once the file holds more than [`COMPACT_AT`] records it is
//! written anew with one record per key, the most drawn first and at most
//! [`MOST`] keys, to a temporary name renamed over it when whole.

use std::collections::HashMap;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const FILE: &str = "drawn-pipelines.bin";
const TAG: &[u8; 8] = b"VICDRWN1";
/// Key (16), runs (4), frames (4), check (4).
const RECORD: usize = 28;
/// The most keys a compacted file keeps (the title lists some 100,000
/// pipelines; a session draws with a few thousand).
const MOST: usize = 200_000;
/// The records past which a save compacts the file (11 MB).
const COMPACT_AT: u64 = 400_000;

/// A pipeline's counts: the runs it was drawn in, and the frames.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) runs: u32,
    pub(crate) frames: u64,
}

/// FNV-1a, 32 bits.
fn check(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5_u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// A key's 32 hex digits as 16 bytes.
fn key_bytes(key: &str) -> Option<[u8; 16]> {
    if key.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(key.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

fn key_text(key: &[u8; 16]) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

fn record(key: &[u8; 16], runs: u32, frames: u32) -> [u8; RECORD] {
    let mut r = [0u8; RECORD];
    r[..16].copy_from_slice(key);
    r[16..20].copy_from_slice(&runs.to_le_bytes());
    r[20..24].copy_from_slice(&frames.to_le_bytes());
    let c = check(&r[..24]);
    r[24..].copy_from_slice(&c.to_le_bytes());
    r
}

/// The counts summed by key of a file's bytes, how many whole records it
/// holds, and its length up to the last of them.
fn parse(bytes: &[u8]) -> (HashMap<[u8; 16], Counts>, u64, u64) {
    let mut sums: HashMap<[u8; 16], Counts> = HashMap::new();
    if !bytes.starts_with(TAG) {
        return (sums, 0, 0);
    }
    let mut records = 0u64;
    for r in bytes[TAG.len()..].chunks_exact(RECORD) {
        if u32::from_le_bytes(r[24..].try_into().unwrap_or_default()) != check(&r[..24]) {
            break;
        }
        let key: [u8; 16] = r[..16].try_into().unwrap_or_default();
        let c = sums.entry(key).or_default();
        c.runs = c.runs.saturating_add(u32::from_le_bytes(r[16..20].try_into().unwrap_or_default()));
        c.frames = c.frames.saturating_add(u64::from(u32::from_le_bytes(r[20..24].try_into().unwrap_or_default())));
        records += 1;
    }
    (sums, records, TAG.len() as u64 + records * RECORD as u64)
}

/// The keys by how much they were drawn: most runs first, then most frames.
fn ranked(sums: HashMap<[u8; 16], Counts>) -> Vec<([u8; 16], Counts)> {
    let mut ranked: Vec<_> = sums.into_iter().collect();
    ranked.sort_unstable_by(|a, b| (b.1.runs, b.1.frames, a.0).cmp(&(a.1.runs, a.1.frames, b.0)));
    ranked
}

/// The set as the start read it: each key's place by how much it was
/// drawn (0 the most), and its counts.
struct Set {
    ranks: HashMap<String, (u32, Counts)>,
}

static SET: OnceLock<Set> = OnceLock::new();

/// Builds the ranked table from local `sums` (most drawn first) followed by any
/// `seed` keys not already present in `sums` (with zero local counts so callers
/// can distinguish local history from built-in seed entries).
fn merge_ranked(sums: HashMap<[u8; 16], Counts>, seed: &[[u8; 16]]) -> HashMap<String, (u32, Counts)> {
    let mut ranks: HashMap<String, (u32, Counts)> = HashMap::with_capacity(sums.len() + seed.len());
    let mut next_rank = 0u32;
    for (key, counts) in ranked(sums) {
        ranks.insert(key_text(&key), (next_rank, counts));
        next_rank += 1;
    }
    for key in seed {
        let text = key_text(key);
        ranks.entry(text).or_insert_with(|| {
            let r = next_rank;
            next_rank += 1;
            (r, Counts::default())
        });
    }
    ranks
}

/// The set from the file (merged with any built-in seed keys); empty with no
/// cache folder (then not kept, so a later call with one reads it).
fn set() -> Option<&'static Set> {
    let dir = super::blobs::dir()?;
    Some(SET.get_or_init(|| {
        let (sums, _, _) = parse(&std::fs::read(dir.join(FILE)).unwrap_or_default());
        let ranks = merge_ranked(sums, super::seed::drawn_keys());
        Set { ranks }
    }))
}

/// The place of the pipeline with `key` among those earlier runs drew
/// with (0: the most drawn), if it is one of them (local file or built-in seed).
pub(crate) fn rank_of(key: &str) -> Option<u32> {
    set()?.ranks.get(key).map(|&(rank, _)| rank)
}

/// Whether `key` was recorded in this PC's local `drawn-pipelines.bin` (with
/// `runs > 0`, as opposed to seed-only entries): used to recognise compute
/// pipelines dispatched in earlier local runs (`LARP_PIPELINE_RECORD_COMPUTE`).
pub(crate) fn has_local_key(key: &str) -> bool {
    set().is_some_and(|s| s.ranks.get(key).is_some_and(|&(_, c)| c.runs > 0))
}

/// The place of the pipeline with `key` in the list as the start read it,
/// the runs it was drawn in and the frames (for the slow pipelines' lines).
pub(crate) fn entry_of(key: &str) -> Option<(u32, u32, u64)> {
    set()?.ranks.get(key).map(|&(rank, c)| (rank, c.runs, c.frames))
}

/// How many pipelines earlier runs drew with, and the runs the most drawn
/// one was drawn in.
pub(crate) fn size() -> (usize, u32) {
    set().map_or((0, 0), |s| (s.ranks.len(), s.ranks.values().map(|(_, c)| c.runs).max().unwrap_or(0)))
}

/// The file as this run's saves know it: whole records, and its length up
/// to the last of them.
struct Disk {
    records: u64,
    whole: u64,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);

/// Counts a failed write left unwritten, for the next save.
static UNSAVED: Mutex<Vec<(String, u32, u32)>> = Mutex::new(Vec::new());

/// Appends `records` at `whole` of the file at `path` (behind the tag in a
/// new file); the file's length then.
fn append(path: &Path, whole: u64, records: &[[u8; RECORD]]) -> std::io::Result<u64> {
    let mut out = Vec::with_capacity(TAG.len() + records.len() * RECORD);
    if whole == 0 {
        out.extend_from_slice(TAG);
    }
    for r in records {
        out.extend_from_slice(r);
    }
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.set_len(whole)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(&out)?;
    file.sync_data()?;
    Ok(whole + out.len() as u64)
}

/// Writes the file anew from `sums`: one record per key, the most drawn
/// first, at most [`MOST`]; to a temporary name, renamed over it when
/// whole. Its records and length then.
fn compact(path: &Path, sums: HashMap<[u8; 16], Counts>) -> std::io::Result<(u64, u64)> {
    let mut ranked = ranked(sums);
    ranked.truncate(MOST);
    let mut out = Vec::with_capacity(TAG.len() + ranked.len() * RECORD);
    out.extend_from_slice(TAG);
    for (key, c) in &ranked {
        out.extend_from_slice(&record(key, c.runs, u32::try_from(c.frames).unwrap_or(u32::MAX)));
    }
    let tmp = path.with_extension("tmp");
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&out)?;
        file.sync_data()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| (ranked.len() as u64, out.len() as u64))
}

/// Writes what `deltas` add to the file in `dir`, given the file as known
/// (`disk`, read now if `None`): appended, or the file compacted if it
/// would hold more than [`COMPACT_AT`] records. Whether it compacted.
fn write(dir: &Path, disk: &mut Option<Disk>, deltas: &[(String, u32, u32)]) -> std::io::Result<bool> {
    let path = dir.join(FILE);
    let known = disk.get_or_insert_with(|| {
        let (_, records, whole) = parse(&std::fs::read(&path).unwrap_or_default());
        Disk { records, whole }
    });
    let records: Vec<[u8; RECORD]> =
        deltas.iter().filter_map(|(key, runs, frames)| Some(record(&key_bytes(key)?, *runs, *frames))).collect();
    if known.records + records.len() as u64 > COMPACT_AT {
        let (mut sums, _, _) = parse(&std::fs::read(&path).unwrap_or_default());
        for (key, runs, frames) in deltas {
            let Some(key) = key_bytes(key) else { continue };
            let c = sums.entry(key).or_default();
            c.runs = c.runs.saturating_add(*runs);
            c.frames = c.frames.saturating_add(u64::from(*frames));
        }
        let (records, whole) = compact(&path, sums)?;
        *known = Disk { records, whole };
        return Ok(true);
    }
    known.whole = append(&path, known.whole, &records)?;
    known.records += records.len() as u64;
    Ok(false)
}

/// Appends the counts this run added since the last save
/// (`super::make::drawn_deltas`): the blobs' writer calls it beside the
/// list of creations' save, and the end. How many keys it wrote, and
/// whether it compacted the file; `None` with no cache folder, nothing
/// recorded, or nothing new. What a failed write leaves unwritten is put
/// aside for the next save.
pub(crate) fn save() -> Option<std::io::Result<(usize, bool)>> {
    let dir = super::blobs::dir()?;
    // Held over the writes: one save at a time.
    let mut disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    let mut deltas = std::mem::take(&mut *UNSAVED.lock().unwrap_or_else(|e| e.into_inner()));
    deltas.extend(super::make::drawn_deltas());
    if deltas.is_empty() {
        return None;
    }
    match write(dir, &mut disk, &deltas) {
        Ok(compacted) => Some(Ok((deltas.len(), compacted))),
        Err(e) => {
            // The file is read again by the next save.
            *disk = None;
            UNSAVED.lock().unwrap_or_else(|e| e.into_inner()).extend(deltas);
            Some(Err(e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: u8) -> String {
        format!("{:032x}", u128::from(i) * 0x0101_0101_0101_0101_0101_0101_0101_0101)
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-drawn-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn keys_round_trip() {
        let k = key(7);
        assert_eq!(key_text(&key_bytes(&k).unwrap()), k);
        assert!(key_bytes("xyz").is_none());
        assert!(key_bytes(&"g".repeat(32)).is_none());
    }

    #[test]
    fn appends_sum_by_key_and_rank_most_drawn_first() {
        let d = dir("sum");
        let mut disk = None;
        write(&d, &mut disk, &[(key(1), 1, 10), (key(2), 1, 500)]).unwrap();
        write(&d, &mut disk, &[(key(1), 0, 5)]).unwrap();
        // A later run: its own reading of the file.
        let mut disk = None;
        write(&d, &mut disk, &[(key(1), 1, 3), (key(3), 1, 1)]).unwrap();
        let (sums, records, whole) = parse(&std::fs::read(d.join(FILE)).unwrap());
        assert_eq!(records, 5);
        assert_eq!(whole, (TAG.len() + 5 * RECORD) as u64);
        assert_eq!(sums[&key_bytes(&key(1)).unwrap()], Counts { runs: 2, frames: 18 });
        let order: Vec<String> = ranked(sums).iter().map(|(k, _)| key_text(k)).collect();
        // Two runs before one; then the most frames.
        assert_eq!(order, [key(1), key(2), key(3)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_record_cut_short_ends_the_reading_and_is_written_over() {
        let d = dir("cut");
        let mut disk = None;
        write(&d, &mut disk, &[(key(1), 1, 1), (key(2), 1, 1)]).unwrap();
        let path = d.join(FILE);
        let mut bytes = std::fs::read(&path).unwrap();
        // A kill mid-write: half a record, then a record whose check fails.
        bytes.truncate(TAG.len() + RECORD + RECORD / 2);
        std::fs::write(&path, &bytes).unwrap();
        let (sums, records, whole) = parse(&bytes);
        assert_eq!((sums.len(), records, whole), (1, 1, (TAG.len() + RECORD) as u64));
        let mut damaged = record(&key_bytes(&key(9)).unwrap(), 1, 1);
        damaged[3] ^= 1;
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(TAG.len() + RECORD);
        bytes.extend_from_slice(&damaged);
        bytes.extend_from_slice(&record(&key_bytes(&key(4)).unwrap(), 1, 1));
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(parse(&bytes).1, 1);
        let mut disk = None;
        write(&d, &mut disk, &[(key(3), 1, 1)]).unwrap();
        let (sums, records, _) = parse(&std::fs::read(&path).unwrap());
        assert_eq!(records, 2);
        assert!(sums.contains_key(&key_bytes(&key(3)).unwrap()));
        assert!(!sums.contains_key(&key_bytes(&key(4)).unwrap()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn compaction_keeps_one_record_per_key_and_the_sums() {
        let d = dir("compact");
        let path = d.join(FILE);
        let mut disk = Some(Disk { records: 0, whole: 0 });
        write(&d, &mut disk, &[(key(1), 1, 7), (key(2), 1, 1)]).unwrap();
        write(&d, &mut disk, &[(key(1), 1, 3)]).unwrap();
        // As if the file were near its limit.
        disk.as_mut().unwrap().records = COMPACT_AT;
        assert!(write(&d, &mut disk, &[(key(2), 0, 4)]).unwrap());
        let (sums, records, whole) = parse(&std::fs::read(&path).unwrap());
        assert_eq!(records, 2);
        assert_eq!(whole, std::fs::metadata(&path).unwrap().len());
        assert_eq!(sums[&key_bytes(&key(1)).unwrap()], Counts { runs: 2, frames: 10 });
        assert_eq!(sums[&key_bytes(&key(2)).unwrap()], Counts { runs: 1, frames: 5 });
        assert_eq!(disk.as_ref().unwrap().records, 2);
        assert!(!path.with_extension("tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn merge_ranked_places_local_entries_before_seed_and_deduplicates() {
        let mut sums = HashMap::new();
        let k1 = key_bytes(&key(1)).unwrap();
        let k2 = key_bytes(&key(2)).unwrap();
        let k3 = key_bytes(&key(3)).unwrap();
        sums.insert(k1, Counts { runs: 2, frames: 10 });
        let merged = merge_ranked(sums, &[k2, k1, k3]);
        // Local k1 ranks 0 with its local counts; seed k2 and k3 follow with runs=0.
        assert_eq!(merged.get(&key(1)), Some(&(0, Counts { runs: 2, frames: 10 })));
        assert_eq!(merged.get(&key(2)), Some(&(1, Counts { runs: 0, frames: 0 })));
        assert_eq!(merged.get(&key(3)), Some(&(2, Counts { runs: 0, frames: 0 })));
    }
}
