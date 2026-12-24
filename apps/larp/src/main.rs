//! `larp`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

/// `println!` and `eprintln!` for this crate that drop a line they cannot
/// write: the standard ones panic when the write fails (a closed pipe, a
/// full disk: "os error 112"), and most lines are said from hooks the title
/// calls, which cannot unwind, so that panic ended the game. Defined before
/// the modules, so every one of them says its lines through these. (Tests
/// keep the standard ones, whose lines the test harness captures.) Port of
/// larpcity larp e59310e2 (#2755), GPL-3.0, written over `writeln!` here.
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! println {
    ($($line:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stdout().lock(), $($line)*);
    }};
}
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($line:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr().lock(), $($line)*);
    }};
}

mod agility;
mod audiodry;
mod autoset;
mod bench;
mod builds;
mod census;
mod compile;
mod copyback;
mod corpus;
mod cpu_guard;
mod earlyflip;
mod first_person_fov;
mod drawbuild_count;
mod gamecode;
mod heap_events;
mod history;
mod hooks;
mod inspect;
mod jobpool;
mod menyoo;
mod meshvs;
mod mips;
mod mods;
mod once;
mod pc_icons;
mod pcscan;
mod pcsetup;
mod pieces;
#[cfg(larp_pgo_dump)]
mod pgo;
mod play;
mod poolfix;
mod prepare;
mod run;
mod sessions;
mod shader;
mod shader_diff;
mod subrender;
mod table_locks;
mod title_code;
mod constantheap;
mod gi_lower;
mod palmguards;
mod rain;
mod recguard;
mod titleguards;
mod summary;
mod translate;
mod ultrawide;
mod ui;
mod ui_logic;
mod weather;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

/// The replacement shaders this build compiled (`build.rs`), carried in the program: what
/// the layer uses unless `LARP_SHADER_REPLACE` names a folder (`larp_gpu::shader_replace`).
/// Empty for a tree without `shaders/replace`.
static SHADER_REPLACE: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/shader_replace_embedded.rs"));

/// The leaf variants of the sun shadow programs this build compiled (`build.rs`), used only with
/// `LARP_SUN_LEAF_ALPHA=1` (`larp_gpu::shader_replace`). Empty for a tree without `shaders/replace`.
static SHADER_REPLACE_LEAF: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/shader_replace_leaf_embedded.rs"));

#[derive(Parser)]
#[command(
    name = "mangrove",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    /// No command (a double-click): `play`.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Shows the launcher window for a test: PLAY closes it, nothing is started.
    #[command(hide = true)]
    LauncherWindow,
    /// Draws the launcher window into a PNG (nothing is shown or started): the look check.
    #[command(hide = true)]
    LauncherPreview {
        /// The PNG to write.
        out: PathBuf,
    },
    /// Renders the launcher window (`ui/`) at 1400x860 into a PNG: `launcher-shot classic play out.png`.
    #[command(hide = true)]
    LauncherShot {
        /// classic, showcase, dashboard or library.
        design: String,
        /// play, mods, saves, settings, controls, controls-controller, log, crash, reshade, builds, survey,
        /// changelog, update or dialog; `page:step,step` does steps on the page (`mods:reshade`, `saves:window`).
        page: String,
        out: PathBuf,
    },
    /// Writes the program's icon file from the launcher's own mark (`apps/larp/mangrove.ico`, which
    /// `build.rs` embeds as the exe's icon).
    #[command(hide = true)]
    MarkIcon {
        /// The logo's PNG (`apps/larp/art/mangrove-logo.png`).
        png: PathBuf,
        /// The .ico to write.
        out: PathBuf,
    },
    /// Prints this program's build stamp (`build 34 (e0b6e2d)`), as `summary.rs` and the launcher's
    /// Builds page name it.
    Version,
    /// The launcher's "compile shaders" (`prepare.rs`): every pipeline the game's earlier starts
    /// recorded, made for its blob as the game's start makes it, with no window. Run as the game's
    /// program with the game's switches (`LARP_CACHE_DIR` ...).
    #[command(hide = true)]
    PrepareShaders {
        /// Ends early (what was written kept) once this file exists.
        #[arg(long, value_name = "FILE")]
        stop: Option<PathBuf>,
        /// Ends early once this process (the launcher) is gone.
        #[arg(long, value_name = "PID")]
        parent: Option<u32>,
        /// Only says how many it would make.
        #[arg(long)]
        count: bool,
    },
    /// The builds of Mangrove on this PC (the launcher's folder, its siblings, added folders,
    /// zips in Downloads) with the play numbers per build from the history (`builds.rs`,
    /// `history.rs`); with --releases, GitHub's too.
    Builds {
        /// The game's folder (else options.ini's, else a look for it).
        #[arg(long)]
        game: Option<PathBuf>,
        /// Also list the releases on GitHub (needs the network).
        #[arg(long)]
        releases: bool,
    },
    /// The player's launcher (also with no command, a double-click): a window (or, without one,
    /// dialogs) asks whether the game runs as an Xbox Series X or S (remembered on request; Shift
    /// at the start asks again), finds the game, sets the layer up from options.ini beside the
    /// program and starts `run` (`play.rs`, `launcher.rs`).
    Play {
        /// As an Xbox Series S, without asking.
        #[arg(long, conflicts_with = "series_x")]
        series_s: bool,
        /// As an Xbox Series X, without asking.
        #[arg(long)]
        series_x: bool,
        /// Ask which console even when options.ini names one.
        #[arg(long)]
        ask: bool,
        /// Keep the title's intro video.
        #[arg(long)]
        intro: bool,
    },
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the game directory
    /// (`LARP_GAME_DIR`).
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`LARP_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// The translator's corpus: extract containers, translate them all
    /// recording each result and its time, compare a run with a golden one.
    Corpus {
        #[command(subcommand)]
        op: corpus::Op,
    },
    /// Mesh programs drawn as vertex shaders (`LARP_MESHVS`), counted offline: the mesh
    /// programs of a folder of containers by what their lanes share, and a bench run's
    /// census files by those classes.
    Meshvs {
        #[command(subcommand)]
        op: meshvs::Op,
    },
    /// Proves a changed translation computes what the old one did: runs two translations of
    /// the same programs (switch sets, builds, or a replacement HLSL) on random inputs on the
    /// WARP software device (never the real card) and compares every output
    /// (`shader_diff`).
    ShaderDiff {
        #[command(subcommand)]
        op: shader_diff::Op,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// A target for the title's streamed memory (texture levels and
        /// geometry) in MB, below the pool it sets for the console it
        /// sees: for a card with less memory than that console. Its
        /// category budgets are lowered in this ratio and the title drops
        /// levels to fit; the pool's own budget stays the title's.
        #[arg(long, value_name = "MB")]
        stream_budget: Option<u64>,
        /// The budget of the card's memory the layer goes by, in MB, in
        /// place of the system's where it is lower: for a card other
        /// programs share, or to run as a smaller card.
        #[arg(long, value_name = "MB")]
        card_budget: Option<u64>,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Show the paths the environment gives (`LARP_GAME_DIR`,
    /// `LARP_CACHE_DIR`, `LARP_DATA_DIR`) and check them.
    Config,
    /// Say which NVIDIA driver profile this program's path is in (nothing
    /// written); with `--write` (or `LARP_NV_PROFILE=1`), put NVIDIA's
    /// shader heap setting into it (`larp-gpu` `nvprofile.rs`). Exit code 0
    /// read / set, 1 failed, 2 needs administrator rights, 3 nothing to do
    /// here.
    Nvprofile {
        /// Write the setting (the program put into profile "larp" when it is
        /// in none), as every start did before 2026-12-10.
        #[arg(long)]
        write: bool,
        /// Also raise the driver's global profile's shader disk cache size
        /// (as `LARP_NV_GLOBAL_CACHE=1`; the administrator prompt's process
        /// does not get the launcher's environment).
        #[arg(long)]
        global_cache: bool,
    },
    /// Print what swap chains' making takes of the card's memory on this PC
    /// (`larp-gpu` `swapprobe.rs`).
    Swapprobe,
    /// Replays a drain diet trace (`LARP_DRAINDIET_TRACE`): the counts as traced and under each
    /// what-if. Reads the file, or every `.trace` file of the folder; starts nothing.
    #[command(hide = true)]
    DrainReplay {
        /// A `.trace` file or the folder of them.
        path: PathBuf,
    },
    /// The launcher's checks of this PC (`pcsetup.rs`), printed: nothing is changed.
    Pccheck,
    /// Make the PC key icons (keyboard and mouse art in place of the
    /// controller's, neverresetbr/iconicpink-blue's design) from the game's
    /// own files, only read, into a folder of the cache, and beside them the
    /// mouse and keyboard bindings whose keys are the icons'. `run` takes
    /// them with `LARP_PC_ICONS=<folder>` and `LARP_MNK_BINDINGS=<the
    /// folder's bindings.ini>` (both printed at the end).
    PcIcons {
        /// The game's folder (the one with data.rpf); default `LARP_GAME_DIR`.
        #[arg(long, value_name = "DIR")]
        game_dir: Option<PathBuf>,
        /// The icons' folder; default `<LARP_CACHE_DIR>\pc-icons`. The
        /// icons are made again only when the game's files changed.
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// The player's bindings.ini, which the icons' bindings are made
        /// from (made again at every call); default: larp's defaults.
        #[arg(long, value_name = "FILE")]
        bindings: Option<PathBuf>,
        /// Make the icons again even when they are there.
        #[arg(long)]
        force: bool,
        /// Also write every step's output into this folder, for checks
        /// (the drawings hold the game's letter shapes: keep them local).
        #[arg(long, value_name = "DIR")]
        dump: Option<PathBuf>,
    },
    /// Time the host driver's creation of pipelines a run listed, in the
    /// order a plan gives, on a device of its own: no title, no window, no
    /// draw (`larp-gpu` `pipeline/host/variant_bench.rs`). For whether the
    /// second to Nth graphics state of one shader set is compiled again.
    /// Reads the lists, writes only its output files.
    VariantBench {
        /// The folder of created-pipelines.bin and created-shaders.bin (only read).
        #[arg(long, value_name = "DIR")]
        pipelines: PathBuf,
        /// Lines of: step, record number, key or -, label, and optionally
        /// changes to the state (`cull=1;bias=100,0,1.5`), tab-separated.
        #[arg(long, value_name = "FILE")]
        plan: PathBuf,
        /// The rows (beside it: .load.tsv, .translate.tsv).
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
        /// 0: the plan's steps in turn, the lines of one step at the same
        /// moment on a thread each. n: n threads take the lines in order.
        #[arg(long, default_value_t = 0)]
        workers: usize,
        /// Keep every pipeline until the end (the game releases one made
        /// only for its blob at once).
        #[arg(long)]
        keep: bool,
        /// Do not ask each pipeline's cached blob (the game does).
        #[arg(long)]
        no_blob: bool,
        /// Turn Direct3D's and the driver's shader caches off first (needs
        /// developer mode).
        #[arg(long)]
        no_driver_cache: bool,
        /// The driver's background work: 0 allowed, 1 with intrusive
        /// measurements, 2 none, 3 no profiling by the system (2 and 3 need
        /// developer mode). Not given: nothing is set.
        #[arg(long, value_name = "MODE")]
        background_mode: Option<i32>,
        /// Write every blob into this folder (the driver's compiled code of
        /// the title's shaders: keep it local).
        #[arg(long, value_name = "DIR")]
        blobs: Option<PathBuf>,
        /// Pipelines with a depth bias made without it and with the flag
        /// for a bias the draws set, if the device has it.
        #[arg(long)]
        dynamic_bias: bool,
        /// The process's CPU time is watched this long after the last creation.
        #[arg(long, value_name = "MS", default_value_t = 3000)]
        settle_ms: u64,
        /// Written when the shaders are translated, before D3D12 is touched.
        #[arg(long, value_name = "FILE")]
        ready: Option<PathBuf>,
        /// Waited for, after `--ready`, before D3D12 is touched.
        #[arg(long, value_name = "FILE")]
        go: Option<PathBuf>,
        /// The host's widest wave, which the translation follows (checked).
        #[arg(long, default_value_t = 32)]
        wave: u32,
        /// The null slot of the game's view heap on this host (checked).
        #[arg(long, default_value_t = 999_999)]
        view_null_slot: u32,
        /// Threads translating.
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// Stop before the device: read the plan and translate only.
        #[arg(long)]
        dry: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

/// The tester profile (`larp_game::testfixes`) for the processes that run the title's code: the
/// game (`run`) and the launcher's shader compile (`prepare-shaders`). Where the profile is on
/// (settings.ini's `test_fixes`, `LARP_TEST_FIXES`), each fix's switch that is not already set
/// is set here; off, nothing is. Called first in `main`, before any other thread.
fn test_fixes_at_start() {
    if !std::env::args().nth(1).is_some_and(|c| matches!(c.as_str(), "run" | "prepare-shaders")) {
        return;
    }
    use larp_game::testfixes;
    // The same file the game reads and the launcher writes: `<data>/<title>/settings.ini`.
    let ini = larp_core::Config::load().ok().and_then(|c| std::fs::read(c.data_dir.join(play::TITLE_ID).join("settings.ini")).ok());
    let existing: Vec<(String, String)> =
        std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
    let plan = testfixes::plan_at_start(ini.as_deref(), std::env::var(testfixes::ENV).ok().as_deref(), &existing);
    for (k, v) in &plan.set {
        // SAFETY: the process has one thread.
        unsafe { std::env::set_var(k, v) };
    }
    testfixes::remember(plan);
}

fn main() -> Result<()> {
    // Before anything that may use the build's wider instructions (`cpu_guard`).
    cpu_guard::check_or_exit();
    // VIctory's names of the paths, as the VIrage benchmark sets them (user 12-13): taken where
    // ours are unset. SAFETY: the first thing the process does, before any other thread.
    for name in ["GAME_DIR", "DATA_DIR", "CACHE_DIR"] {
        if let (Ok(v), Err(_)) = (std::env::var(format!("VICTORY_{name}")), std::env::var(format!("LARP_{name}"))) {
            unsafe { std::env::set_var(format!("LARP_{name}"), v) };
        }
    }
    // The tester profile's switches, before anything reads one.
    test_fixes_at_start();
    // Before any command reads the replacements (`run`, `translate`, the pipelines' names).
    larp_gpu::shader_replace::set_embedded(SHADER_REPLACE);
    larp_gpu::shader_replace::set_embedded_leaf(SHADER_REPLACE_LEAF);
    larp_core::logging::init();
    larp_gpu::allocator_setup();
    larp_tracy::thread_name("larp-main");
    larp_tracy::wait_for_profiler();
    let cli = Cli::parse();
    let Some(command) = cli.command else {
        return play::run(play::Args::default());
    };
    match command {
        Command::LauncherWindow => play::launcher_test_window(),
        Command::MarkIcon { png, out } => ui::mark::write_ico(&png, &out).map_err(anyhow::Error::msg),
        Command::LauncherPreview { out } => play::launcher_preview(&out),
        Command::LauncherShot { design, page, out } => ui::shot::render_png(&design, &page, &out, &play::shot_game_dir()).map_err(anyhow::Error::msg),
        Command::Version => {
            println!("{}", summary::build_stamp());
            Ok(())
        }
        Command::PrepareShaders { stop, parent, count } => prepare::command(stop, parent, count),
        Command::Builds { game, releases } => builds::command(game, releases),
        Command::Play {
            series_s,
            series_x,
            ask,
            intro,
        } => play::run(play::Args {
            console: if series_s {
                Some(Console::SeriesS)
            } else if series_x {
                Some(Console::SeriesX)
            } else {
                None
            },
            ask,
            intro,
        }),
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
        } => {
            // `LARP_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            // there, with the end of the title's slots that follows from it.
            if let Some(n) = std::env::var("LARP_VIEW_LIMIT").ok().and_then(|v| v.parse().ok()) {
                larp_hle::translate_as_host(n);
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::Corpus { op } => corpus::command(op),
        Command::Meshvs { op } => meshvs::command(op),
        Command::ShaderDiff { op } => shader_diff::command(op),
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            stream_budget,
            card_budget,
            title_args,
        } => {
            larp_loader::dump_stacks_on_schedule();
            #[cfg(larp_pgo_dump)]
            pgo::dump_on_schedule();
            // `LARP_MODS_DIR` is not read (one line says so; the
            // Mangrove folder's mods\ load in `run.rs` after Mangrove's
            // hooks). Then Menyoo DX12 when the launcher installed it
            // (`menyoo.rs`): before the title is mapped and any device is made.
            if execute {
                mods::load_mods();
                menyoo::load();
            }
            // `LARP_CONSOLE=series-s|series-x` (a test switch): the console for a start whose
            // command line its starter does not write (the second bench's runs).
            let console = match std::env::var("LARP_CONSOLE").ok().as_deref().map(str::trim) {
                Some("series-s" | "s" | "S") => Console::SeriesS,
                Some("series-x" | "x" | "X") => Console::SeriesX,
                _ => console,
            };
            run::run(&exe, unimplemented, strict, execute, console, stream_budget, card_budget, &title_args)
        }
        Command::Config => show_config(),
        Command::Nvprofile { write, global_cache } => {
            if global_cache {
                // SAFETY: before any thread of ours reads the environment.
                unsafe { std::env::set_var("LARP_NV_GLOBAL_CACHE", "1") };
            }
            std::process::exit(larp_hle::nvprofile::command(write))
        }
        Command::Swapprobe => std::process::exit(larp_hle::swapprobe::command()),
        Command::DrainReplay { path } => {
            print!("{}", larp_gpu::bench::drain_replay(&path)?);
            Ok(())
        }
        Command::Pccheck => {
            let exe = std::env::current_exe()?;
            let cache = std::env::var_os("LARP_CACHE_DIR").map(PathBuf::from).unwrap_or_else(|| exe.clone());
            for check in pcsetup::checks(&cache) {
                println!("{}", check.line());
                if let Some(fix) = &check.fix {
                    println!("    fix ({}{}): {} {}", if fix.admin { "administrator" } else { "no rights needed" }, if fix.restart { ", restart" } else { "" }, fix.program, fix.args);
                }
            }
            Ok(())
        }
        Command::PcIcons {
            game_dir,
            out,
            bindings,
            force,
            dump,
        } => pc_icons::command(game_dir, out, bindings, force, dump),
        Command::VariantBench {
            pipelines,
            plan,
            out,
            workers,
            keep,
            no_blob,
            no_driver_cache,
            background_mode,
            blobs,
            dynamic_bias,
            settle_ms,
            ready,
            go,
            wave,
            view_null_slot,
            jobs,
            dry,
        } => larp_gpu::pipeline::variant_bench::run(larp_gpu::pipeline::variant_bench::Args {
            pipelines,
            plan,
            out,
            workers,
            keep,
            no_blob,
            no_driver_cache,
            background_mode,
            blobs,
            dynamic_bias,
            settle_ms,
            ready,
            go,
            wave,
            view_null_slot,
            jobs,
            dry,
        }),
    }
}

fn show_config() -> Result<()> {
    let cfg = larp_core::Config::load()?;
    let game = match &cfg.game_dir {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!("game_dir    : {game}");
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for p in cfg.game_dir.iter().chain([&cfg.cache_dir, &cfg.data_dir]) {
        if let Err(e) = larp_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// Paths given on the command line, or the game directory (`LARP_GAME_DIR`).
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let game = larp_core::Config::load()?.game_dir;
    anyhow::ensure!(game.is_some(), "no paths given and LARP_GAME_DIR is not set");
    Ok(game.into_iter().collect())
}
