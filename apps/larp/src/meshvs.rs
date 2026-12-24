//! Mesh programs drawn as vertex shaders (`LARP_MESHVS`): the offline count.
//!
//! - `classes`: every mesh program of a folder of containers (as `larp corpus extract` writes
//!   them), classified by what its lanes share (`larp_shader::emit::mesh_lane_class`): one row
//!   a program in a tab-separated file.
//! - `join`: that file against the census files a bench run wrote (`LARP_PERF_CENSUS=1`,
//!   `census-<stop>.txt`): the mesh calls a frame by class, by rows with direct calls, and by
//!   the pass their programs' names tell.
//!
//! - `build`: every mesh program of such a folder translated in its vertex form
//!   (`larp_shader::emit::translate_vertex_form`): whether it builds or why not, its size
//!   against the mesh form's, the validator's word and, for a sample, a pipeline state on
//!   the software adapter.
//!
//! Nothing is drawn and no translation is kept. Containers and results are the title's: they
//! stay outside the repository.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use clap::Subcommand;
use larp_shader::emit;
use larp_shader::{Container, FourCC, HwStage};

use crate::corpus::HostKind;

#[derive(Subcommand)]
pub enum Op {
    /// Classify every mesh program in `containers` (`<hash>.cdxil` files) into `out`.
    Classes {
        containers: PathBuf,
        /// The tab-separated file to write: hash, name, class (A plain, B companion, C
        /// lane-guarded, - no vertex form, ? not translated), the class in words, the reason
        /// for - and ?, first-lane reads, those of a lane's own value, of those the ones under
        /// a lane's own branch, declared vertices and primitives, threads, console wave.
        #[arg(long)]
        out: PathBuf,
        /// Worker threads.
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// The host translated for.
        #[arg(long, value_enum, default_value_t = HostKind::Nv)]
        host: HostKind,
        /// Worker stack, in MiB.
        #[arg(long, default_value_t = 8)]
        stack_mb: usize,
        /// Only these programs: hashes (or their prefixes), comma separated.
        #[arg(long)]
        only: Option<String>,
    },
    /// Translate every mesh program in `containers` in its vertex form and write a
    /// tab-separated file `vertex-forms.tsv` into `out`: hash, name, class, `ok` or why
    /// there is none, DXIL bytes of the mesh form and of the vertex form, instructions of
    /// both, vertices a group, the validator's word, the pipeline's.
    Build {
        containers: PathBuf,
        /// The folder to write into.
        #[arg(long)]
        out: PathBuf,
        /// Worker threads.
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// The host translated for.
        #[arg(long, value_enum, default_value_t = HostKind::Nv)]
        host: HostKind,
        /// Worker stack, in MiB.
        #[arg(long, default_value_t = 8)]
        stack_mb: usize,
        /// Only these programs: hashes (or their prefixes), comma separated.
        #[arg(long)]
        only: Option<String>,
        /// Validate every vertex form with dxil.dll.
        #[arg(long)]
        validate: bool,
        /// Make a pipeline state of a sample of the vertex forms, with a stub pixel
        /// shader, on the software adapter (WARP; never the card).
        #[arg(long)]
        pipeline: bool,
        /// With `--pipeline`: one vertex form in so many, in hash order.
        #[arg(long, default_value_t = 16)]
        every: usize,
        /// The classes that get a vertex form: `a`, `ab` or `abc` (`LARP_MESHVS_CLASS`).
        #[arg(long, default_value = "ab")]
        classes: String,
        /// The wave of the companion pass: `console` or `host` (`LARP_MESHVS_FIRST`).
        #[arg(long, default_value = "console")]
        first: String,
        /// Vertices past the group's primitive count leave first (`LARP_MESHVS_EARLY`).
        #[arg(long)]
        early: bool,
        /// Loops left with nothing but their counting go (`LARP_MESHVS_TRIM`).
        #[arg(long)]
        trim: bool,
        /// The forms of indexed draws (`LARP_MESHVS_INDEXED`).
        #[arg(long)]
        indexed: bool,
    },
    /// The mesh calls of census files by the classes of a `classes` file.
    Join {
        classes: PathBuf,
        census: Vec<PathBuf>,
        /// A pass by parts of its programs' names, `name=Part+Part`; the first that matches
        /// a row takes it. Default: the G-buffer, shadow and depth pre-pass draws as the
        /// limit study's probes named them.
        #[arg(long)]
        part: Vec<String>,
    },
}

pub fn command(op: Op) -> Result<()> {
    match op {
        Op::Classes { containers, out, jobs, host, stack_mb, only } => {
            classes(&containers, &out, jobs.max(1), host, stack_mb.max(1) << 20, only.as_deref())
        }
        Op::Build { containers, out, jobs, host, stack_mb, only, validate, pipeline, every, classes, first, early, trim, indexed } => build(&Build {
            options: emit::VertexOptions {
                classes: match classes.as_str() {
                    "a" => emit::Classes::A,
                    "ab" => emit::Classes::Ab,
                    "abc" => emit::Classes::Abc,
                    other => anyhow::bail!("--classes {other}: a, ab or abc"),
                },
                first: match first.as_str() {
                    "console" => emit::FirstLane::Console,
                    "host" => emit::FirstLane::Host,
                    other => anyhow::bail!("--first {other}: console or host"),
                },
                early,
                trim,
                indexed,
            },
            containers: &containers,
            out: &out,
            jobs: jobs.max(1),
            host,
            stack: stack_mb.max(1) << 20,
            only: only.as_deref(),
            validate,
            pipeline,
            every: every.max(1),
        }),
        Op::Join { classes, census, part } => {
            let text = std::fs::read_to_string(&classes).with_context(|| classes.display().to_string())?;
            let known = parse_classes(&text);
            anyhow::ensure!(!known.is_empty(), "{} names no program", classes.display());
            let parts = if part.is_empty() { default_parts() } else { parse_parts(&part)? };
            for file in &census {
                let text = std::fs::read_to_string(file).with_context(|| file.display().to_string())?;
                let stop = file.parent().and_then(Path::file_name).map_or(String::new(), |d| format!("{}/", d.to_string_lossy()));
                print!("{}", join(&format!("{stop}{}", file.file_name().unwrap_or_default().to_string_lossy()), &known, &text, &parts));
            }
            Ok(())
        }
    }
}

/// The program name a container carries (`group:Name_hash`, ending in `_Wrapped`), without
/// its group; as the layer's probes and census name programs.
fn program_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let at = memchr::memmem::find(container, END)?;
    let start = container[..at]
        .iter()
        .rposition(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b':'))
        .map_or(0, |i| i + 1);
    let name = (at - start >= 4).then(|| std::str::from_utf8(&container[start..at]).ok()).flatten()?;
    Some(name.rsplit(':').next().unwrap_or(name))
}

/// Whether the program `translate` translates of a container is a mesh program.
fn is_mesh(container: &[u8]) -> bool {
    let Ok(c) = Container::parse(container) else { return false };
    let Some(dxil) = c.part(FourCC::DXIL) else { return false };
    larp_shader::native_programs(dxil.data).is_ok_and(|programs| {
        programs.into_iter().map(|p| p.stage).find(|s| matches!(s, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))
            == Some(HwStage::Ms)
    })
}

/// A program's row of the classes file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    hash: String,
    name: String,
    /// `A`, `B`, `C`, `-`, `?`.
    class: char,
    words: String,
    reason: String,
    /// First-lane reads: all, of a lane's own value, of those under a lane's own branch.
    reads: [u32; 3],
    /// Of the reads of a lane's own value outside such a branch, those in a loop (the last
    /// column: files written before it existed read as zero).
    loop_reads: u32,
    /// Declared vertices and primitives, threads, console wave.
    sizes: [u32; 4],
}

const HEADER: &str = "hash\tname\tclass\twords\treason\tfirst_lane_reads\tlane_reads\tguarded_lane_reads\tmax_vertices\tmax_primitives\tthreads\twave\tloop_lane_reads";

impl Row {
    fn of(hash: &str, container: &[u8]) -> Row {
        let name = program_name(container).unwrap_or("?").to_owned();
        let made = std::panic::catch_unwind(|| emit::mesh_lane_class(container));
        let (class, words, reason, reads, sizes, loop_reads) = match made {
            Ok(Ok((class, n))) => (
                class.letter(),
                class.word().to_owned(),
                class.reason().to_owned(),
                [n.reads, n.lane_reads, n.guarded_reads],
                [n.max_vertices, n.max_primitives, n.threads, n.wave],
                n.loop_reads,
            ),
            Ok(Err(e)) => ('?', "not translated".to_owned(), e.to_string(), [0; 3], [0; 4], 0),
            Err(_) => ('?', "not translated".to_owned(), "a panic".to_owned(), [0; 3], [0; 4], 0),
        };
        Row { hash: hash.to_owned(), name, class, words, reason: reason.replace(['\t', '\n', '\r'], " "), reads, sizes, loop_reads }
    }

    fn line(&self) -> String {
        let [r, l, g] = self.reads;
        let [v, p, t, w] = self.sizes;
        format!("{}\t{}\t{}\t{}\t{}\t{r}\t{l}\t{g}\t{v}\t{p}\t{t}\t{w}\t{}", self.hash, self.name, self.class, self.words, self.reason, self.loop_reads)
    }
}

/// The settings the layer takes from the host before it translates (as `corpus run`).
fn host_settings(host: HostKind) {
    match host {
        HostKind::Nv => {
            emit::set_host_max_wave(32);
            emit::set_host_nvidia(true);
            larp_hle::translate_as_host(1_000_000 - 1);
        }
        HostKind::Amd => {
            emit::set_host_max_wave(64);
            larp_hle::translate_as_host((1 << 21) - 1);
        }
        HostKind::None => {}
    }
}

/// The containers of a folder (`<hash>.cdxil`), in hash order; with `only`, those whose hash
/// begins with one of its comma-separated parts.
fn containers_of(containers: &Path, only: Option<&str>) -> Result<Vec<(String, PathBuf)>> {
    let only: Option<Vec<String>> = only.map(|s| s.split(',').map(|x| x.trim().to_lowercase()).collect());
    let mut todo: Vec<(String, PathBuf)> = Vec::new();
    for e in std::fs::read_dir(containers).with_context(|| containers.display().to_string())? {
        let p = e?.path();
        if p.extension().is_none_or(|x| x != "cdxil") {
            continue;
        }
        let Some(hash) = p.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
        if only.as_ref().is_some_and(|only| !only.iter().any(|o| hash.starts_with(o.as_str()))) {
            continue;
        }
        todo.push((hash, p));
    }
    todo.sort();
    Ok(todo)
}

fn classes(containers: &Path, out: &Path, jobs: usize, host: HostKind, stack: usize, only: Option<&str>) -> Result<()> {
    host_settings(host);
    let todo = containers_of(containers, only)?;
    println!("{} containers on {jobs} threads", todo.len());
    // (a panic in a translation is that program's row, said once here)
    std::panic::set_hook(Box::new(|_| {}));
    let next = AtomicUsize::new(0);
    let rows: Mutex<Vec<Row>> = Mutex::new(Vec::new());
    std::thread::scope(|s| -> Result<()> {
        let mut workers = Vec::new();
        for _ in 0..jobs {
            workers.push(std::thread::Builder::new().stack_size(stack).spawn_scoped(s, || {
                while let Some((hash, path)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let Ok(bytes) = std::fs::read(path) else { continue };
                    if !is_mesh(&bytes) {
                        continue;
                    }
                    let row = Row::of(hash, &bytes);
                    rows.lock().unwrap_or_else(|e| e.into_inner()).push(row);
                }
            })?);
        }
        for w in workers {
            let _ = w.join();
        }
        Ok(())
    })?;
    let mut rows = rows.into_inner().unwrap_or_else(|e| e.into_inner());
    rows.sort_by(|a, b| a.hash.cmp(&b.hash));
    let mut text = format!("{HEADER}\n");
    for r in &rows {
        text.push_str(&r.line());
        text.push('\n');
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    std::fs::write(out, text).with_context(|| out.display().to_string())?;
    print!("{}", summary(&rows));
    Ok(())
}

/// `larp meshvs build`'s arguments.
struct Build<'a> {
    options: emit::VertexOptions,
    containers: &'a Path,
    out: &'a Path,
    jobs: usize,
    host: HostKind,
    stack: usize,
    only: Option<&'a str>,
    validate: bool,
    pipeline: bool,
    every: usize,
}

/// A program's row of the vertex forms file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Built {
    hash: String,
    name: String,
    /// `A`, `B`, `C`, `-`, `?` (the mesh form does not translate).
    class: char,
    /// `ok`, or why there is no vertex form.
    status: String,
    /// DXIL bytes and instructions of the mesh form, then of the vertex form (0: none).
    bytes: [usize; 2],
    insts: [u64; 2],
    /// Vertices a group.
    vertices: u32,
    /// `valid`, `invalid:<the first error>`, or `-` (not asked, or no vertex form).
    valid: String,
    /// `ok`, `failed:<why>`, or `-` (not in the sample, or no vertex form).
    pipeline: String,
}

const BUILT_HEADER: &str =
    "hash\tname\tclass\tstatus\tmesh_bytes\tvertex_bytes\tmesh_insts\tvertex_insts\tvertices\tvalid\tpipeline";

/// The instructions of the module this thread finished last (`emit::take_stats`).
fn finished_insts() -> u64 {
    emit::take_stats()
        .and_then(|s| s.split(' ').find_map(|w| w.strip_prefix("insts=")?.parse().ok()))
        .unwrap_or(0)
}

fn one_line(text: &str, most: usize) -> String {
    text.replace(['\t', '\n', '\r'], " ").chars().take(most).collect()
}

impl Built {
    /// The mesh form and the vertex form of `container`, the second checked as asked:
    /// by `validator`, and as a pipeline state on `host`.
    fn of(
        hash: &str,
        container: &[u8],
        validator: Option<&mut emit::validator::Validator>,
        host: Option<&emit::host::Host>,
        options: emit::VertexOptions,
    ) -> Built {
        let name = program_name(container).unwrap_or("?").to_owned();
        let mut row = Built {
            hash: hash.to_owned(),
            name,
            class: '?',
            status: String::new(),
            bytes: [0; 2],
            insts: [0; 2],
            vertices: 0,
            valid: "-".into(),
            pipeline: "-".into(),
        };
        emit::take_stats();
        match std::panic::catch_unwind(|| emit::translate(container)) {
            Ok(Ok(mesh)) => {
                row.bytes[0] = mesh.dxil.len();
                row.insts[0] = finished_insts();
            }
            Ok(Err(e)) => {
                row.status = one_line(&format!("the mesh form: {e}"), 200);
                return row;
            }
            Err(_) => {
                row.status = "the mesh form: a panic".into();
                return row;
            }
        }
        row.class = match std::panic::catch_unwind(|| emit::mesh_lane_class(container)) {
            Ok(Ok((class, _))) => class.letter(),
            _ => '?',
        };
        emit::take_stats();
        let mut form = match std::panic::catch_unwind(|| emit::translate_vertex_form(container, options)) {
            Ok(Ok(form)) => form,
            Ok(Err(e)) => {
                row.status = one_line(&e.to_string(), 200);
                return row;
            }
            Err(_) => {
                row.status = "a panic".into();
                return row;
            }
        };
        row.status = "ok".into();
        // For reading a form (`dxc -dumpbin`): the folder of `LARP_MESHVS_DUMP`.
        if let Some(dir) = std::env::var_os("LARP_MESHVS_DUMP") {
            let _ = std::fs::write(Path::new(&dir).join(format!("{hash}.vs.dxil")), &form.shader.dxil);
        }
        row.bytes[1] = form.shader.dxil.len();
        row.insts[1] = finished_insts();
        row.vertices = form.vertices;
        if let Some(v) = validator {
            row.valid = match v.validate(&mut form.shader.dxil) {
                Ok(()) => "valid".into(),
                Err(text) => {
                    let first = text.lines().find(|l| l.contains("error")).unwrap_or(text.lines().next().unwrap_or(""));
                    format!("invalid:{}", one_line(first, 200))
                }
            };
        }
        if let Some(h) = host {
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h.pipeline(&form.shader, &emit::host::stub_ps()).map(drop)));
            row.pipeline = match made {
                Ok(Ok(())) => "ok".into(),
                Ok(Err(e)) => format!("failed:{}", one_line(&e, 200)),
                Err(_) => "failed:a panic".into(),
            };
        }
        row
    }

    fn line(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.hash,
            self.name,
            self.class,
            self.status,
            self.bytes[0],
            self.bytes[1],
            self.insts[0],
            self.insts[1],
            self.vertices,
            self.valid,
            self.pipeline
        )
    }
}

fn build(a: &Build) -> Result<()> {
    host_settings(a.host);
    emit::set_stats(true);
    let todo = containers_of(a.containers, a.only)?;
    let validate_dll = a.validate.then(emit::validator::Validator::default_path).flatten();
    if a.validate {
        emit::validator::Validator::load(validate_dll.as_deref()).map_err(anyhow::Error::msg)?;
    }
    if a.pipeline {
        // The software adapter, whatever the environment says: these pipelines are never
        // the card's.
        // SAFETY: no other thread runs yet.
        unsafe { std::env::set_var("LARP_WARP", "1") };
        emit::host::Host::new().map_err(anyhow::Error::msg).context("the software adapter")?;
    }
    println!(
        "{} containers on {} threads, validate={} pipeline={} (one in {})",
        todo.len(),
        a.jobs,
        a.validate,
        a.pipeline,
        a.every
    );
    // (a panic in a translation is that program's row, said once here)
    std::panic::set_hook(Box::new(|_| {}));
    let next = AtomicUsize::new(0);
    let forms = AtomicUsize::new(0);
    let rows: Mutex<Vec<Built>> = Mutex::new(Vec::new());
    std::thread::scope(|s| -> Result<()> {
        let mut workers = Vec::new();
        for _ in 0..a.jobs {
            workers.push(std::thread::Builder::new().stack_size(a.stack).spawn_scoped(s, || {
                let mut validator = a.validate.then(|| emit::validator::Validator::load(validate_dll.as_deref()).ok()).flatten();
                let host = a.pipeline.then(|| emit::host::Host::new().ok()).flatten();
                while let Some((hash, path)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let Ok(bytes) = std::fs::read(path) else { continue };
                    if !is_mesh(&bytes) {
                        continue;
                    }
                    // (the sample: by the hash's own bits, so the same programs whatever the
                    // threads and the order)
                    let sampled = u64::from_str_radix(&hash[..hash.len().min(8)], 16).is_ok_and(|n| n % a.every as u64 == 0);
                    let row = Built::of(hash, &bytes, validator.as_mut(), host.as_ref().filter(|_| sampled), a.options);
                    if row.status == "ok" {
                        forms.fetch_add(1, Ordering::Relaxed);
                    }
                    rows.lock().unwrap_or_else(|e| e.into_inner()).push(row);
                }
            })?);
        }
        for w in workers {
            let _ = w.join();
        }
        Ok(())
    })?;
    let mut rows = rows.into_inner().unwrap_or_else(|e| e.into_inner());
    rows.sort_by(|x, y| x.hash.cmp(&y.hash));
    let mut text = format!("{BUILT_HEADER}\n");
    for r in &rows {
        text.push_str(&r.line());
        text.push('\n');
    }
    std::fs::create_dir_all(a.out).ok();
    let file = a.out.join("vertex-forms.tsv");
    std::fs::write(&file, text).with_context(|| file.display().to_string())?;
    print!("{}", built_summary(&rows));
    Ok(())
}

/// The vertex forms file summed up: by class how many build, the reasons of the others,
/// sizes of the forms that build against their mesh forms, the validator's and the
/// pipelines' words.
fn built_summary(rows: &[Built]) -> String {
    let mut text = format!("{} mesh programs\n", rows.len());
    let mut by: BTreeMap<char, [usize; 2]> = BTreeMap::new();
    let mut why: BTreeMap<(char, &str), usize> = BTreeMap::new();
    for r in rows {
        let ok = r.status == "ok";
        by.entry(r.class).or_default()[usize::from(!ok)] += 1;
        if !ok {
            *why.entry((r.class, r.status.as_str())).or_default() += 1;
        }
    }
    for (class, [ok, not]) in &by {
        text.push_str(&format!("  class {class}: {ok} vertex forms, {not} none\n"));
    }
    for ((class, reason), n) in &why {
        text.push_str(&format!("    {class} {n}: {reason}\n"));
    }
    let ok: Vec<&Built> = rows.iter().filter(|r| r.status == "ok").collect();
    if !ok.is_empty() {
        let sum = |f: &dyn Fn(&Built) -> u64| ok.iter().map(|r| f(r)).sum::<u64>();
        let (mb, vb) = (sum(&|r| r.bytes[0] as u64), sum(&|r| r.bytes[1] as u64));
        let (mi, vi) = (sum(&|r| r.insts[0]), sum(&|r| r.insts[1]));
        let ratio = |a: u64, b: u64| if b > 0 { a as f64 / b as f64 } else { 0.0 };
        text.push_str(&format!(
            "  the {} vertex forms: DXIL {:.1} MB against {:.1} MB of their mesh forms (x{:.2}); instructions {} against {} (x{:.2})\n",
            ok.len(),
            vb as f64 / 1e6,
            mb as f64 / 1e6,
            ratio(vb, mb),
            vi,
            mi,
            ratio(vi, mi)
        ));
        let mut ratios: Vec<f64> = ok.iter().filter(|r| r.insts[0] > 0).map(|r| r.insts[1] as f64 / r.insts[0] as f64).collect();
        ratios.sort_by(f64::total_cmp);
        if !ratios.is_empty() {
            let at = |p: f64| ratios[((ratios.len() - 1) as f64 * p).round() as usize];
            text.push_str(&format!(
                "  instructions, vertex form over mesh form, by program: least x{:.2}, median x{:.2}, 90 % under x{:.2}, most x{:.2}\n",
                at(0.0),
                at(0.5),
                at(0.9),
                at(1.0)
            ));
        }
        let mut vertices: BTreeMap<u32, usize> = BTreeMap::new();
        for r in &ok {
            *vertices.entry(r.vertices).or_default() += 1;
        }
        let list: Vec<String> = vertices.iter().map(|(v, n)| format!("{v} ({n})")).collect();
        text.push_str(&format!("  vertices a group: {}\n", list.join(", ")));
    }
    let count = |f: &dyn Fn(&Built) -> bool| rows.iter().filter(|r| f(r)).count();
    let (valid, invalid) = (count(&|r| r.valid == "valid"), count(&|r| r.valid.starts_with("invalid")));
    if valid + invalid > 0 {
        text.push_str(&format!("  validator: {valid} valid, {invalid} invalid\n"));
        let mut errors: BTreeMap<&str, usize> = BTreeMap::new();
        for r in rows.iter().filter(|r| r.valid.starts_with("invalid")) {
            *errors.entry(r.valid.as_str()).or_default() += 1;
        }
        for (e, n) in &errors {
            text.push_str(&format!("    {n}: {e}\n"));
        }
    }
    let (made, failed) = (count(&|r| r.pipeline == "ok"), count(&|r| r.pipeline.starts_with("failed")));
    if made + failed > 0 {
        text.push_str(&format!("  pipelines on the software adapter: {made} made, {failed} failed\n"));
        let mut errors: BTreeMap<&str, usize> = BTreeMap::new();
        for r in rows.iter().filter(|r| r.pipeline.starts_with("failed")) {
            *errors.entry(r.pipeline.as_str()).or_default() += 1;
        }
        for (e, n) in &errors {
            text.push_str(&format!("    {n}: {e}\n"));
        }
    }
    text
}

/// The classes file summed up: programs by class, and the reasons of those without one.
fn summary(rows: &[Row]) -> String {
    let mut by: BTreeMap<char, usize> = BTreeMap::new();
    let mut why: BTreeMap<(char, &str), usize> = BTreeMap::new();
    for r in rows {
        *by.entry(r.class).or_default() += 1;
        if !r.reason.is_empty() {
            *why.entry((r.class, r.reason.as_str())).or_default() += 1;
        }
    }
    let mut text = format!("{} mesh programs:", rows.len());
    for (class, n) in &by {
        text.push_str(&format!(" {class} {n}"));
    }
    text.push('\n');
    let reads: [u64; 3] = std::array::from_fn(|i| rows.iter().map(|r| u64::from(r.reads[i])).sum());
    text.push_str(&format!(
        "first-lane reads {}, of a lane's own value {}, of those under a lane's own branch {}\n",
        reads[0], reads[1], reads[2]
    ));
    let looped = || rows.iter().filter(|r| r.class == 'B' && r.loop_reads > 0);
    text.push_str(&format!(
        "companion programs with such a read in a loop {} ({} reads): no companion pass can stand for those\n",
        looped().count(),
        looped().map(|r| u64::from(r.loop_reads)).sum::<u64>()
    ));
    for ((class, reason), n) in &why {
        text.push_str(&format!("  {class} {n}: {reason}\n"));
    }
    text
}

/// A classes file's programs by hash: (class, name). The header and malformed lines are
/// left out. Also reads the design study's first table (`hash class ... name`, the class a
/// word group starting with `A`, `B`, `C` or `no`).
fn parse_classes(text: &str) -> HashMap<String, (char, String)> {
    let mut known = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 3 || f[0].len() != 16 || !f[0].bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        // (ours: hash, name, class; the study's: hash, class in words, ..., name last)
        let (class, name) = if matches!(f[2], "A" | "B" | "C" | "-" | "?") { (f[2], f[1]) } else { (f[1], f[f.len() - 1]) };
        let class = match class.chars().next() {
            Some(c @ ('A' | 'B' | 'C' | '-' | '?')) => c,
            Some('n') => '-',
            _ => continue,
        };
        known.insert(f[0].to_lowercase(), (class, name.to_owned()));
    }
    known
}

/// Passes by the parts of names that tell them, in the order asked.
type Parts = Vec<(String, Vec<String>)>;

fn default_parts() -> Parts {
    let part = |name: &str, terms: &[&str]| (name.to_owned(), terms.iter().map(|t| t.to_string()).collect());
    vec![
        part("g-buffer", &["Deferred"]),
        part("shadows", &["Cascade", "Shadow"]),
        part("pre-pass", &["LinearDepth", "PositionOnly", "MS_VS_Depth", "AlphaPrepass"]),
    ]
}

fn parse_parts(args: &[String]) -> Result<Parts> {
    args.iter()
        .map(|a| {
            let (name, terms) = a.split_once('=').with_context(|| format!("--part {a}: name=Part+Part"))?;
            Ok((name.to_owned(), terms.split('+').filter(|t| !t.is_empty()).map(str::to_owned).collect()))
        })
        .collect()
}

/// A census file's mesh rows: (calls a frame, work a frame, the mesh program's hash, names).
/// The census (`larp-gpu` `perfprobe::census_dump`) writes `kind\tcalls\twork\tnames`, the
/// names `Name[hash]` of each program, the first stage first.
fn mesh_rows(census: &str) -> Vec<(f64, f64, String, &str)> {
    census
        .lines()
        .filter_map(|line| {
            let mut f = line.split('\t');
            if f.next()? != "mesh" {
                return None;
            }
            let (calls, work, names) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?, f.next()?);
            let first = names.split(' ').next()?;
            let hash = first.rsplit_once('[')?.1.strip_suffix(']')?;
            Some((calls, work, hash.to_lowercase(), names))
        })
        .collect()
}

/// `census`'s mesh calls a frame by class: all, in rows with direct calls (the census
/// counts groups only for those), by pass; with the pipelines and programs of each class.
/// Programs the classes file does not name are class `u` (unknown).
fn join(label: &str, known: &HashMap<String, (char, String)>, census: &str, parts: &Parts) -> String {
    #[derive(Default)]
    struct Sum {
        calls: f64,
        direct_rows: f64,
        groups: f64,
        pipelines: usize,
        programs: BTreeSet<String>,
        by_part: Vec<f64>,
    }
    let rows = mesh_rows(census);
    let mut sums: BTreeMap<char, Sum> = BTreeMap::new();
    let mut part_totals = vec![0.0; parts.len() + 1];
    for (calls, work, hash, names) in &rows {
        let class = known.get(hash).map_or('u', |k| k.0);
        let s = sums.entry(class).or_default();
        s.by_part.resize(parts.len() + 1, 0.0);
        s.calls += calls;
        s.pipelines += 1;
        s.programs.insert(hash.clone());
        if *work > 0.0 {
            s.direct_rows += calls;
            s.groups += work;
        }
        let part = parts.iter().position(|(_, terms)| terms.iter().any(|t| names.contains(t.as_str()))).unwrap_or(parts.len());
        s.by_part[part] += calls;
        part_totals[part] += calls;
    }
    let total: f64 = sums.values().map(|s| s.calls).sum();
    let share = |x: f64, of: f64| if of > 0.0 { 100.0 * x / of } else { 0.0 };
    let mut text = format!("{label}: {total:.0} mesh calls a frame, {} pipelines\n", rows.len());
    text.push_str("  class      calls      %  pipelines programs  in rows with direct calls (groups)");
    for (name, _) in parts {
        text.push_str(&format!("  {name:>9}      %"));
    }
    text.push_str("      other      %\n");
    for (class, s) in &sums {
        text.push_str(&format!(
            "  {class}     {:9.1}  {:5.1}  {:9} {:8}  {:9.1} ({:.1})",
            s.calls,
            share(s.calls, total),
            s.pipelines,
            s.programs.len(),
            s.direct_rows,
            s.groups
        ));
        for (i, x) in s.by_part.iter().enumerate() {
            text.push_str(&format!("  {x:9.1}  {:5.1}", share(*x, part_totals[i])));
        }
        text.push('\n');
    }
    text.push_str(&format!("  all   {total:9.1}                                                                "));
    for x in &part_totals {
        text.push_str(&format!("  {x:9.1}       "));
    }
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLASSES: &str = "hash\tname\tclass\twords\treason\tfirst_lane_reads\tlane_reads\tguarded_lane_reads\tmax_vertices\tmax_primitives\tthreads\twave\tloop_lane_reads\n\
        00000000000000a1\tMS_VS_TransformD_1\tA\tplain\t\t3\t0\t0\t128\t128\t128\t64\t0\n\
        00000000000000b2\tMS_VS_TransformD_2\tB\tcompanion\t\t7\t2\t0\t128\t128\t128\t64\t1\n\
        00000000000000c3\tMSNC_VS_LinearDepthSkin_3\tC\tlane-guarded\t\t5\t2\t2\t128\t128\t128\t64\t0\n\
        00000000000000d4\tMST_DS_Terrain_4\t-\tno\ta quad read\t0\t0\t0\t0\t0\t0\t0\t0\n\
        not a row\n";

    const CENSUS: &str = "# census street.base: host calls a frame over 420 frames; 9 pipelines drawn\n\
        # mesh: 5 pipelines, 100.0 calls a frame\n\
        mesh\t40.00\t0.0\tMS_VS_TransformD_2[00000000000000b2] PS_DeferredTextured_x[1111111111111111]\n\
        compute\t450.92\t451.9\tCS_Something[e30970f1727063fd]\n\
        mesh\t25.00\t100.0\tMS_VS_TransformD_1[00000000000000a1] PS_DeferredTextured_x[1111111111111111]\n\
        mesh\t20.00\t0.0\tMSNC_VS_LinearDepthSkin_3[00000000000000c3] PS_LinearDepth_y[2222222222222222]\n\
        draw\t373.11\t0.0\tVS_OctaWind[b3ba0ef9ee352720] PS_Octa[7115e46a79c78f98]\n\
        mesh\t10.00\t0.0\tMS_VS_CascadeShadows_draw_9[00000000000000e5] PS_Null[3333333333333333]\n\
        mesh\t5.00\t0.0\tMS_VS_TransformD_1[00000000000000a1] PS_Glass_z[4444444444444444]\n";

    fn built(hash: &str, class: char, status: &str, bytes: [usize; 2], insts: [u64; 2], valid: &str, pipeline: &str) -> Built {
        Built {
            hash: hash.into(),
            name: "MS_VS_X".into(),
            class,
            status: status.into(),
            bytes,
            insts,
            vertices: if status == "ok" { 384 } else { 0 },
            valid: valid.into(),
            pipeline: pipeline.into(),
        }
    }

    #[test]
    fn a_vertex_form_row_has_the_header_s_columns() {
        let row = built("00000000000000a1", 'A', "ok", [1000, 1200], [100, 130], "valid", "ok");
        let line = row.line();
        assert_eq!(line.split('\t').count(), BUILT_HEADER.split('\t').count());
        assert_eq!(line, "00000000000000a1\tMS_VS_X\tA\tok\t1000\t1200\t100\t130\t384\tvalid\tok");
        assert_eq!(one_line("a\tb\nc", 4), "a b ");
    }

    #[test]
    fn the_vertex_forms_are_summed_by_class_and_reason() {
        let rows = [
            built("a1", 'A', "ok", [1000, 1200], [100, 130], "valid", "ok"),
            built("a2", 'A', "ok", [1000, 1000], [100, 110], "invalid:error: x", "-"),
            built("a3", 'A', "a vertex form with a barrier", [1000, 0], [100, 0], "-", "-"),
            built("b1", 'B', "no companion yet", [500, 0], [50, 0], "-", "-"),
            built("c1", '?', "the mesh form: refused", [0, 0], [0, 0], "-", "failed:why"),
        ];
        let text = built_summary(&rows);
        assert!(text.starts_with("5 mesh programs\n"), "{text}");
        assert!(text.contains("  class A: 2 vertex forms, 1 none\n"), "{text}");
        assert!(text.contains("  class B: 0 vertex forms, 1 none\n"), "{text}");
        assert!(text.contains("    A 1: a vertex form with a barrier\n"), "{text}");
        assert!(text.contains("    ? 1: the mesh form: refused\n"), "{text}");
        // sizes of the forms that build alone: 2200 bytes against 2000, 240 instructions against 200
        assert!(text.contains("(x1.10); instructions 240 against 200 (x1.20)"), "{text}");
        assert!(text.contains("least x1.10, median x1.30"), "{text}");
        assert!(text.contains("  vertices a group: 384 (2)\n"), "{text}");
        assert!(text.contains("  validator: 1 valid, 1 invalid\n    1: invalid:error: x\n"), "{text}");
        assert!(text.contains("  pipelines on the software adapter: 1 made, 1 failed\n    1: failed:why\n"), "{text}");
    }

    #[test]
    fn a_classes_file_is_read_back() {
        let known = parse_classes(CLASSES);
        assert_eq!(known.len(), 4);
        assert_eq!(known["00000000000000a1"], ('A', "MS_VS_TransformD_1".to_owned()));
        assert_eq!(known["00000000000000d4"].0, '-');
        // The design study's table: hash, class in words, counts, name.
        let study = "hash\tclass\tfirst_lane_reads\tlane_varying_operands\tof_those_under_lane_varying_control\tname\n\
            00a5896a6ac7b7c7\tA plain\t3\t0\t0\tMS_VS_CascadeShadows_draw_65459485\n\
            03ffbde4886f14eb\tB companion\t7\t2\t0\tMS_VS_X\n\
            093c64546c55554e\tC lane-guarded\t5\t2\t2\tMS_VS_Y\n\
            0000000000000001\tno:quadReadLaneAt\t0\t0\t0\tMST_DS_Z\n";
        let known = parse_classes(study);
        assert_eq!(known["00a5896a6ac7b7c7"], ('A', "MS_VS_CascadeShadows_draw_65459485".to_owned()));
        assert_eq!(known["03ffbde4886f14eb"].0, 'B');
        assert_eq!(known["093c64546c55554e"].0, 'C');
        assert_eq!(known["0000000000000001"].0, '-');
    }

    #[test]
    fn a_row_is_written_as_it_is_read() {
        let row = Row {
            hash: "00000000000000b2".into(),
            name: "MS_VS_TransformD_2".into(),
            class: 'B',
            words: "companion".into(),
            reason: String::new(),
            reads: [7, 2, 0],
            sizes: [128, 128, 128, 64],
            loop_reads: 1,
        };
        assert_eq!(row.line(), CLASSES.lines().nth(2).unwrap());
        assert_eq!(HEADER, CLASSES.lines().next().unwrap());
        let s = summary(&[row.clone(), Row { class: '-', reason: "a quad read".into(), ..row }]);
        assert_eq!(
            s,
            "2 mesh programs: - 1 B 1\nfirst-lane reads 14, of a lane's own value 4, of those under a lane's own branch 0\n\
             companion programs with such a read in a loop 1 (1 reads): no companion pass can stand for those\n  - 1: a quad read\n"
        );
    }

    #[test]
    fn the_census_rows_of_the_mesh_kind_are_taken() {
        let rows = mesh_rows(CENSUS);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].0, 40.0);
        assert_eq!(rows[1], (25.0, 100.0, "00000000000000a1".to_owned(), "MS_VS_TransformD_1[00000000000000a1] PS_DeferredTextured_x[1111111111111111]"));
    }

    #[test]
    fn the_join_sums_calls_by_class_and_pass() {
        let text = join("run/census-street.base.txt", &parse_classes(CLASSES), CENSUS, &default_parts());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "run/census-street.base.txt: 100 mesh calls a frame, 5 pipelines");
        let cells = |line: &str| line.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        // class, calls, %, pipelines, programs, calls in rows with direct calls, (groups),
        // then per pass calls and the class's share of the pass: g-buffer, shadows, pre-pass, other
        assert_eq!(cells(lines[2]), ["A", "30.0", "30.0", "2", "1", "25.0", "(100.0)", "25.0", "38.5", "0.0", "0.0", "0.0", "0.0", "5.0", "100.0"]);
        assert_eq!(cells(lines[3]), ["B", "40.0", "40.0", "1", "1", "0.0", "(0.0)", "40.0", "61.5", "0.0", "0.0", "0.0", "0.0", "0.0", "0.0"]);
        assert_eq!(cells(lines[4]), ["C", "20.0", "20.0", "1", "1", "0.0", "(0.0)", "0.0", "0.0", "0.0", "0.0", "20.0", "100.0", "0.0", "0.0"]);
        // A program the classes file does not name.
        assert_eq!(cells(lines[5]), ["u", "10.0", "10.0", "1", "1", "0.0", "(0.0)", "0.0", "0.0", "10.0", "100.0", "0.0", "0.0", "0.0", "0.0"]);
        assert_eq!(cells(lines[6]), ["all", "100.0", "65.0", "10.0", "20.0", "5.0"]);
        assert_eq!(lines.len(), 7);
    }

    #[test]
    fn passes_are_read_from_their_arguments() {
        let parts = parse_parts(&["g=Deferred".to_owned(), "depth=LinearDepth+PositionOnly".to_owned()]).unwrap();
        assert_eq!(parts[1], ("depth".to_owned(), vec!["LinearDepth".to_owned(), "PositionOnly".to_owned()]));
        assert!(parse_parts(&["nothing".to_owned()]).is_err());
    }

    #[test]
    fn names_are_read_from_the_container() {
        let mut c = b"\x00\x01junk\x00world:MS_VS_TransformD_8f670aab_Wrapped\x00".to_vec();
        assert_eq!(program_name(&c), Some("MS_VS_TransformD_8f670aab"));
        c.truncate(8);
        assert_eq!(program_name(&c), None);
        assert!(!is_mesh(&c));
    }
}
