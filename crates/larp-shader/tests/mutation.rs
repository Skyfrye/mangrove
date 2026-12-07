//! Mutation robustness over the local corpus (slow: `#[ignore]`d; run it with
//! `cargo test -p larp-shader --test mutation -- --ignored --nocapture`, `--release` for
//! the release build's behaviour: no overflow checks, 2 MiB stacks).
//!
//! A fixed sample of containers, each mutated a fixed number of times by a fixed PRNG: bits
//! flipped, dwords zeroed, replaced or copied, branch offsets changed and the code cut short in
//! the native program (unpacked, mutated, packed again), bytes flipped anywhere in its record,
//! stage data and image, bytes flipped, zeroed or cut off in the `DXIL` part as stored. Every
//! translation (and the quad mask variant of a pixel program) must return, Ok or Err, without
//! a panic, an abort, a stack overflow or a hang.
//!
//! An abort or a stack overflow ends a process, so the test (`mutated_corpus_returns`) runs
//! the mutations in child processes of this test binary (`mutation_worker`, 3 at a time, one
//! translation each), and starts a child again after the mutation that ended the last one.
//! A child that sees a hang reports it and exits. Findings name the container's hash and the
//! mutation (what, where); no container or mutated bytes are written anywhere.
//!
//! `LARP_MUTATION_CONTAINERS` (default 64) and `LARP_MUTATIONS` (per container, default 64)
//! size the run (4,096 cases: about 40 s in a debug build, which also checks arithmetic
//! overflow); `LARP_CORPUS_ONLY` adds containers to the sample.

mod support;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_shader::{Container, FourCC, HwStage, emit};
use support::*;

/// The sample: small, fast containers (bytes, golden milliseconds), in hash order, so many of
/// each stage translated (scaled to `LARP_MUTATION_CONTAINERS`).
const MAX_SIZE: u64 = 8192;
const MAX_MS: f64 = 100.0;
const SHARDS: usize = 3;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn the_sample() -> Vec<(String, Vec<u8>)> {
    let Some(dir) = corpus_dir() else { return Vec::new() };
    let n = env_usize("LARP_MUTATION_CONTAINERS", 64);
    let quota = [
        (Some(HwStage::Ps), n * 6 / 16),
        (Some(HwStage::Cs), n * 4 / 16),
        (Some(HwStage::Vs), n * 3 / 16),
        (Some(HwStage::Ms), n - n * 6 / 16 - n * 4 / 16 - n * 3 / 16),
    ];
    sample(&dir, MAX_SIZE, MAX_MS, &quota)
}

// ---------------------------------------------------------------------------------------------
// A container taken apart and put together again

struct Dissected {
    parts: Vec<([u8; 4], Vec<u8>)>,
    /// Index of the `DXIL` part.
    dxil: usize,
    /// Where the native blob's `XDAT` entry is in the `DXIL` part.
    entry: usize,
    /// The unpacked `FSSM` image.
    image: Vec<u8>,
    /// Per program, the program `translate` takes first: where its record, its stage data
    /// end (as `native.rs` reads it) and its code lie in the image.
    programs: Vec<Program>,
}

#[derive(Clone, Copy)]
struct Program {
    stage: HwStage,
    record: usize,
    data_end: usize,
    code: usize,
    code_len: usize,
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn dissect(bytes: &[u8]) -> Option<Dissected> {
    let c = Container::parse(bytes).ok()?;
    let parts: Vec<([u8; 4], Vec<u8>)> = c.parts.iter().map(|p| (p.fourcc.0, p.data.to_vec())).collect();
    let dxil = c.parts.iter().position(|p| p.fourcc == FourCC::DXIL)?;
    let part = &parts[dxil].1;
    if part.get(0x18..0x1C) != Some(b"XDAT") {
        return None;
    }
    let count = u32_at(part, 0x1C)? as usize;
    let entry = (0..count.min(64)).map(|i| 0x24 + 12 * i).find(|&at| u32_at(part, at) == Some(0x0d))?;
    let (offset, size) = (u32_at(part, entry + 4)? as usize, u32_at(part, entry + 8)? as usize);
    let blob = part.get(offset..offset + size)?;
    let packed = u64_at(blob, 8)? as usize;
    let unpacked = u64_at(blob, 16)? as usize;
    let stream = blob.get(0x18..0x18 + packed)?;
    let mut image = vec![0u8; unpacked];
    let (out, rc) = zlib_rs::decompress_slice(&mut image, stream, zlib_rs::InflateConfig::default());
    if rc != zlib_rs::ReturnCode::Ok || out.len() != unpacked {
        return None;
    }
    let payload = 0x10;
    let mut programs = Vec::new();
    for stage in [HwStage::Ls, HwStage::Hs, HwStage::Es, HwStage::Gs, HwStage::Vs, HwStage::Ps, HwStage::Ms, HwStage::Cs] {
        let start = u64_at(&image, payload + slot_of(stage))?;
        if start == ABSENT {
            continue;
        }
        let record = payload + start as usize;
        let code = payload + u64_at(&image, record)? as usize;
        let code_len = u64_at(&image, record + 8)? as usize;
        let data_end = (record + RECORD_SIZE + stage_data_len(stage)).min(image.len());
        if code + code_len > image.len() {
            return None;
        }
        programs.push(Program { stage, record, data_end, code, code_len });
    }
    // the program translated first
    programs.sort_by_key(|p| !matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms));
    (!programs.is_empty()).then_some(Dissected { parts, dxil, entry, image, programs })
}

/// The container again with `image` packed in place of the native blob (appended to the
/// `DXIL` part, its index entry and the program size made to say so), or with `part` as the
/// `DXIL` part as it is.
fn rebuild(d: &Dissected, image: Option<&[u8]>, part: Option<Vec<u8>>) -> Vec<u8> {
    let part = match (image, part) {
        (_, Some(part)) => part,
        (Some(image), None) => {
            let mut part = d.parts[d.dxil].1.clone();
            part.resize(part.len().next_multiple_of(4), 0);
            let at = part.len();
            let blob = xbch(image);
            part.extend(&blob);
            part.resize(part.len().next_multiple_of(4), 0);
            let len = part.len();
            part[d.entry + 4..d.entry + 8].copy_from_slice(&(at as u32).to_le_bytes());
            part[d.entry + 8..d.entry + 12].copy_from_slice(&(blob.len() as u32).to_le_bytes());
            part[4..8].copy_from_slice(&((len / 4) as u32).to_le_bytes());
            part
        }
        (None, None) => d.parts[d.dxil].1.clone(),
    };
    let parts: Vec<(&[u8; 4], &[u8])> =
        d.parts.iter().enumerate().map(|(i, (f, data))| (f, if i == d.dxil { &part[..] } else { &data[..] })).collect();
    dxbc(&parts)
}

/// Mutation `m` of a container: its bytes and what was done.
fn mutate(d: &Dissected, hash: &str, m: usize) -> (Vec<u8>, String) {
    let seed = u64::from_str_radix(&hash[..16.min(hash.len())], 16).unwrap_or(0) ^ (m as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut rng = Rng::new(seed);
    // mostly the program translated
    let p = if d.programs.len() > 1 && rng.below(5) == 0 { d.programs[1 + rng.below(d.programs.len() - 1)] } else { d.programs[0] };
    let mut image = d.image.clone();
    let dwords = p.code_len / 4;
    let code_dword = |rng: &mut Rng| p.code + 4 * rng.below(dwords.max(1));
    let kind = if dwords == 0 { 6 + rng.below(4) } else { rng.below(10) };
    let what = match kind {
        0 => {
            let n = 1 + rng.below(4);
            let mut at = Vec::new();
            for _ in 0..n {
                let byte = p.code + rng.below(p.code_len);
                let bit = rng.below(8);
                image[byte] ^= 1 << bit;
                at.push(format!("{:#x}.{bit}", byte - p.code));
            }
            format!("{:?} code bits flipped at {}", p.stage, at.join(","))
        }
        1 => {
            let n = 1 + rng.below(2);
            let mut at = Vec::new();
            for _ in 0..n {
                let w = code_dword(&mut rng);
                image[w..w + 4].fill(0);
                at.push(format!("{:#x}", w - p.code));
            }
            format!("{:?} code dwords zeroed at {}", p.stage, at.join(","))
        }
        2 => {
            let w = code_dword(&mut rng);
            let v = rng.next_u32();
            image[w..w + 4].copy_from_slice(&v.to_le_bytes());
            format!("{:?} code dword at {:#x} = {v:#010x}", p.stage, w - p.code)
        }
        3 => {
            let (from, to) = (code_dword(&mut rng), code_dword(&mut rng));
            let word: [u8; 4] = image[from..from + 4].try_into().unwrap();
            image[to..to + 4].copy_from_slice(&word);
            format!("{:?} code dword at {:#x} copied to {:#x}", p.stage, from - p.code, to - p.code)
        }
        4 => {
            // a branch's offset: SOPP s_branch and s_cbranch_*
            let branches: Vec<usize> = (0..dwords)
                .map(|i| p.code + 4 * i)
                .filter(|&w| {
                    let v = u32::from_le_bytes(image[w..w + 4].try_into().unwrap());
                    v >> 23 == 0x17F && matches!((v >> 16) & 0x7F, 2 | 4..=9)
                })
                .collect();
            if branches.is_empty() {
                let w = code_dword(&mut rng);
                image[w] ^= 1;
                format!("{:?} code bit flipped at {:#x}.0 (no branch)", p.stage, w - p.code)
            } else {
                let w = branches[rng.below(branches.len())];
                let delta = if rng.below(2) == 0 { rng.below(17) as i16 - 8 } else { rng.next_u32() as i16 };
                image[w..w + 2].copy_from_slice(&delta.to_le_bytes());
                format!("{:?} branch at {:#x} offset = {delta}", p.stage, w - p.code)
            }
        }
        5 => {
            let len = if rng.below(4) == 0 { rng.below(p.code_len) } else { 4 * rng.below(dwords) };
            image[p.record + 8..p.record + 16].copy_from_slice(&(len as u64).to_le_bytes());
            format!("{:?} code cut to {len:#x} of {:#x} bytes", p.stage, p.code_len)
        }
        6 => {
            let at = p.record + rng.below(p.data_end - p.record);
            let v = if rng.below(2) == 0 { 0xFF } else { 1 << rng.below(8) };
            image[at] ^= v;
            format!("{:?} record/stage data byte {:#x} ^= {v:#x}", p.stage, at - p.record)
        }
        7 => {
            let at = rng.below(image.len());
            let v = 1u8 << rng.below(8);
            image[at] ^= v;
            format!("image byte {at:#x} ^= {v:#x}")
        }
        8 => {
            let mut part = d.parts[d.dxil].1.clone();
            let at = rng.below(part.len());
            let (v, how) = if rng.below(2) == 0 { (0, "zeroed") } else { (part[at] ^ (1 << rng.below(8)), "bit flipped") };
            part[at] = v;
            return (rebuild(d, None, Some(part)), format!("DXIL part byte {at:#x} {how}"));
        }
        _ => {
            let mut part = d.parts[d.dxil].1.clone();
            let len = rng.below(part.len());
            part.truncate(len);
            return (rebuild(d, None, Some(part)), format!("DXIL part cut to {len:#x} bytes"));
        }
    };
    (rebuild(d, Some(&image), None), what)
}

// ---------------------------------------------------------------------------------------------
// The worker (a child process): runs the mutations of its shard from a given one on

/// A debug build's frames are larger than a release build's (see `corpus.rs`).
fn worker_stack() -> usize {
    if cfg!(debug_assertions) { 64 << 20 } else { STACK }
}

fn translations(bytes: Vec<u8>) -> String {
    let pixel = stage_of(&bytes) == Some(HwStage::Ps);
    let status = |r: Result<emit::HostShader, larp_shader::ShaderError>| match r {
        Ok(_) => "ok".to_owned(),
        Err(_) => "err".to_owned(),
    };
    let normal = status(emit::translate(&bytes));
    let quad = if pixel { status(emit::translate_quad_masked(&bytes)) } else { "-".into() };
    format!("{normal}/{quad}")
}

#[test]
#[ignore = "a child of mutated_corpus_returns"]
fn mutation_worker() {
    let Ok(shard) = std::env::var("LARP_MUTATION_SHARD") else { return };
    let (k, shards) = shard.split_once('/').map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap())).unwrap();
    let from = env_usize("LARP_MUTATION_FROM", 0);
    let per = env_usize("LARP_MUTATIONS", 64);
    host_nv();
    let sample = the_sample();
    let mut timeouts: Vec<Option<Duration>> = vec![None; sample.len()];
    for case in (from..sample.len() * per).filter(|c| c % shards == k) {
        let (ci, m) = (case / per, case % per);
        let (hash, bytes) = &sample[ci];
        let Some(d) = dissect(bytes) else {
            println!("MUT SKIP {case} {hash}: no native program to mutate");
            continue;
        };
        // the container as it is first, for the time it takes (the timeout: 50 times that)
        let timeout = match timeouts[ci] {
            Some(t) => t,
            None => {
                let bytes = bytes.clone();
                let t = Instant::now();
                let o = guarded(worker_stack(), Duration::from_secs(3600), move || translations(bytes));
                let t = Duration::from_secs(60).max(t.elapsed() * 50);
                println!("MUT BASE {hash}: {:?}, timeout {} s", o.failure().unwrap_or_else(|| "returned".into()), t.as_secs());
                timeouts[ci] = Some(t);
                t
            }
        };
        let (mutated, what) = mutate(&d, hash, m);
        println!("MUT BEGIN {case} {hash} #{m}: {what}");
        match guarded(worker_stack(), timeout, move || translations(mutated)) {
            Outcome::Done(status) => println!("MUT END {case} {status}"),
            Outcome::Panicked(p) => println!("MUT PANIC {case} {hash} #{m}: {what}: {p}"),
            Outcome::Hung => {
                println!("MUT HANG {case} {hash} #{m}: {what}: no result in {} s", timeout.as_secs());
                std::process::exit(3);
            }
        }
    }
    println!("MUT DONE");
}

// ---------------------------------------------------------------------------------------------
// The test: the supervisor of the workers

#[test]
#[ignore = "slow: mutates and translates a sample of the local corpus"]
fn mutated_corpus_returns() {
    if corpus_dir().is_none() {
        println!("skipped: no corpus");
        return;
    }
    let per = env_usize("LARP_MUTATIONS", 64);
    let sample = the_sample();
    let total = sample.len() * per;
    println!("{} containers, {per} mutations each: {total} cases on {SHARDS} child processes", sample.len());
    let started = Instant::now();
    let findings = Mutex::new(Vec::<String>::new());
    let counts = Mutex::new((0usize, 0usize)); // (cases ended, of them with an Err)
    let exe = std::env::current_exe().expect("the test binary");
    std::thread::scope(|s| {
        for k in 0..SHARDS {
            let (exe, findings, counts) = (&exe, &findings, &counts);
            s.spawn(move || {
                let mut from = 0;
                loop {
                    let mut child = Command::new(exe)
                        .args(["mutation_worker", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
                        .env("LARP_MUTATION_SHARD", format!("{k}/{SHARDS}"))
                        .env("LARP_MUTATION_FROM", from.to_string())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .expect("start a worker");
                    let stderr = child.stderr.take().unwrap();
                    let errors = std::thread::spawn(move || {
                        let mut last: Vec<String> = Vec::new();
                        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                            last.push(line);
                            if last.len() > 8 {
                                last.remove(0);
                            }
                        }
                        last
                    });
                    let (mut begun, mut done) = (None::<(usize, String)>, false);
                    for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
                        // (anywhere in the line: with one test thread the harness writes the
                        // test's name before the test's first line)
                        let Some(rest) = line.find("MUT ").map(|at| &line[at + 4..]) else { continue };
                        let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                        let case = rest.split(' ').next().and_then(|c| c.parse::<usize>().ok());
                        match word {
                            "BEGIN" => begun = case.map(|c| (c, rest.split_once(' ').map_or("", |x| x.1).to_owned())),
                            "END" => {
                                let mut c = counts.lock().unwrap();
                                c.0 += 1;
                                c.1 += usize::from(rest.contains("err"));
                                if c.0 % 100 == 0 {
                                    println!("  {} of {total} cases ({:.0} s)", c.0, started.elapsed().as_secs_f64());
                                }
                                begun = None;
                            }
                            "PANIC" | "HANG" => {
                                println!("MUT {word} {rest}");
                                findings.lock().unwrap().push(format!("{word} {rest}"));
                                counts.lock().unwrap().0 += 1;
                                begun = None;
                                if word == "HANG" {
                                    from = case.map_or(from, |c| c + 1);
                                }
                            }
                            "BASE" | "SKIP" => println!("  MUT {word} {rest}"),
                            "DONE" => done = true,
                            _ => {}
                        }
                    }
                    let status = child.wait().expect("a worker's exit");
                    let last = errors.join().unwrap_or_default();
                    if done {
                        break;
                    }
                    match begun {
                        // the process ended in a mutation: an abort or a stack overflow
                        Some((case, what)) => {
                            let line = format!("ABORT {case} {what}: the process ended ({status}); stderr: {}", last.join(" | "));
                            println!("MUT {line}");
                            findings.lock().unwrap().push(line);
                            counts.lock().unwrap().0 += 1;
                            from = case + 1;
                        }
                        None if from > 0 && status.code() == Some(3) => {} // after a hang
                        None => {
                            findings.lock().unwrap().push(format!(
                                "WORKER {k}: ended outside a mutation ({status}); stderr: {}",
                                last.join(" | ")
                            ));
                            break;
                        }
                    }
                }
            });
        }
    });
    let findings = findings.into_inner().unwrap();
    let (ended, errs) = counts.into_inner().unwrap();
    println!(
        "{ended} of {total} cases in {:.1} s: {errs} with an error, {} panics, hangs or aborts",
        started.elapsed().as_secs_f64(),
        findings.len()
    );
    assert!(findings.is_empty(), "{} mutations did not return cleanly:\n{}", findings.len(), findings.join("\n"));
}
