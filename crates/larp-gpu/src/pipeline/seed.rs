//! Built-in seed list of pipeline keys observed across earlier runs:
//! drawn graphics/mesh/quad-variant pipelines (ranked most drawn first) and
//! dispatched compute pipelines (sorted for binary search).
//!
//! Each entry is the 16-byte BLAKE3 pipeline key (`make::key_of`), which
//! depends only on the title's shader stage, shader container hash, and
//! graphics state — independent of host PC, GPU, driver version, or translator.
//! On a cold first start (empty cache folder, no local `drawn-pipelines.bin`
//! yet), this seed lets the loading screen compile the pipelines actually used
//! in play — including the ~1,284 dispatched compute pipelines and ~2,798
//! drawn graphics/mesh/quad-variant pipelines — while leaving the ~1,398
//! never-dispatched compute pipelines and ~78,000 never-drawn graphics/mesh
//! pipelines to background fill once the world is up.
//!
//! The compute list must hold every compute program the world dispatches at
//! the title's defaults: one it lacks is made in the background, and a
//! dispatch that finds it unmade waits for its whole compile. The first list
//! (1,124, from four timing runs of 12-07) lacked 152 that our runs since
//! dispatched, among them the ray-traced sun shadow programs (693d1d787d4a22eb,
//! 7ec122fc9eedf367, ffd9788ba9fec033: every frame since our default puts in
//! `rt_directional_shadows` medium) and three dispatched every frame in 19
//! runs: a cold start's world opened with a 10 s frame (16 computes made on
//! the draw path, coldE4 12-08). 12-08 it took every compute key of the main
//! cache's drawn list (4,938 keys over the harness's runs, settings sweeps
//! included), and the 8 more a tester's first start of build 15 waited for
//! in the world (its log's waits of 100 ms or more: 14 s of its 53 s).
//!
//! `LARP_PIPELINE_SEED=0` (or `off`): disables the built-in seed.
//! `LARP_PIPELINE_SEED=1221`: the list of 12-21 in place of the default one
//! ([`EMBEDDED_1221`]).
//! `LARP_PIPELINE_SEED=<path>`: loads a seed file from `<path>` instead.

use std::sync::OnceLock;

const TAG: &[u8; 8] = b"VICSED1\0";
const HEADER: usize = 8 + 4 + 4;
const KEY_LEN: usize = 16;

static EMBEDDED: &[u8] = include_bytes!("../../data/seed-pipelines.bin");

/// The list of 12-21 (`LARP_PIPELINE_SEED=1221`, off by default): the default list's drawn
/// keys, and as dispatched computes every compute in the drawn lists of our own runs since
/// 12-08 (the owner's play cache, the harness's caches) with the default list's. 1,511
/// computes against the default's 1,284: a tester's build 63 session (GTX 1660 Ti, 12-21)
/// held 27 frames for computes compiled on the draw path, 82 s in all (one frame 14.2 s),
/// and every one of those 27 is among the 227 computes our runs dispatched that the default
/// list lacks. The loading screen waits for the dispatched computes (`make.rs`
/// `is_dispatched_compute`): a start without their blobs compiles the 227 there (on that
/// tester's PC 1 to 7 s each, on its 6 workers), a later start makes them from their blobs.
static EMBEDDED_1221: &[u8] = include_bytes!("../../data/seed-pipelines-1221.bin");

pub(crate) type Key = [u8; KEY_LEN];

struct Seed {
    drawn: Vec<Key>,
    compute: Vec<Key>,
}

static SEED: OnceLock<Seed> = OnceLock::new();

/// The list of 12-21 is the one loaded ([`EMBEDDED_1221`]).
static IS_1221: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the list of 12-21 is the one in use (`LARP_PIPELINE_SEED=1221`).
pub(crate) fn is_1221() -> bool {
    let _ = seed();
    IS_1221.load(std::sync::atomic::Ordering::Relaxed)
}

fn key_bytes(key: &str) -> Option<Key> {
    if key.len() != 32 {
        return None;
    }
    let mut out = [0u8; KEY_LEN];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(key.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Parses a `VICSED1\0` seed payload into `(drawn, sorted_compute)`.
/// Returns `None` if the tag is wrong, the payload is truncated, or counts overflow.
fn parse(bytes: &[u8]) -> Option<Seed> {
    if bytes.len() < HEADER || &bytes[..8] != TAG {
        return None;
    }
    let drawn_n = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let compute_n = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    let need = HEADER.checked_add(drawn_n.checked_add(compute_n)?.checked_mul(KEY_LEN)?)?;
    if bytes.len() < need {
        return None;
    }
    let mut drawn = Vec::with_capacity(drawn_n);
    let mut at = HEADER;
    for _ in 0..drawn_n {
        drawn.push(bytes[at..at + KEY_LEN].try_into().ok()?);
        at += KEY_LEN;
    }
    let mut compute = Vec::with_capacity(compute_n);
    for _ in 0..compute_n {
        compute.push(bytes[at..at + KEY_LEN].try_into().ok()?);
        at += KEY_LEN;
    }
    compute.sort_unstable();
    compute.dedup();
    Some(Seed { drawn, compute })
}

fn load_from(setting: Option<&str>) -> Seed {
    let empty = || Seed { drawn: Vec::new(), compute: Vec::new() };
    match setting.map(|s| s.trim()) {
        Some(v) if v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("off") => {
            tracing::info!("LARP_PIPELINE_SEED=0: built-in pipeline seed disabled");
            empty()
        }
        Some("1221") => match parse(EMBEDDED_1221) {
            Some(seed) => {
                IS_1221.store(true, std::sync::atomic::Ordering::Relaxed);
                tracing::info!(
                    drawn = seed.drawn.len(),
                    compute = seed.compute.len(),
                    "pipeline seed: the built-in list of 12-21 loaded (LARP_PIPELINE_SEED=1221; unset: the default \
                     list): every compute our runs dispatched, made on the loading screen"
                );
                seed
            }
            None => {
                tracing::warn!("pipeline seed: the list of 12-21 is invalid, continuing without seed");
                empty()
            }
        },
        None | Some("") | Some("1") | Some("on") | Some("ON") => match parse(EMBEDDED) {
            Some(seed) => {
                tracing::info!(
                    drawn = seed.drawn.len(),
                    compute = seed.compute.len(),
                    "pipeline seed: built-in drawn and dispatched-compute key list loaded (LARP_PIPELINE_SEED=0 to disable)"
                );
                seed
            }
            None => {
                tracing::warn!("pipeline seed: embedded seed payload invalid, continuing without seed");
                empty()
            }
        },
        Some(path) => match std::fs::read(path).ok().and_then(|b| parse(&b)) {
            Some(seed) => {
                tracing::info!(
                    path,
                    drawn = seed.drawn.len(),
                    compute = seed.compute.len(),
                    "pipeline seed: loaded external key list from LARP_PIPELINE_SEED"
                );
                seed
            }
            None => {
                tracing::warn!(path, "pipeline seed: could not load LARP_PIPELINE_SEED file, continuing without seed");
                empty()
            }
        },
    }
}

fn seed() -> &'static Seed {
    SEED.get_or_init(|| load_from(std::env::var("LARP_PIPELINE_SEED").ok().as_deref()))
}

/// Built-in drawn graphics/mesh/quad-variant keys, ranked most drawn first.
pub(crate) fn drawn_keys() -> &'static [Key] {
    &seed().drawn
}

/// Whether `key` (32 hex digits) is in the built-in dispatched compute list.
pub(crate) fn is_dispatched_compute(key: &str) -> bool {
    let Some(bytes) = key_bytes(key) else { return false };
    seed().compute.binary_search(&bytes).is_ok()
}

/// Whether the active seed provides a non-empty dispatched compute list.
pub(crate) fn has_compute_list() -> bool {
    !seed().compute.is_empty()
}

/// `(drawn_count, compute_count)` of the active seed.
pub(crate) fn counts() -> (usize, usize) {
    let s = seed();
    (s.drawn.len(), s.compute.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_seed_parses_and_compute_keys_are_sorted() {
        let parsed = parse(EMBEDDED).expect("embedded seed must parse");
        assert!(parsed.drawn.len() >= 2000, "expected >= 2000 drawn keys, got {}", parsed.drawn.len());
        assert!(parsed.compute.len() >= 1000, "expected >= 1000 compute keys, got {}", parsed.compute.len());
        assert!(parsed.compute.windows(2).all(|w| w[0] < w[1]));
        // First compute key must be found via binary search.
        let first_hex: String = parsed.compute[0].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(key_bytes(&first_hex), Some(parsed.compute[0]));
        assert!(parsed.compute.binary_search(&parsed.compute[0]).is_ok());
    }

    #[test]
    fn the_list_of_12_21_holds_the_default_ones_computes_and_more() {
        let default = parse(EMBEDDED).expect("default seed");
        let newer = parse(EMBEDDED_1221).expect("seed of 12-21 must parse");
        assert!(newer.compute.len() > default.compute.len());
        assert!(default.compute.iter().all(|k| newer.compute.binary_search(k).is_ok()));
        assert_eq!(newer.drawn, default.drawn);
        assert_eq!(load_from(Some("1221")).compute.len(), newer.compute.len());
        assert_eq!(load_from(None).compute.len(), default.compute.len());
    }

    #[test]
    fn parse_valid_and_rejects_bad_payloads() {
        let mut buf = Vec::new();
        buf.extend_from_slice(TAG);
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        let d0 = [0xaa; 16];
        let c1 = [0x22; 16];
        let c0 = [0x11; 16];
        buf.extend_from_slice(&d0);
        // Deliberately unsorted input: parse must sort compute keys.
        buf.extend_from_slice(&c1);
        buf.extend_from_slice(&c0);
        let parsed = parse(&buf).unwrap();
        assert_eq!(parsed.drawn, vec![d0]);
        assert_eq!(parsed.compute, vec![c0, c1]);

        // Bad tag rejected.
        let mut bad = buf.clone();
        bad[0] = b'X';
        assert!(parse(&bad).is_none());

        // Truncated rejected.
        assert!(parse(&buf[..buf.len() - 1]).is_none());
        assert!(parse(&buf[..HEADER - 1]).is_none());
    }

    #[test]
    fn load_from_honors_disable_and_default() {
        let off = load_from(Some("0"));
        assert!(off.drawn.is_empty() && off.compute.is_empty());
        let off2 = load_from(Some("OFF"));
        assert!(off2.drawn.is_empty() && off2.compute.is_empty());
        let def = load_from(None);
        assert!(!def.drawn.is_empty() && !def.compute.is_empty());
    }
}
