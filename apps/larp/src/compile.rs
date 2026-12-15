//! The launcher's "compile shaders" (the Library page's Shaders row, `ui/rafa.rs`): the game's
//! program run with no window to make every pipeline the game's earlier starts recorded
//! (`prepare.rs`), with the program, folder and switches PLAY would give the game
//! (`play::compile_command`), so the next start waits for none. Never started by itself: the
//! window only counts what is left when it opens (`--count`, nothing made); COMPILE starts it, STOP
//! and PLAY end it (PLAY then starts the game), and so does closing the window.

use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// What the Shaders row says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Not counted yet, or being counted.
    Looking,
    /// No records yet: the game's first start lists its shaders.
    PlayFirst,
    /// Every recorded pipeline has its blob.
    Done,
    /// `left` to make; `changed`: none of the recorded ones is known to this build (it changed them).
    Left { left: u64, changed: bool },
    /// Compiling: `made` of `of`.
    Running { made: u64, of: u64 },
    /// STOP pressed: the compile ends what it is making and writes it.
    Stopping,
    /// Not possible now: why.
    Off(String),
}

struct Job {
    state: State,
    child: Option<Child>,
    counting: bool,
    looked: bool,
    /// The screenshots' state (`launcher-shot`): nothing is run.
    shown: bool,
    /// Which start is current: one started before another (or before the end) runs nothing.
    ticket: u64,
    /// A start is working out its program and switches (`play::compile_command`).
    starting: bool,
}

static JOB: Mutex<Job> = Mutex::new(Job { state: State::Looking, child: None, counting: false, looked: false, shown: false, ticket: 0, starting: false });
/// Bumped at every change of the state: the window paints again.
static CHANGES: AtomicU64 = AtomicU64::new(0);

fn job() -> std::sync::MutexGuard<'static, Job> {
    JOB.lock().unwrap_or_else(|e| e.into_inner())
}

fn set(j: &mut Job, state: State) {
    if j.state != state {
        j.state = state;
        CHANGES.fetch_add(1, Ordering::Relaxed);
    }
}

/// The compile's stop file (`prepare-shaders --stop`).
fn stop_file() -> PathBuf {
    std::env::temp_dir().join(format!("mangrove-shader-compile-{}.stop", std::process::id()))
}

pub fn state() -> State {
    job().state.clone()
}

/// A number that changes with the state.
pub fn changes() -> u64 {
    CHANGES.load(Ordering::Relaxed)
}

/// The screenshots (`launcher-shot ... play:compile=<state>`): the row as in `state`, nothing run.
pub fn show_as(state: State) {
    let mut j = job();
    j.shown = true;
    j.looked = true;
    set(&mut j, state);
}

/// Counts what is left, once a window (`--count`, in the background: the program makes its device
/// to know the names of this build's blobs).
pub fn look(series_s: bool) {
    let ticket = {
        let mut j = job();
        if j.looked || j.shown || j.child.is_some() || j.starting {
            return;
        }
        j.looked = true;
        j.starting = true;
        j.ticket += 1;
        j.ticket
    };
    begin(series_s, true, ticket);
}

/// COMPILE.
pub fn start(series_s: bool) {
    let ticket = {
        let mut j = job();
        if j.shown || matches!(j.state, State::Running { .. } | State::Stopping) {
            return;
        }
        // a count still running is not needed any more
        if let Some(mut c) = j.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_file(stop_file());
        j.starting = true;
        j.ticket += 1;
        set(&mut j, State::Running { made: 0, of: 0 });
        j.ticket
    };
    begin(series_s, false, ticket);
}

/// STOP: the compile ends soon, what it made kept.
pub fn stop() {
    let mut j = job();
    if !matches!(j.state, State::Running { .. }) {
        return;
    }
    let _ = std::fs::write(stop_file(), b"stop");
    set(&mut j, State::Stopping);
}

/// The window closes (PLAY, or closed): a count is ended at once, a compile is stopped and waited
/// for (it writes what it made; 3 minutes at most, then ended). The launcher's line, if one ran.
pub fn end() -> Option<String> {
    let began = Instant::now();
    let compiling = matches!(state(), State::Running { .. } | State::Stopping);
    if compiling {
        let _ = std::fs::write(stop_file(), b"stop");
    }
    // a start working out its program finishes that first (and then runs nothing)
    while job().starting && began.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let (child, counting) = {
        let mut j = job();
        j.ticket += 1;
        j.starting = false;
        (j.child.take(), j.counting)
    };
    let mut child = child?;
    if counting {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = std::fs::remove_file(stop_file());
                return Some(format!("shader compile: stopped for the start, ended with {status} after {:.1} s", began.elapsed().as_secs_f64()));
            }
            Ok(None) if began.elapsed() < Duration::from_secs(180) => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Some("shader compile: did not end within 3 minutes of its stop, ended".to_owned());
            }
        }
    }
}

/// On a thread of its own: the program and switches (`play::compile_command`: the run folder's copy
/// made current, its profile), then the program, unless another start or the end came first.
fn begin(series_s: bool, count: bool, ticket: u64) {
    let spawned = std::thread::Builder::new().name("mangrove-shader-compile".into()).spawn(move || run(series_s, count, ticket));
    if spawned.is_err() {
        let mut j = job();
        j.starting = false;
        set(&mut j, State::Off("no thread for it".to_owned()));
    }
}

fn run(series_s: bool, count: bool, ticket: u64) {
    let made = crate::play::compile_command(series_s, count);
    let mut j = job();
    if j.ticket != ticket {
        return;
    }
    j.starting = false;
    let (mut cmd, records, logs) = match made {
        Ok(m) => m,
        Err(why) => {
            set(&mut j, State::Off(why));
            return;
        }
    };
    if !records.is_file() {
        set(&mut j, State::PlayFirst);
        return;
    }
    let _ = std::fs::create_dir_all(&logs);
    let log = logs.join(if count { "shader-check.log" } else { "shader-compile.log" });
    if !count {
        cmd.arg("--stop").arg(stop_file()).arg("--parent").arg(std::process::id().to_string());
    }
    let err = std::fs::File::create(&log).map_or_else(|_| Stdio::null(), Stdio::from);
    cmd.stdout(Stdio::piped()).stderr(err);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            set(&mut j, State::Off(format!("the game's program did not start ({e})")));
            return;
        }
    };
    let Some(out) = child.stdout.take() else { return };
    j.child = Some(child);
    j.counting = count;
    drop(j);
    let mut last: Option<State> = None;
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        if let Some(s) = read_line(&line) {
            let mut j = job();
            if j.ticket == ticket && matches!(s, State::Running { .. }) && j.state != State::Stopping {
                set(&mut j, s.clone());
            }
            last = Some(s);
        }
    }
    let mut j = job();
    if j.ticket != ticket {
        return;
    }
    if let Some(mut c) = j.child.take() {
        let _ = c.wait();
    }
    j.counting = false;
    let _ = std::fs::remove_file(stop_file());
    let end = match last {
        Some(State::Running { made, of }) if made >= of => State::Done,
        Some(State::Running { made, of }) => State::Left { left: of - made, changed: false },
        Some(s) => s,
        None => State::Off(format!("the game's program said nothing (its log: {})", log.display())),
    };
    set(&mut j, end);
}

/// A line of `prepare-shaders`, as the row's state.
fn read_line(line: &str) -> Option<State> {
    let line = line.trim();
    let num = |s: &str| s.trim().parse::<u64>().ok();
    if line == "no records" {
        return Some(State::PlayFirst);
    }
    if line == "game running" {
        return Some(State::Off("the game is running".to_owned()));
    }
    if let Some(rest) = line.strip_prefix("to compile ") {
        let (left, known) = rest.split_once(" known ")?;
        let (left, known) = (num(left)?, num(known)?);
        return Some(if left == 0 { State::Done } else { State::Left { left, changed: known == 0 } });
    }
    if let Some(rest) = line.strip_prefix("prepared ") {
        let (made, of) = rest.split_once(" of ")?;
        return Some(State::Running { made: num(made)?, of: num(of)? });
    }
    None
}

/// The row's percentage of a compile.
pub fn percent(made: u64, of: u64) -> u32 {
    if of == 0 { 0 } else { (made.min(of) * 100 / of) as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_as_states() {
        assert_eq!(read_line("no records"), Some(State::PlayFirst));
        assert_eq!(read_line("to compile 0 known 120"), Some(State::Done));
        assert_eq!(read_line("to compile 83579 known 0"), Some(State::Left { left: 83579, changed: true }));
        assert_eq!(read_line("to compile 12 known 80000"), Some(State::Left { left: 12, changed: false }));
        assert_eq!(read_line("prepared 5 of 9"), Some(State::Running { made: 5, of: 9 }));
        assert_eq!(read_line("done: made 9 of 9, compiled 9"), None);
        assert_eq!(read_line("2026-12-13 INFO something"), None);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(9, 9), 100);
    }
}
