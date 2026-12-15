//! The launcher's benchmark (the Library page's Benchmark row, `ui/rafa.rs`): VIrage
//! (github.com/VIrage-bench/VIrage, a third-party tool), which flies the camera along fixed routes
//! through ScriptHook VI loaded into the game (`run.rs` `load_host_dlls`) and counts the frames
//! from the game's presents. Its Windows release, pinned by version, size and SHA-256, is downloaded
//! into `bin\virage` at the first RUN (the row says so first: RUN once more to go on) and unpacked
//! there; nothing of it is shipped with Mangrove. Each run goes to `mangrove-logs\virage\<run>`
//! (`run.json`, the frames, the presents). The game starts as PLAY would start it now
//! (`play::bench_start`): the same program and switches, VIrage's own data folder with a copy of
//! the saves, the pipeline cache given back to it so the run is warm.

use std::io::{BufRead as _, BufReader};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The release used, its zip, size and SHA-256 (VIrage's SHA256SUMS of the release).
const VERSION: &str = "v0.3.0";
const ZIP: &str = "virage-v0.3.0-win-x64.zip";
const ZIP_SIZE: u64 = 7_676_955;
const ZIP_SHA256: &str = "e2bd2daf4d070960c2bbcfe90d6d3fdadd77c79891f7ba9c134a7e2c63132b0c";
const TRACK: &str = "virage-reference";
const NO_WINDOW: u32 = 0x0800_0000;

/// What the Benchmark row says.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Nothing run yet (or VIrage not downloaded yet: `installed` false).
    Idle { installed: bool },
    /// RUN pressed once with VIrage not there: the row says what is downloaded, RUN again goes on.
    Confirm,
    /// Downloading: percent.
    Downloading(u32),
    /// Running: the pass, of how many (0 of 0 while the game starts).
    Running { pass: u32, of: u32 },
    /// STOP pressed.
    Stopping,
    /// The last run's figures: mean fps and the 99th percentile frame time, ms; `busy`: VIrage saw
    /// other programs load the PC during it (its "contaminated").
    Done { fps: f64, p99_ms: f64, busy: bool },
    /// The last run did not finish: why.
    Failed(String),
}

struct Job {
    state: State,
    child: Option<Child>,
    looked: bool,
    ticket: u64,
}

static JOB: Mutex<Job> = Mutex::new(Job { state: State::Idle { installed: false }, child: None, looked: false, ticket: 0 });
static CHANGES: AtomicU64 = AtomicU64::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn job() -> std::sync::MutexGuard<'static, Job> {
    JOB.lock().unwrap_or_else(|e| e.into_inner())
}

fn set(j: &mut Job, state: State) {
    if j.state != state {
        j.state = state;
        CHANGES.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn state() -> State {
    job().state.clone()
}

pub fn changes() -> u64 {
    CHANGES.load(Ordering::Relaxed)
}

/// `bin\virage` next to the launcher's `bin`.
fn tools(root: &Path) -> PathBuf {
    root.join("bin").join("virage")
}

fn exe(root: &Path) -> PathBuf {
    tools(root).join("virage.exe")
}

/// The screenshots (`launcher-shot ... play:bench=<state>`): the row as in `state`, nothing run.
pub fn show_as(state: State) {
    let mut j = job();
    j.looked = true;
    j.ticket = u64::MAX;
    set(&mut j, state);
}

/// Once a window: whether VIrage is there and the last run's figures.
pub fn look() {
    let mut j = job();
    if j.looked {
        return;
    }
    let Some((root, logs)) = crate::play::launcher_folders() else { return };
    j.looked = true;
    let installed = exe(&root).is_file();
    let state = last_run(&logs.join("virage")).unwrap_or(State::Idle { installed });
    set(&mut j, state);
}

/// RUN, or STOP while it runs.
pub fn press(series_s: bool) {
    let mut j = job();
    if j.ticket == u64::MAX {
        return;
    }
    match j.state {
        State::Running { .. } => {
            set(&mut j, State::Stopping);
            CANCEL.store(true, Ordering::Relaxed);
            if let Some(c) = &j.child {
                kill_tree(c.id());
            }
            return;
        }
        State::Downloading(_) => {
            CANCEL.store(true, Ordering::Relaxed);
            return;
        }
        State::Stopping => return,
        _ => {}
    }
    let start = match crate::play::bench_start(series_s) {
        Ok(s) => s,
        Err(why) => {
            set(&mut j, State::Failed(why));
            return;
        }
    };
    let installed = exe(&start.root).is_file();
    if !installed && j.state != State::Confirm {
        set(&mut j, State::Confirm);
        return;
    }
    CANCEL.store(false, Ordering::Relaxed);
    j.ticket += 1;
    let ticket = j.ticket;
    set(&mut j, if installed { State::Running { pass: 0, of: 0 } } else { State::Downloading(0) });
    drop(j);
    let spawned = std::thread::Builder::new().name("mangrove-benchmark".into()).spawn(move || {
        let end = run(start, ticket).err().map(State::Failed);
        let mut j = job();
        if j.ticket == ticket {
            j.child = None;
            if let Some(s) = end {
                set(&mut j, s);
            }
        }
    });
    if spawned.is_err() {
        set(&mut job(), State::Failed("no thread for it".to_owned()));
    }
}

/// The window closes: a run is ended (VIrage and the game it started).
pub fn end() -> Option<String> {
    let mut j = job();
    j.ticket += 1;
    CANCEL.store(true, Ordering::Relaxed);
    let mut c = j.child.take()?;
    kill_tree(c.id());
    let _ = c.wait();
    Some("benchmark: ended with the launcher window".to_owned())
}

fn kill_tree(pid: u32) {
    let _ = Command::new(crate::builds::system_tool("taskkill.exe"))
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn download(root: &Path, ticket: u64) -> Result<(), String> {
    let dir = tools(root);
    let part_dir = root.join("bin").join("virage-download");
    let _ = std::fs::remove_dir_all(&part_dir);
    std::fs::create_dir_all(&part_dir).map_err(|e| format!("{}: {e}", part_dir.display()))?;
    let zip = part_dir.join(ZIP);
    let part = part_dir.join(format!("{ZIP}.part"));
    let url = format!("https://github.com/VIrage-bench/VIrage/releases/download/{VERSION}/{ZIP}");
    let mut progress = |got: u64, all: u64| {
        let pct = if all > 0 { (got * 100 / all).min(100) as u32 } else { 0 };
        let mut j = job();
        if j.ticket == ticket {
            set(&mut j, State::Downloading(pct));
        }
    };
    crate::ui_logic::github::curl_to_file(&url, &part, ZIP_SIZE, &mut progress, &CANCEL)?;
    std::fs::rename(&part, &zip).map_err(|e| format!("{}: {e}", zip.display()))?;
    crate::ui_logic::mod_install::check(&zip, ZIP_SIZE, ZIP_SHA256)?;
    let _ = std::fs::remove_dir_all(&dir);
    crate::ui_logic::mod_install::unpack_zip(&zip, &dir)?;
    let _ = std::fs::remove_dir_all(&part_dir);
    // a zip with one top folder: its contents up a level
    if !exe(root).is_file()
        && let Some(inner) = std::fs::read_dir(&dir).ok().and_then(|mut d| d.next()).and_then(Result::ok).map(|e| e.path())
        && inner.join("virage.exe").is_file()
    {
        let tmp = root.join("bin").join("virage-unpacked");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::rename(&inner, &tmp).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&tmp, &dir).map_err(|e| e.to_string())?;
    }
    if exe(root).is_file() { Ok(()) } else { Err(format!("{ZIP} has no virage.exe")) }
}

fn run(start: crate::play::BenchStart, ticket: u64) -> Result<(), String> {
    if !exe(&start.root).is_file() {
        download(&start.root, ticket)?;
        let mut j = job();
        if j.ticket != ticket || CANCEL.load(Ordering::Relaxed) {
            return Ok(());
        }
        set(&mut j, State::Running { pass: 0, of: 0 });
    }
    let runs = start.logs.join("virage");
    std::fs::create_dir_all(&runs).map_err(|e| format!("{}: {e}", runs.display()))?;
    let err = std::fs::File::create(start.logs.join("benchmark.log")).map_or_else(|_| Stdio::null(), Stdio::from);
    let mut cmd = Command::new(exe(&start.root));
    cmd.arg("--track")
        .arg(TRACK)
        .arg("--executable")
        .arg(&start.program)
        .arg("--game")
        .arg(&start.game_exe)
        .arg("--cache")
        .arg(&start.cache)
        .arg("--runs")
        .arg(&runs);
    if start.saves.is_dir() {
        cmd.arg("--save").arg(&start.saves);
    }
    for (k, _) in std::env::vars_os() {
        let upper = k.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("LARP_") || upper.starts_with("VICTORY_") {
            cmd.env_remove(&k);
        }
    }
    cmd.envs(start.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    cmd.current_dir(tools(&start.root)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(err).creation_flags(NO_WINDOW);
    let mut child = cmd.spawn().map_err(|e| format!("VIrage did not start ({e})"))?;
    let out = child.stdout.take();
    {
        let mut j = job();
        if j.ticket != ticket {
            kill_tree(child.id());
            return Ok(());
        }
        j.child = Some(child);
    }
    if let Some(out) = out {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some((pass, of)) = read_pass(&line) {
                let mut j = job();
                if j.ticket == ticket && matches!(j.state, State::Running { .. }) {
                    set(&mut j, State::Running { pass, of });
                }
            }
        }
    }
    let child = job().child.take();
    if let Some(mut c) = child {
        let _ = c.wait();
    }
    let mut j = job();
    if j.ticket != ticket {
        return Ok(());
    }
    if CANCEL.load(Ordering::Relaxed) {
        set(&mut j, State::Failed("stopped".to_owned()));
        return Ok(());
    }
    let end = last_run(&runs).unwrap_or_else(|| State::Failed("VIrage wrote no run (benchmark.log in the logs folder)".to_owned()));
    set(&mut j, end);
    Ok(())
}

/// `Flyover: pass 3/6 phase flight` -> (3, 6).
fn read_pass(line: &str) -> Option<(u32, u32)> {
    let rest = &line[line.find("pass ")? + 5..];
    let (n, rest) = rest.split_once('/')?;
    let of: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((n.trim().parse().ok()?, of.parse().ok()?))
}

/// The newest run folder's `run.json` as the row's state.
fn last_run(runs: &Path) -> Option<State> {
    let newest = std::fs::read_dir(runs)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("run.json").is_file())
        .max_by_key(|p| std::fs::metadata(p.join("run.json")).and_then(|m| m.modified()).ok())?;
    let text = std::fs::read_to_string(newest.join("run.json")).ok()?;
    Some(read_run(&text))
}

fn read_run(text: &str) -> State {
    use crate::builds::json;
    let Ok(v) = json::parse(text) else { return State::Failed("its run.json could not be read".to_owned()) };
    let summary = v.get("summary");
    let fps = summary.and_then(|s| s.get("fps_mean")).and_then(json::Value::as_f64);
    let p99 = summary.and_then(|s| s.get("frametime_p99_ms")).and_then(json::Value::as_f64);
    match (v.get("status").and_then(json::Value::as_str), fps, p99) {
        (Some("complete"), Some(fps), Some(p99_ms)) => State::Done { fps, p99_ms, busy: false },
        (Some("contaminated"), Some(fps), Some(p99_ms)) => State::Done { fps, p99_ms, busy: true },
        _ => {
            let reason = v.get("reason").and_then(json::Value::as_str).unwrap_or("it did not finish");
            State::Failed(reason.to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_lines() {
        assert_eq!(read_pass("Flyover: pass 3/6 phase flight"), Some((3, 6)));
        assert_eq!(read_pass("Flyover: pass 12/12 checkpoint quarter"), Some((12, 12)));
        assert_eq!(read_pass("Starting Victory"), None);
    }

    #[test]
    fn run_files() {
        let done = r#"{"status":"complete","summary":{"fps_mean":41.5,"frametime_p99_ms":28.4}}"#;
        assert_eq!(read_run(done), State::Done { fps: 41.5, p99_ms: 28.4, busy: false });
        let busy = r#"{"status":"contaminated","summary":{"fps_mean":39.2,"frametime_p99_ms":37.8}}"#;
        assert_eq!(read_run(busy), State::Done { fps: 39.2, p99_ms: 37.8, busy: true });
        let failed = r#"{"status":"failed","reason":"Pass 1: phase duration outside the 1 s tolerance","summary":{"fps_mean":41.5}}"#;
        assert_eq!(read_run(failed), State::Failed("Pass 1: phase duration outside the 1 s tolerance".to_owned()));
    }
}
