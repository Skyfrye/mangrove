//! Corpus regression: a fixed sample of the local corpus translated with `larp corpus run
//! --host nv`'s settings must give the golden run's results, byte for byte as the shader
//! cache encodes them (normal translation and, for pixel programs, the quad mask variant),
//! and the same error texts.
//!
//! Runs only where the corpus is (`LARP_CORPUS_DIR`, else the machine's folder); elsewhere
//! it passes after printing `skipped: no corpus`. The golden records are read from
//! `LARP_GOLDEN_DIR` (else the machine's `golden\nv`). `LARP_CORPUS_ONLY=<hash>,<hash>`
//! (prefixes allowed) adds containers to the sample. A container the golden run has not
//! recorded is skipped while that run is still going, and fails the test once it is complete
//! (its `runs.log` written). Nothing of the corpus is printed but hashes.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use larp_shader::{HwStage, emit};
use support::*;

/// The sample: containers of at most this many bytes and golden milliseconds (normal and
/// quad mask variant)...
const MAX_SIZE: u64 = 16 << 10;
const MAX_MS: f64 = 50.0;
/// ... in hash order, so many of each stage translated (None: no program translated).
const QUOTA: &[(Option<HwStage>, usize)] =
    &[(Some(HwStage::Ps), 48), (Some(HwStage::Cs), 32), (Some(HwStage::Vs), 24), (Some(HwStage::Ms), 24), (None, 4)];
/// And every program the golden run failed to translate within this many milliseconds (the
/// error paths of programs, beside the containers without one).
const FAILED_MS: f64 = 200.0;
/// Per container, both translations, in a debug build.
const TIMEOUT: Duration = Duration::from_secs(900);
/// A debug build's frames are larger than a release build's: more stack than the 2 MiB the
/// corpus tool's (release) workers have, so that only what overflows there overflows here.
const CORPUS_STACK: usize = 64 << 20;
/// Threads translating at once.
const THREADS: usize = 3;

/// A translation as recorded, with a panic as the corpus tool records it
/// (`panic:<message> at <file>:<line>`).
fn translate_recorded(bytes: &[u8], quad: bool) -> (Translated, f64) {
    let t = Instant::now();
    let r = catching(|| if quad { emit::translate_quad_masked(bytes) } else { emit::translate(bytes) });
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let translated = match r {
        Ok(result) => Translated::of(result),
        Err(p) => Translated { status: format!("panic:{} at {}", p.message, p.at), encoded: None },
    };
    (translated, ms)
}

/// Whether `ours` is the golden outcome: the same status (a panic's message alike, wherever
/// it was raised), length and digest.
fn same(golden: &GoldenOutcome, ours: &Translated) -> bool {
    let message = |s: &str| s.rsplit_once(" at ").map_or(s.to_owned(), |(m, _)| m.to_owned());
    if golden.status.starts_with("panic:") {
        return message(&golden.status) == message(&ours.status);
    }
    golden.status == ours.status && golden.len == ours.encoded_len() && golden.digest == ours.digest()
}

fn short(g: &GoldenOutcome) -> String {
    if g.status == "ok" { format!("ok {} {}", g.len, g.digest) } else { g.status.chars().take(160).collect() }
}

#[test]
fn sample_matches_golden() {
    let Some(corpus) = corpus_dir() else {
        println!("skipped: no corpus");
        return;
    };
    let golden = golden_dir();
    if !golden.join("meta").is_dir() {
        println!("skipped: no golden records in {}", golden.display());
        return;
    }
    let switches = switches_set();
    if !switches.is_empty() {
        println!("skipped: translation switches set ({switches:?}); the golden run was made with none");
        return;
    }
    host_nv();
    let complete = golden_complete(&golden);
    let started = Instant::now();
    let mut skipped = Vec::new();
    let mut failures = Vec::new();
    let mut todo = Vec::new();
    let mut chosen = sample(&corpus, MAX_SIZE, MAX_MS, QUOTA);
    for (hash, g) in golden_records(&golden) {
        let failed = g.normal.status != "ok" && g.stage != "?" && g.normal.ms + g.quad.ms <= FAILED_MS;
        if failed
            && !chosen.iter().any(|(h, _)| *h == hash)
            && let Ok(bytes) = std::fs::read(corpus.join(format!("{hash}.cdxil")))
        {
            chosen.push((hash, bytes));
        }
    }
    for (hash, bytes) in chosen {
        // what a diagnostics build translates otherwise is not what the golden run made
        if emit::differs_by_diagnostics(&bytes) {
            skipped.push(format!("{hash} (differs in a diagnostics build)"));
            continue;
        }
        match GoldenRecord::read(&golden, &hash) {
            Some(g) if g.normal.status == "crash" => skipped.push(format!("{hash} (crashed in the golden run)")),
            Some(g) => todo.push((hash, bytes, g)),
            None if complete => failures.push(format!("{hash}: no golden record (the golden run is complete)")),
            None => skipped.push(format!("{hash} (not recorded yet)")),
        }
    }
    let todo = Arc::new(todo);
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= todo.len() {
                        break;
                    }
                    let todo = Arc::clone(&todo);
                    let outcome = guarded(CORPUS_STACK, TIMEOUT, move || {
                        let (_, bytes, _) = &todo[i];
                        let normal = translate_recorded(bytes, false);
                        let quad = (stage_of(bytes) == Some(HwStage::Ps)).then(|| translate_recorded(bytes, true));
                        (normal, quad)
                    });
                    results.lock().unwrap().push((i, outcome));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|r| r.0);
    let (mut translations, mut ms_total) = (0, 0.0);
    for (i, outcome) in results {
        let (hash, _, g) = &todo[i];
        let ((normal, ms_n), quad) = match outcome {
            Outcome::Done(r) => r,
            other => {
                failures.push(format!("{hash}: {}", other.failure().unwrap_or_default()));
                continue;
            }
        };
        translations += 1;
        ms_total += ms_n;
        if !same(&g.normal, &normal) {
            failures.push(format!("{hash} {}: normal: golden {} -> now {}", g.stage, short(&g.normal), normal.short()));
        }
        match quad {
            Some((quad, ms_q)) => {
                translations += 1;
                ms_total += ms_q;
                if !same(&g.quad, &quad) {
                    failures.push(format!("{hash} {}: quad: golden {} -> now {}", g.stage, short(&g.quad), quad.short()));
                }
            }
            None if g.quad.status != "-" => {
                failures.push(format!("{hash} {}: quad: golden {} -> now not made", g.stage, short(&g.quad)));
            }
            None => {}
        }
    }
    println!(
        "compared {} containers ({translations} translations, {:.1} s of translation) in {:.1} s; golden run {}",
        todo.len(),
        ms_total / 1e3,
        started.elapsed().as_secs_f64(),
        if complete { "complete" } else { "still going" }
    );
    if !skipped.is_empty() {
        println!("skipped {}:\n  {}", skipped.len(), skipped.join("\n  "));
    }
    assert!(failures.is_empty(), "{} differences from the golden run:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn encoding_is_the_shader_caches() {
    // A fixed result encoded: pins the copy of `encode` against an accidental edit (the
    // digests the golden run recorded are of this layout).
    use larp_shader::RootType;
    use larp_shader::emit::{HostShader, StaticSampler, UserData};
    let s = HostShader {
        stage: HwStage::Ps,
        dxil: vec![1, 2, 3],
        user_data: vec![UserData { index: 4, slot: 5, root: RootType::Other(7), dword: 6 }],
        samplers: vec![[8, 9, 10, 11]],
        static_samplers: vec![StaticSampler {
            filter: 12,
            address: [13, 14, 15],
            mip_lod_bias: 1.0,
            max_anisotropy: 16,
            comparison: 17,
            border: 18,
            min_lod: 2.0,
            max_lod: 3.0,
        }],
        root_cbvs: vec![19],
        table_cbvs: Vec::new(),
        root_srvs: vec![20, 21],
        root_uavs: vec![],
        root_indexed_views: vec![larp_shader::resource::RootIndexedView {
            table_slot: 22,
            constant_slot: 23,
            constant_dword: 24,
            byte_offset: 25,
            shift: 26,
        }],
        half_views: vec![(27, 28)],
        half_accesses: 29,
        lds_meetings: [30, 31],
        constant_reads: vec![(32, 33, 34, 35)],
        slot_views: vec![(36, emit::EVERY_ENTRY)],
        promoted: Default::default(),
    };
    let encoded = encode(&s);
    let words = |w: &[u32]| w.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let mut expected = b"VSH1".to_vec();
    expected.extend(words(&[5, 3]));
    expected.extend([1, 2, 3]);
    expected.extend(words(&[1, 4, 5, 13, 6]));
    expected.extend(words(&[1, 8, 9, 10, 11]));
    expected.extend(words(&[1, 12, 13, 14, 15, 1.0f32.to_bits(), 16, 17, 18, 2.0f32.to_bits(), 3.0f32.to_bits()]));
    expected.extend(words(&[1]));
    expected.extend([19]);
    expected.extend(words(&[2]));
    expected.extend([20, 21]);
    expected.extend(words(&[0]));
    expected.extend(words(&[1, 22, 23, 24, 25, 26]));
    expected.extend(words(&[1, 27, 28]));
    expected.extend(words(&[29, 30, 31]));
    expected.extend(words(&[1, 32, 33, 34, 35]));
    expected.extend(words(&[1, 36, u32::MAX]));
    assert_eq!(encoded, expected);
}
