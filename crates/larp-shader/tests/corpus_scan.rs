//! A whole-corpus scan (ignored test): every container of the corpus translated with `larp
//! corpus run --host nv`'s settings (the normal translation and, for pixel programs, the quad
//! mask variant), one line per container written to `LARP_SCAN_OUT`: hash, stage, then per
//! variant status, encoded length (as the shader cache encodes it), DXIL length and digest.
//!
//! With `LARP_SCAN_BASE=<an earlier scan's file>` the scan is set against that one: how many
//! containers translate to other bytes, new and fixed failures, and the DXIL bytes of all
//! translations before and after. With `LARP_SCAN_VALIDATE=1` too, every translation whose bytes
//! differ from the base's is checked with `dxil.dll`'s validator (`LARP_DXIL`, else the newest
//! Windows SDK's); with `LARP_SCAN_VALIDATE=all`, every translation is (no base needed), and
//! `LARP_SCAN_INVALID=<file>` gets one line per translation the validator rejects.
//!
//! Run (release, from the worktree):
//! `LARP_SCAN_OUT=<file> cargo test --release -p larp-shader --test corpus_scan -- --ignored --nocapture`.
//! The corpus is `LARP_CORPUS_DIR` (else the machine's folder); `LARP_SCAN_THREADS` threads (8).
//! Nothing of the corpus is printed but hashes.

mod support;

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_shader::emit::validator::Validator;
use larp_shader::{HwStage, emit};
use support::*;

/// One variant's outcome: status, encoded length, DXIL length, digest of the encoding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Variant {
    status: String,
    len: usize,
    dxil: usize,
    digest: String,
}

impl Variant {
    fn line(&self) -> String {
        format!("{}\t{}\t{}\t{}", self.status, self.len, self.dxil, self.digest)
    }

    fn parse(f: &[&str]) -> Variant {
        Variant {
            status: f[0].to_owned(),
            len: f[1].parse().unwrap_or(0),
            dxil: f[2].parse().unwrap_or(0),
            digest: f[3].to_owned(),
        }
    }

    fn ok(&self) -> bool {
        self.status == "ok"
    }
}

/// The bindings promoted out of tables (`LARP_PROMOTE_BINDINGS`) in the normal
/// translations, by stage: programs, views, UAVs, sampler tables, the most
/// root-signature DWORDs promoted in one program, the sum of them, and the most
/// a stage takes with them (as `pipeline::host` lays a stage out: user data,
/// two a root view but one for the lists' table, one a root UAV but two for the
/// host's own, two a table constant view, one a promoted table).
static PROMOTED: Mutex<Vec<(HwStage, [u32; 6])>> = Mutex::new(Vec::new());

/// Programs whose title names a sampler in a table (what `LARP_PROMOTE_SAMPLERS`
/// could promote), counted with the promotion statistics.
static SAMPLER_TABLES: AtomicUsize = AtomicUsize::new(0);

fn note_sampler_tables(bytes: &[u8]) {
    let Ok(c) = larp_shader::Container::parse(bytes) else { return };
    let Some(dxil) = c.part(larp_shader::FourCC::DXIL) else { return };
    let Ok(programs) = larp_shader::native_programs(dxil.data) else { return };
    let named = programs.iter().any(|p| {
        p.used.iter().any(|u| u.kind == larp_shader::ResourceType::Sampler && u.root == larp_shader::RootType::Table)
    });
    if named {
        SAMPLER_TABLES.fetch_add(1, Ordering::Relaxed);
    }
}

fn note_promoted(s: &emit::HostShader) {
    if !s.has_promotions() {
        return;
    }
    let p = &s.promoted;
    let srvs: u32 = s.root_srvs.iter().map(|&r| if r == emit::SLOT_TABLES { 1 } else { 2 }).sum();
    let uavs: u32 = s.root_uavs.iter().map(|&r| if r == emit::SLOT_FAULTS { 2 } else { 1 }).sum();
    let stage = s.user_data_dwords() + srvs + uavs + 2 * (s.root_cbvs.len() + s.table_cbvs.len()) as u32 + p.dwords();
    let mut all = PROMOTED.lock().unwrap();
    let at = match all.iter().position(|e| e.0 == s.stage) {
        Some(at) => at,
        None => {
            all.push((s.stage, [0; 6]));
            all.len() - 1
        }
    };
    let e = &mut all[at].1;
    e[0] += 1;
    e[1] += p.views.len() as u32;
    e[2] += p.uavs.len() as u32;
    e[3] += p.samplers.len() as u32;
    e[4] = e[4].max(p.dwords());
    e[5] = e[5].max(stage);
}

/// A translation: its outcome and its DXIL (for the validator).
fn translate(bytes: &[u8], quad: bool) -> (Variant, Option<Vec<u8>>) {
    let r = catching(|| if quad { emit::translate_quad_masked(bytes) } else { emit::translate(bytes) });
    match r {
        Ok(Ok(s)) => {
            if !quad {
                note_promoted(&s);
                if emit::promote_samplers() {
                    note_sampler_tables(bytes);
                }
            }
            let encoded = encode(&s);
            let v = Variant {
                status: "ok".into(),
                len: encoded.len(),
                dxil: s.dxil.len(),
                digest: blake3::hash(&encoded).to_hex()[..32].to_owned(),
            };
            (v, Some(s.dxil))
        }
        Ok(Err(e)) => {
            let status: String = format!("err:{e}").replace(['\t', '\n'], " ").chars().take(120).collect();
            (Variant { status, ..Variant::default() }, None)
        }
        Err(p) => {
            let status: String = format!("panic:{}", p.message).replace(['\t', '\n'], " ").chars().take(120).collect();
            (Variant { status, ..Variant::default() }, None)
        }
    }
}

fn read_base(path: &str) -> HashMap<String, (Variant, Variant)> {
    let text = std::fs::read_to_string(path).expect("LARP_SCAN_BASE readable");
    let mut out = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() == 10 {
            out.insert(f[0].to_owned(), (Variant::parse(&f[2..6]), Variant::parse(&f[6..10])));
        }
    }
    out
}

#[test]
#[ignore]
fn whole_corpus() {
    let Some(corpus) = corpus_dir() else {
        println!("skipped: no corpus");
        return;
    };
    let Ok(out_path) = std::env::var("LARP_SCAN_OUT") else {
        println!("skipped: no LARP_SCAN_OUT");
        return;
    };
    host_nv();
    let base = std::env::var("LARP_SCAN_BASE").ok().map(|p| read_base(&p));
    let validate_all = std::env::var("LARP_SCAN_VALIDATE").is_ok_and(|v| v.trim() == "all");
    let validate = validate_all || (base.is_some() && std::env::var("LARP_SCAN_VALIDATE").is_ok_and(|v| v.trim() == "1"));
    let empty = HashMap::new();
    let dll = validate.then(Validator::default_path).flatten();
    if validate {
        Validator::load(dll.as_deref()).expect("dxil.dll's validator");
    }
    let threads: usize = std::env::var("LARP_SCAN_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
    let switches = switches_set();
    println!("scan: switches set {switches:?}, shader_opt {:#x}", emit::shader_opt());
    let files = corpus_files(&corpus);
    let next = AtomicUsize::new(0);
    let lines = Mutex::new(Vec::with_capacity(files.len()));
    let invalid = Mutex::new(Vec::new());
    let checked = AtomicUsize::new(0);
    let started = std::time::Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut validator = validate.then(|| Validator::load(dll.as_deref()).ok()).flatten();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((hash, path, _)) = files.get(i) else { break };
                    let bytes = std::fs::read(path).unwrap_or_default();
                    let work = std::thread::Builder::new()
                        .stack_size(16 << 20)
                        .spawn({
                            let bytes = bytes.clone();
                            move || {
                                let stage = stage_of(&bytes);
                                let normal = translate(&bytes, false);
                                let quad = (stage == Some(HwStage::Ps)).then(|| translate(&bytes, true));
                                (stage, normal, quad)
                            }
                        })
                        .expect("spawn")
                        .join();
                    let Ok((stage, (n, n_dxil), quad)) = work else {
                        let v = Variant { status: "crash".into(), ..Variant::default() };
                        lines.lock().unwrap().push(format!("{hash}\t?\t{}\t{}", v.line(), Variant::default().line()));
                        continue;
                    };
                    let (q, q_dxil) = quad.unwrap_or_else(|| (Variant { status: "-".into(), ..Variant::default() }, None));
                    if let Some(v) = validator.as_mut() {
                        let base = if validate_all { &empty } else { base.as_ref().unwrap_or(&empty) };
                        let (bn, bq) = base.get(hash).cloned().unwrap_or_default();
                        for (name, now, was, dxil) in [("n", &n, &bn, n_dxil), ("q", &q, &bq, q_dxil)] {
                            if let Some(mut dxil) = dxil
                                && now.digest != was.digest
                            {
                                checked.fetch_add(1, Ordering::Relaxed);
                                if let Err(e) = v.validate(&mut dxil) {
                                    let first = e.lines().next().unwrap_or("").chars().take(200).collect::<String>();
                                    invalid.lock().unwrap().push(format!("{hash}.{name}: {first}"));
                                }
                            }
                        }
                    }
                    let stage = stage.map_or("?".to_owned(), |s| format!("{s:?}"));
                    lines.lock().unwrap().push(format!("{hash}\t{stage}\t{}\t{}", n.line(), q.line()));
                }
            });
        }
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    let mut f = std::fs::File::create(&out_path).expect("LARP_SCAN_OUT writable");
    for l in &lines {
        writeln!(f, "{l}").unwrap();
    }
    println!("scan: {} containers in {:.1} s, written to {out_path}", lines.len(), started.elapsed().as_secs_f64());
    let now: HashMap<String, (Variant, Variant)> = lines
        .iter()
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f[0].to_owned(), (Variant::parse(&f[2..6]), Variant::parse(&f[6..10])))
        })
        .collect();
    let failed = |m: &HashMap<String, (Variant, Variant)>| {
        m.values().map(|(n, q)| usize::from(!n.ok()) + usize::from(q.status != "-" && !q.ok())).sum::<usize>()
    };
    println!("scan: translations not made: {}", failed(&now));
    let invalid = invalid.into_inner().unwrap();
    if let Ok(p) = std::env::var("LARP_SCAN_INVALID") {
        let mut sorted = invalid.clone();
        sorted.sort();
        std::fs::write(&p, sorted.join("\n") + "\n").expect("LARP_SCAN_INVALID writable");
    }
    if validate_all {
        println!("validator: every translation checked, {} invalid", invalid.len());
    }
    if emit::promote_samplers() {
        println!("promoted: {} containers name a sampler in a table", SAMPLER_TABLES.load(Ordering::Relaxed));
    }
    let mut promoted = PROMOTED.lock().unwrap().clone();
    promoted.sort_by_key(|e| format!("{:?}", e.0));
    for (stage, [programs, views, uavs, samplers, most, stage_most]) in promoted {
        println!(
            "promoted ({stage:?}): {programs} programs; tables: {views} views, {uavs} UAVs, {samplers} sampler tables; \
             promoted DWORDs at most {most} in a program; the stage's root DWORDs with them at most {stage_most}"
        );
    }
    let Some(base) = base else { return };
    let (mut changed, mut changed_n, mut changed_q, mut new_fail, mut fixed) = (0, 0, 0, Vec::new(), 0);
    let (mut dxil_before, mut dxil_after, mut dxil_before_changed, mut dxil_after_changed) = (0usize, 0usize, 0usize, 0usize);
    for (hash, (n, q)) in &now {
        let Some((bn, bq)) = base.get(hash) else { continue };
        let mut any = false;
        for (name, now, was) in [("n", n, bn), ("q", q, bq)] {
            dxil_before += was.dxil;
            dxil_after += now.dxil;
            if now.digest != was.digest || now.status != was.status {
                any = true;
                if name == "n" { changed_n += 1 } else { changed_q += 1 }
                if now.ok() && was.ok() {
                    dxil_before_changed += was.dxil;
                    dxil_after_changed += now.dxil;
                }
            }
            if was.ok() && !now.ok() {
                new_fail.push(format!("{hash}.{name}: {}", now.status));
            }
            if !was.ok() && was.status != "-" && now.ok() {
                fixed += 1;
            }
        }
        changed += usize::from(any);
    }
    println!(
        "against base: {} of {} containers changed ({changed_n} normal, {changed_q} quad translations); \
         new failures {}, fixed {fixed}; translations not made before {}",
        changed,
        now.len(),
        new_fail.len(),
        failed(&base)
    );
    println!(
        "DXIL bytes: all {dxil_before} -> {dxil_after} ({:+}); of the changed {dxil_before_changed} -> {dxil_after_changed} ({:+})",
        dxil_after as i64 - dxil_before as i64,
        dxil_after_changed as i64 - dxil_before_changed as i64
    );
    for l in new_fail.iter().take(50) {
        println!("new failure: {l}");
    }
    if validate && !validate_all {
        println!("validator: {} changed translations checked, {} invalid", checked.load(Ordering::Relaxed), invalid.len());
        for l in invalid.iter().take(50) {
            println!("invalid: {l}");
        }
    }
}
