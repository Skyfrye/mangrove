//! Determinism: the same containers translated again in one process give the same bytes,
//! whatever ran before on the thread, on two threads at once, the quad mask variant before
//! the normal translation or after it, the containers in either order. The translator keeps
//! state per thread (the program being emitted, what a lowering left behind) and settings per
//! process; a leftover of one translation that changes the next shows up here.
//!
//! On the hand-made programs of `support` always; on a fixed sample of the local corpus where
//! it is (else that test passes after printing `skipped: no corpus`).

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use larp_shader::{HwStage, emit};
use support::*;

/// The corpus sample: containers of at most this many bytes and golden milliseconds, in hash
/// order, so many of each stage translated.
const MAX_SIZE: u64 = 16 << 10;
const MAX_MS: f64 = 50.0;
const QUOTA: &[(Option<HwStage>, usize)] =
    &[(Some(HwStage::Ps), 16), (Some(HwStage::Cs), 8), (Some(HwStage::Vs), 8), (Some(HwStage::Ms), 8)];
/// Per pass over a sample, in a debug build.
const TIMEOUT: Duration = Duration::from_secs(1800);
/// More than a debug build's frames need (see `corpus.rs`).
const BIG_STACK: usize = 64 << 20;

/// Per container, the normal translation and (pixel programs) the quad mask variant.
type Results = Vec<(Translated, Option<Translated>)>;

/// Every container of `sample` in order (reversed: last first), each translated normally and
/// then as the quad mask variant (`quad_first`: the other way round). Results in the sample's
/// order either way.
fn translate_all(sample: &[(String, Vec<u8>)], quad_first: bool, reversed: bool) -> Results {
    let mut order: Vec<usize> = (0..sample.len()).collect();
    if reversed {
        order.reverse();
    }
    let mut out: Vec<Option<(Translated, Option<Translated>)>> = vec![None; sample.len()];
    for i in order {
        let bytes = &sample[i].1;
        let pixel = stage_of(bytes) == Some(HwStage::Ps);
        let quad = || Translated::of(emit::translate_quad_masked(bytes));
        out[i] = Some(if quad_first && pixel {
            let q = quad();
            (Translated::of(emit::translate(bytes)), Some(q))
        } else {
            let n = Translated::of(emit::translate(bytes));
            (n, pixel.then(quad))
        });
    }
    out.into_iter().map(|r| r.expect("every container")).collect()
}

/// The containers whose results differ between `a` and `b`.
fn differences(what: &str, sample: &[(String, Vec<u8>)], a: &Results, b: &Results) -> Vec<String> {
    let mut out = Vec::new();
    for (((hash, _), (an, aq)), (bn, bq)) in sample.iter().zip(a).zip(b) {
        if an != bn {
            out.push(format!("{what}: {hash} normal: {} -> {}", an.short(), bn.short()));
        }
        if aq != bq {
            let s = |q: &Option<Translated>| q.as_ref().map_or("not made".into(), Translated::short);
            out.push(format!("{what}: {hash} quad: {} -> {}", s(aq), s(bq)));
        }
    }
    out
}

fn done<T>(what: &str, o: Outcome<T>) -> T {
    match o {
        Outcome::Done(v) => v,
        other => panic!("{what}: {}", other.failure().unwrap_or_default()),
    }
}

/// The passes over `sample` compared with the first.
fn check(sample: Vec<(String, Vec<u8>)>, stack: usize) {
    host_nv();
    let started = Instant::now();
    let sample = Arc::new(sample);
    let mut failures = Vec::new();
    // the same thread twice
    let s = Arc::clone(&sample);
    let (first, again) = done(
        "one thread",
        guarded(stack, TIMEOUT, move || (translate_all(&s, false, false), translate_all(&s, false, false))),
    );
    failures.extend(differences("the same thread again", &sample, &first, &again));
    // two threads at once
    let both: Vec<Outcome<Results>> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let s = Arc::clone(&sample);
                scope.spawn(move || guarded(stack, TIMEOUT, move || translate_all(&s, false, false)))
            })
            .collect();
        runs.into_iter().map(|r| r.join().expect("a driver thread")).collect()
    });
    for (k, o) in both.into_iter().enumerate() {
        let r = done("two threads", o);
        failures.extend(differences(&format!("thread {} of two at once", k + 1), &sample, &first, &r));
    }
    // the quad mask variant first, the containers last first
    let s = Arc::clone(&sample);
    let swapped = done("quad first", guarded(stack, TIMEOUT, move || translate_all(&s, true, true)));
    failures.extend(differences("quad first, in reverse order", &sample, &first, &swapped));
    let ok = first.iter().filter(|(n, _)| n.encoded.is_some()).count();
    println!(
        "{} containers ({ok} translated, {} pixel programs) five times over in {:.1} s",
        sample.len(),
        first.iter().filter(|(_, q)| q.is_some()).count(),
        started.elapsed().as_secs_f64()
    );
    assert!(failures.is_empty(), "{} differences:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn hand_made_programs_are_deterministic() {
    let sample = minimal_containers().into_iter().map(|(name, bytes)| (name.to_owned(), bytes)).collect();
    check(sample, STACK);
}

#[test]
fn corpus_sample_is_deterministic() {
    let Some(corpus) = corpus_dir() else {
        println!("skipped: no corpus");
        return;
    };
    let switches = switches_set();
    if !switches.is_empty() {
        println!("note: translation switches set ({switches:?})");
    }
    check(sample(&corpus, MAX_SIZE, MAX_MS, QUOTA), BIG_STACK);
}
