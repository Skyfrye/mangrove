//! Which blob each title pipeline has on disk (`super::blobs`), kept from
//! run to run, so a start after the first neither translates nor hashes a
//! pipeline whose blob is there only to find that out.
//!
//! A blob's name is a hash of the host description (`blobs::name`): the
//! translated shaders' code, the root signature made from their bindings,
//! the graphics state. A worker learns it only by translating the shaders
//! (from the cache), making the root signature and hashing the code: about
//! 5 ms of a 9800X3D per pipeline, 38 s for the 96,855 of a warm start that
//! were then only passed over because their blob was there; some 16 ms each
//! on a tester's laptop (35 W, 15 workers), behind the progress ring.
//!
//! So each pipeline's key across runs (`make::key_of`: shaders and graphics
//! state, what the title passed) is written down with its blob's name, in
//! `names-<identity>.bin` beside the blobs: [`TAG`], the identity (32
//! bytes), then records of the key's 16 bytes and the name's 16. The
//! identity ([`identity`]) is everything the name follows from that the key
//! does not hold: this crate's sources (`build.rs`: the code that makes the
//! host description and hashes it), the translator's identity
//! (`shader_cache`: its sources, settings and switches), the replacement
//! shaders and the switches of the translation and of the host's debugging.
//! A build that changed any of them, a changed replacement or a translator
//! switch has a file of its own, and checks every pipeline again the old
//! way; a build that changed only other crates (input, settings, the
//! title's hooks) keeps the file, so a tester's first start of a new build
//! does not check the ~120,000 pipelines again. The newest few files are
//! kept, so switching between two set-ups stays quick. A name the file has
//! wrong is no worse than before: the pipeline's first draw names it anew
//! (`blob_names_changed` counts those) and makes it.
//!
//! At the start ([`load`], on the thread that queues the listed pipelines,
//! and on the workers, which wait for it) the file is read and the blobs'
//! folder listed once: a pipeline whose key is in the file with a name whose
//! entry is there ([`Names::known_on_disk`]) is not queued at all
//! (`make::queue`), and so neither counted in the loading screen's wait nor
//! in its ring. Its first draw makes it from its blob, as for one passed
//! over. A name is recorded when a pipeline is made, created from its blob,
//! or passed over (`make`); it goes into the file at the blob writer's next
//! save of the lists once its entry is written, not while it is queued
//! (a run killed meanwhile loses those blobs).
//!
//! `LARP_PIPELINE_NAMES=0`: the file is read, compared and written, but
//! not used to leave pipelines out (the old check, for measuring it); a
//! name that differs from the file's is counted and said either way.

use std::collections::{HashMap, HashSet};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const TAG: &[u8; 8] = b"LARPNAM1";
/// The header: [`TAG`] and the identity.
const HEAD: usize = 8 + 32;
/// A record: the key's 16 bytes, then the name's.
const RECORD: usize = 32;
/// The files of other identities kept beside this one's.
const KEEP_OTHERS: usize = 3;

/// A key or a name: 32 hex digits as 16 bytes.
type Id = [u8; 16];

pub(crate) struct Names {
    file: PathBuf,
    identity: [u8; 32],
    /// Whether pipelines are left out by it (`LARP_PIPELINE_NAMES`).
    used: bool,
    state: Mutex<State>,
}

struct State {
    /// Each key's name: the file's, and this run's since.
    known: HashMap<Id, Id>,
    /// Names whose entry was on disk at the start, or is written or queued
    /// since.
    present: HashSet<Id>,
    /// Recorded this run and not in the file yet.
    fresh: Vec<(Id, Id)>,
    /// The file's length up to its last whole record (0: no file yet).
    whole: u64,
}

static NAMES: OnceLock<Option<Names>> = OnceLock::new();

/// Names recorded that differ from the file's for the same key (a name
/// that is not the same from one start to the next), and pipelines left
/// out of the queue because their blob is known to be on disk.
pub(crate) static CHANGED: AtomicU64 = AtomicU64::new(0);
pub(crate) static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// The names, read on first use (the folder listed then): on the calling
/// thread, or waiting for another that reads them. Not for a title thread.
pub(crate) fn ready() -> Option<&'static Names> {
    NAMES.get_or_init(load).as_ref()
}

/// The names if they are read already: for a title thread, which never
/// waits for the reading.
pub(crate) fn if_ready() -> Option<&'static Names> {
    NAMES.get().and_then(Option::as_ref)
}

fn id(hex: &str) -> Option<Id> {
    let hex = hex.as_bytes();
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, pair) in hex.chunks_exact(2).enumerate() {
        let digit = |c: u8| (c as char).to_digit(16);
        out[i] = (digit(pair[0])? * 16 + digit(pair[1])?) as u8;
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a pipeline's name follows from besides its key: this crate's
/// sources (`LARP_GPU_SOURCES_DIGEST`, from `build.rs`), the translator's
/// identity (`shader_cache`), the replacement shaders (`shader_replace`, by
/// their contents, not where they are read from),
/// the switches of the translation and of the host's debugging, and the
/// blobs' folder. `LARP_PIPELINE_NAMES_BY_EXE=1` takes our executable's
/// bytes in place of the sources, as before. `None` if that executable
/// cannot be read.
fn identity(entries: &Path) -> Option<[u8; 32]> {
    let exe = if std::env::var("LARP_PIPELINE_NAMES_BY_EXE").is_ok_and(|v| v.trim() == "1") {
        let exe = std::env::current_exe().ok()?;
        blake3::hash(&std::fs::read(&exe).ok()?)
    } else {
        let mut h = blake3::Hasher::new();
        h.update(b"larp-gpu sources ");
        h.update(env!("LARP_GPU_SOURCES_DIGEST").as_bytes());
        h.finalize()
    };
    let translator = crate::shader_cache::identity();
    let replacements = crate::shader_replace::digest();
    let mut switches: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.to_string_lossy().into_owned())))
        .filter(|(k, _)| {
            ["LARP_SHADER_", "LARP_LOOP_", "LARP_MESH_", "LARP_DXIL", "LARP_WARP", "LARP_D3D12_"]
                .iter()
                .any(|p| k.starts_with(p))
        })
        // Where the replacements come from is not what they are: their digest is
        // (`shader_replace::digest`, the same for a folder and the program's own set). Nor
        // is the list of those left out: the digest is of the set without them.
        .filter(|(k, _)| k != "LARP_SHADER_REPLACE" && k != "LARP_SHADER_REPLACE_SKIP")
        .collect();
    switches.sort();
    Some(identity_of(
        exe.as_bytes(),
        &translator,
        &replacements,
        &switches,
        entries.as_os_str().as_encoded_bytes(),
        super::host::dynamic_bias_on(),
    ))
}

/// [`identity`] from its parts: the executable's hash, the translator's
/// identity, the replacement shaders' digest, the switches in order and the
/// blobs' folder; and `dynamic_bias`, whether pipelines are made without
/// their depth bias (`LARP_PIPELINE_DYNAMIC_DEPTH_BIAS` on a host that has
/// it, `super::host::dynamic_bias_on`). Their blobs have other names then,
/// so a start with it has a file of its own: read by a start without it,
/// its names would leave pipelines out of the queue whose blob by their
/// name of that start is not there, and the other way round. Without it
/// nothing is added: the files of before stay those of a start without the
/// switch.
fn identity_of(
    exe: &[u8; 32],
    translator: &[u8; 32],
    replacements: &[u8; 32],
    switches: &[(String, String)],
    entries: &[u8],
    dynamic_bias: bool,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"larp pipeline names 1\0");
    h.update(exe);
    h.update(translator);
    h.update(replacements);
    for (k, v) in switches {
        h.update(k.as_bytes());
        h.update(b"=");
        h.update(v.as_bytes());
        h.update(b"\0");
    }
    h.update(entries);
    if dynamic_bias {
        // (No path holds a zero byte: no folder's bytes end like this.)
        h.update(b"\0dynamic depth bias 1");
    }
    *h.finalize().as_bytes()
}

/// The names of the entries in the blobs' folder at their full header's
/// length (`blobs/<2 hex digits>/<30>`; temporary files left out).
fn listed_entries(entries: &Path) -> HashSet<Id> {
    let mut found = HashSet::new();
    let Ok(dirs) = std::fs::read_dir(entries) else { return found };
    for dir in dirs.flatten() {
        let prefix = dir.file_name();
        let Some(prefix) = prefix.to_str().filter(|p| p.len() == 2) else { continue };
        let Ok(files) = std::fs::read_dir(dir.path()) else { continue };
        for file in files.flatten() {
            let name = file.file_name();
            let Some(rest) = name.to_str().filter(|n| n.len() == 30) else { continue };
            // (on Windows the listing's own data: no call per file)
            if !file.metadata().is_ok_and(|m| m.is_file() && m.len() > super::blobs::HEADER as u64) {
                continue;
            }
            if let Some(name) = id(&format!("{prefix}{rest}")) {
                found.insert(name);
            }
        }
    }
    found
}

/// The records of a file's bytes if it is of `identity`, and its length up
/// to the last whole record (0 for none or another identity's).
fn parse(bytes: &[u8], identity: &[u8; 32]) -> (HashMap<Id, Id>, u64) {
    let mut known = HashMap::new();
    if bytes.len() < HEAD || &bytes[..8] != TAG || bytes[8..HEAD] != identity[..] {
        return (known, 0);
    }
    let records = &bytes[HEAD..];
    let whole = records.len() / RECORD * RECORD;
    for r in records[..whole].chunks_exact(RECORD) {
        let (key, name) = r.split_at(16);
        known.insert(key.try_into().unwrap_or_default(), name.try_into().unwrap_or_default());
    }
    (known, (HEAD + whole) as u64)
}

/// Deletes the files of other identities but the newest [`KEEP_OTHERS`].
fn prune(dir: &Path, ours: &Path) {
    let Ok(files) = std::fs::read_dir(dir) else { return };
    let mut others: Vec<(std::time::SystemTime, PathBuf)> = files
        .flatten()
        .filter(|f| f.file_name().to_str().is_some_and(|n| n.starts_with("names-") && n.ends_with(".bin")))
        .map(|f| f.path())
        .filter(|p| p != ours)
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    others.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in others.into_iter().skip(KEEP_OTHERS) {
        let _ = std::fs::remove_file(path);
    }
}

fn load() -> Option<Names> {
    let dir = super::blobs::dir()?;
    let entries = super::blobs::entries_dir()?;
    let began = Instant::now();
    let Some(identity) = identity(&entries) else {
        tracing::warn!("pipeline names: our executable cannot be read, every pipeline is checked the old way");
        return None;
    };
    let identified_ms = began.elapsed().as_millis() as u64;
    let file = dir.join(format!("names-{}.bin", &hex(&identity)[..16]));
    let (known, whole) = parse(&std::fs::read(&file).unwrap_or_default(), &identity);
    let read_ms = began.elapsed().as_millis() as u64;
    let present = listed_entries(&entries);
    prune(dir, &file);
    let used = !std::env::var("LARP_PIPELINE_NAMES").is_ok_and(|v| matches!(v.trim(), "0" | "off"));
    let known_on_disk = known.values().filter(|n| present.contains(*n)).count();
    tracing::info!(
        file = %file.display(),
        known = known.len(),
        known_on_disk,
        entries_on_disk = present.len(),
        used,
        identity_ms = identified_ms,
        read_ms = read_ms - identified_ms,
        listing_ms = began.elapsed().as_millis() as u64 - read_ms,
        "pipeline names: the blobs' names of earlier runs of this build (pipelines whose blob is on disk are not \
         queued; LARP_PIPELINE_NAMES=0: they are, and checked the old way)"
    );
    Some(Names { file, identity, used, state: Mutex::new(State { known, present, fresh: Vec::new(), whole }) })
}

impl Names {
    /// Whether the pipeline with `key` has a blob on disk under the name
    /// recorded for it (or queued for the writer since), and the names are
    /// used.
    pub(crate) fn known_on_disk(&self, key: &str) -> bool {
        if !self.used {
            return false;
        }
        let Some(key) = id(key) else { return false };
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.known.get(&key).is_some_and(|name| state.present.contains(name))
    }

    /// The pipeline with `key` has its blob under `name`, on disk or queued
    /// for the writer.
    pub(crate) fn note(&self, key: &str, name: &str) {
        let (Some(k), Some(n)) = (id(key), id(name)) else { return };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.present.insert(n);
        match state.known.insert(k, n) {
            Some(old) if old == n => {}
            Some(old) => {
                state.fresh.push((k, n));
                if CHANGED.fetch_add(1, Relaxed) < 10 {
                    tracing::info!(
                        key,
                        recorded = %hex(&old),
                        now = name,
                        "pipeline names: a pipeline's blob has another name than an earlier start of this build gave \
                         it (the first 10 said)"
                    );
                }
            }
            None => state.fresh.push((k, n)),
        }
    }

    /// Appends the names recorded since whose entries are written (not
    /// queued for the writer any more). Called by the blob writer's saves
    /// of the lists and at the end.
    pub(crate) fn save(&self) -> std::io::Result<usize> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.fresh.is_empty() {
            return Ok(0);
        }
        let fresh = std::mem::take(&mut state.fresh);
        let (ready, waiting): (Vec<_>, Vec<_>) =
            fresh.into_iter().partition(|(_, n)| !super::blobs::queued(&hex(n)));
        state.fresh = waiting;
        if ready.is_empty() {
            return Ok(0);
        }
        let mut out = Vec::with_capacity(HEAD + ready.len() * RECORD);
        if state.whole == 0 {
            out.extend_from_slice(TAG);
            out.extend_from_slice(&self.identity);
        }
        for (k, n) in &ready {
            out.extend_from_slice(k);
            out.extend_from_slice(n);
        }
        let written = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.file)
            .and_then(|mut file| {
                file.set_len(state.whole)?;
                file.seek(SeekFrom::End(0))?;
                file.write_all(&out)
            });
        match written {
            Ok(()) => {
                state.whole += out.len() as u64;
                Ok(ready.len())
            }
            Err(e) => {
                state.fresh.extend(ready);
                Err(e)
            }
        }
    }

    /// Names recorded and not in the file yet.
    pub(crate) fn unsaved(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).fresh.len()
    }
}

/// The writer's saves and the end: appends the names whose entries are
/// written (`Names::save`).
pub(crate) fn save() {
    let Some(names) = if_ready() else { return };
    if let Err(e) = names.save() {
        tracing::warn!(error = %e, "pipeline names: not saved for the next start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        let name = "0123456789abcdef0123456789abcdef";
        assert_eq!(hex(&id(name).unwrap()), name);
        assert!(id("0123").is_none());
        assert!(id("zz23456789abcdef0123456789abcdef").is_none());
    }

    #[test]
    fn parse_takes_only_its_identity_and_whole_records() {
        let identity = [7u8; 32];
        let mut bytes = TAG.to_vec();
        bytes.extend_from_slice(&identity);
        bytes.extend_from_slice(&[1u8; 16]);
        bytes.extend_from_slice(&[2u8; 16]);
        bytes.extend_from_slice(&[3u8; 5]);
        let (known, whole) = parse(&bytes, &identity);
        assert_eq!(known.get(&[1u8; 16]), Some(&[2u8; 16]));
        assert_eq!(whole, (HEAD + RECORD) as u64);
        let (known, whole) = parse(&bytes, &[8u8; 32]);
        assert!(known.is_empty());
        assert_eq!(whole, 0);
    }

    #[test]
    fn a_start_with_pipelines_made_without_their_bias_has_a_file_of_its_own() {
        let (exe, translator, replacements) = ([1u8; 32], [2u8; 32], [3u8; 32]);
        let switches = vec![("LARP_D3D12_DEBUG".to_owned(), "1".to_owned()), ("LARP_WARP".to_owned(), String::new())];
        for (switches, entries) in [(&switches[..], &b"C:\\cache\\pipelines\\blobs"[..]), (&[][..], &b"blobs"[..])] {
            // The identity as it was made before any pipeline could be made
            // without its bias (the body `identity` had then).
            let mut h = blake3::Hasher::new();
            h.update(b"larp pipeline names 1\0");
            h.update(&exe);
            h.update(&translator);
            h.update(&replacements);
            for (k, v) in switches {
                h.update(k.as_bytes());
                h.update(b"=");
                h.update(v.as_bytes());
                h.update(b"\0");
            }
            h.update(entries);
            let before = *h.finalize().as_bytes();
            let without = identity_of(&exe, &translator, &replacements, switches, entries, false);
            let with = identity_of(&exe, &translator, &replacements, switches, entries, true);
            // Without them: the file of before.
            assert_eq!(without, before);
            // With them: another identity, and another file's name.
            assert_ne!(with, without);
            assert_ne!(hex(&with)[..16], hex(&without)[..16]);
            // A file of the one is not read as the other's, either way.
            for (written, other) in [(with, without), (without, with)] {
                let mut bytes = TAG.to_vec();
                bytes.extend_from_slice(&written);
                bytes.extend_from_slice(&[1u8; 16]);
                bytes.extend_from_slice(&[2u8; 16]);
                assert_eq!(parse(&bytes, &written).0.get(&[1u8; 16]), Some(&[2u8; 16]));
                assert!(parse(&bytes, &other).0.is_empty());
                assert_eq!(parse(&bytes, &other).1, 0);
            }
        }
    }
}
