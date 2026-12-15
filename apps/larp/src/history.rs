//! The play history: one record per session in `%LOCALAPPDATA%\mangrove\history.tsv`, and the
//! numbers per build the launcher's Builds page shows (user 12-11: "metrics for each build on the
//! PC").
//!
//! # File format
//!
//! One line per session, tab-separated `key=value` fields (a value never holds a tab or a line
//! break). Keys a reader does not know are kept out, a key a line lacks is empty, so the format
//! can grow: `time` (UTC, `2026-12-11T02:19:20Z`), `build`, `commit`, `exe`, `console` (`X`/`S`),
//! `res`, `upscaler`, `fg`, `rate`, `light`, `fp` (the settings fingerprint, see [`Record::fingerprint`]),
//! `card`, `driver`, `cpu`, `world_s`, `frames`, `avg_ms`, `fps`, `long_pm` (frames over 50 ms a
//! minute), `over100`, `longest_ms`, `shaders_start` (pipelines still being made when the first
//! frame line was logged), `end` (`exit`, `removed`, `crash`, `killed`), `src` (`live` or `seed`).
//!
//! # Where a record comes from
//!
//! The session's own log: [`record_session`] (called by `play.rs` after the game has ended and
//! its summary line is in the log) and [`seed`] (the first time, for `play.log`, `play-prev.log`
//! and `launcher.log` of the game's logs folder) read the same text through [`from_log`]: the PC scan
//! lines (card, driver, processor), the settings line, the launcher's line (console, exit code) and
//! the `summary:` line of `summary.rs`. Sessions seen twice (the same play in `play.log` and in
//! `launcher.log`) are one: [`Record::key`].
//!
//! # What the page calls
//!
//! - [`load`] the records, [`per_build`] the numbers per build ([`BuildStats`]: one [`Agg`] over
//!   everything and one per console and settings fingerprint, since runs with other settings are
//!   not comparable), [`table_rows`] the same as plain text rows under [`HEADERS`];
//! - [`compare`] two builds ([`Comparison`]: rows and notes, among them "small sample").

// The Builds page (the launcher window) calls what the program does not yet.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// The game's exit code 0.
    Exit,
    /// The graphics card stopped answering (0x887A0005 and its kin).
    Removed,
    /// Any other error code.
    Crash,
    /// Closed from outside (no code, or the code of a terminated process).
    Killed,
    /// A log that does not say (a game still running, a log cut off).
    Unknown,
}

impl End {
    pub(crate) fn word(self) -> &'static str {
        match self {
            End::Exit => "exit",
            End::Removed => "removed",
            End::Crash => "crash",
            End::Killed => "killed",
            End::Unknown => "unknown",
        }
    }

    fn from_word(s: &str) -> End {
        [End::Exit, End::Removed, End::Crash, End::Killed].into_iter().find(|e| e.word() == s).unwrap_or(End::Unknown)
    }

    /// From the exit code the launcher logs (`Some(0)`, `Some(-2005270523)`, `None`).
    pub(crate) fn of_code(code: Option<i64>) -> End {
        match code.map(|c| c as i32 as u32) {
            Some(0) => End::Exit,
            // Device removed, hung, reset, and the driver's internal error.
            Some(0x887A_0005..=0x887A_0007) => End::Removed,
            // Terminated (Task Manager, taskkill, a stop file's kill), Ctrl+C.
            None | Some(1) | Some(0xC000_013A) | Some(0x4001_0004) => End::Killed,
            Some(_) => End::Crash,
        }
    }
}

/// One session.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Record {
    pub time: String,
    pub build: String,
    pub commit: String,
    pub exe: String,
    pub console: String,
    pub res: String,
    pub upscaler: String,
    pub fg: String,
    pub rate: String,
    pub light: String,
    pub card: String,
    pub driver: String,
    pub cpu: String,
    pub world_s: f64,
    pub frames: u64,
    pub avg_ms: f64,
    pub fps: f64,
    pub long_pm: f64,
    pub over100: u64,
    pub longest_ms: u64,
    pub shaders_start: Option<u64>,
    pub end: End,
    pub src: String,
    /// The player's answers after the run (`survey`): smoothness 1 to 5, the picture problems
    /// named, whether it crashed or froze, a note.
    pub rating: Option<u8>,
    pub problems: Vec<String>,
    pub froze: Option<bool>,
    pub note: String,
}

impl Default for Record {
    fn default() -> Self {
        Record {
            time: String::new(),
            build: String::new(),
            commit: String::new(),
            exe: String::new(),
            console: String::new(),
            res: String::new(),
            upscaler: String::new(),
            fg: String::new(),
            rate: String::new(),
            light: String::new(),
            card: String::new(),
            driver: String::new(),
            cpu: String::new(),
            world_s: 0.0,
            frames: 0,
            avg_ms: 0.0,
            fps: 0.0,
            long_pm: 0.0,
            over100: 0,
            longest_ms: 0,
            shaders_start: None,
            end: End::Unknown,
            src: String::new(),
            rating: None,
            problems: Vec::new(),
            froze: None,
            note: String::new(),
        }
    }
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect::<String>().trim().to_owned()
}

impl Record {
    /// The settings that decide whether two sessions can be compared: resolution, upscaler mode,
    /// frame generation, the frame rate cap, Light mode. Unknown parts are `?`.
    pub(crate) fn fingerprint(&self) -> String {
        let or = |s: &str| if s.is_empty() { "?".to_owned() } else { s.to_owned() };
        let mut fp = format!("{} {} fg {} cap {}", or(&self.res), or(&self.upscaler), or(&self.fg), or(&self.rate));
        if self.light == "on" {
            fp.push_str(" light");
        }
        fp
    }

    /// `build 34 (e0b6e2d)`, as the stamp says.
    pub(crate) fn label(&self) -> String {
        label(&self.build, &self.commit)
    }

    /// What makes two records one session: the build and the play's numbers (not the time: the
    /// same play is in two logs, with times a minute apart).
    pub(crate) fn key(&self) -> String {
        format!("{}|{}|{:.0}|{}|{}", self.label(), self.commit, self.world_s, self.over100, self.longest_ms)
    }

    /// One session's line exactly: [`Record::key`] and its time. Two sessions can share a key (two
    /// starts of a build that both ended before the world, all numbers 0); the questionnaire's
    /// answers go to the line of the session that just ended, never to an older one.
    pub(crate) fn session_id(&self) -> String {
        format!("{}|{}", self.key(), self.time)
    }

    pub(crate) fn to_line(&self) -> String {
        let mut f: Vec<(&str, String)> = vec![
            ("time", self.time.clone()),
            ("build", self.build.clone()),
            ("commit", self.commit.clone()),
            ("exe", self.exe.clone()),
            ("console", self.console.clone()),
            ("res", self.res.clone()),
            ("upscaler", self.upscaler.clone()),
            ("fg", self.fg.clone()),
            ("rate", self.rate.clone()),
            ("light", self.light.clone()),
            ("fp", self.fingerprint()),
            ("card", self.card.clone()),
            ("driver", self.driver.clone()),
            ("cpu", self.cpu.clone()),
            ("world_s", format!("{:.0}", self.world_s)),
            ("frames", self.frames.to_string()),
            ("avg_ms", format!("{:.2}", self.avg_ms)),
            ("fps", format!("{:.2}", self.fps)),
            ("long_pm", format!("{:.2}", self.long_pm)),
            ("over100", self.over100.to_string()),
            ("longest_ms", self.longest_ms.to_string()),
        ];
        if let Some(n) = self.shaders_start {
            f.push(("shaders_start", n.to_string()));
        }
        f.push(("end", self.end.word().to_owned()));
        f.push(("src", self.src.clone()));
        if let Some(r) = self.rating {
            f.push(("rating", r.to_string()));
        }
        if !self.problems.is_empty() {
            f.push(("problems", self.problems.join("|")));
        }
        if let Some(b) = self.froze {
            f.push(("froze", if b { "yes" } else { "no" }.to_owned()));
        }
        if !self.note.is_empty() {
            f.push(("note", self.note.clone()));
        }
        f.iter().map(|(k, v)| format!("{k}={}", clean(v))).collect::<Vec<_>>().join("\t")
    }

    pub(crate) fn from_line(line: &str) -> Option<Record> {
        let mut r = Record::default();
        let mut any = false;
        for part in line.trim_end_matches(['\r', '\n']).split('\t') {
            let Some((k, v)) = part.split_once('=') else { continue };
            any = true;
            let n = || v.parse::<f64>().unwrap_or(0.0);
            let u = || v.parse::<u64>().unwrap_or(0);
            match k {
                "time" => r.time = v.into(),
                "build" => r.build = v.into(),
                "commit" => r.commit = v.into(),
                "exe" => r.exe = v.into(),
                "console" => r.console = v.into(),
                "res" => r.res = v.into(),
                "upscaler" => r.upscaler = v.into(),
                "fg" => r.fg = v.into(),
                "rate" => r.rate = v.into(),
                "light" => r.light = v.into(),
                "card" => r.card = v.into(),
                "driver" => r.driver = v.into(),
                "cpu" => r.cpu = v.into(),
                "world_s" => r.world_s = n(),
                "frames" => r.frames = u(),
                "avg_ms" => r.avg_ms = n(),
                "fps" => r.fps = n(),
                "long_pm" => r.long_pm = n(),
                "over100" => r.over100 = u(),
                "longest_ms" => r.longest_ms = u(),
                "shaders_start" => r.shaders_start = v.parse().ok(),
                "end" => r.end = End::from_word(v),
                "src" => r.src = v.into(),
                "rating" => r.rating = v.parse().ok().filter(|n| (1..=5).contains(n)),
                "problems" => r.problems = v.split('|').filter(|s| !s.is_empty()).map(str::to_owned).collect(),
                "froze" => r.froze = match v {
                    "yes" => Some(true),
                    "no" => Some(false),
                    _ => None,
                },
                "note" => r.note = v.into(),
                _ => {}
            }
        }
        (any && !r.time.is_empty()).then_some(r)
    }
}

fn label(build: &str, commit: &str) -> String {
    if build == "?" {
        return "unknown build".to_owned();
    }
    match (build.is_empty(), commit.is_empty()) {
        (false, false) => format!("build {build} ({commit})"),
        (false, true) => format!("build {build}"),
        (true, false) => format!("unnumbered build ({commit})"),
        (true, true) => "unnumbered build".to_owned(),
    }
}

/// `build 34 (e0b6e2d)` and its two shorter forms, back into the build number and the commit.
pub(crate) fn split_stamp(stamp: &str) -> (String, String) {
    let commit = stamp.split_once('(').and_then(|(_, r)| r.split_once(')')).map(|(c, _)| c.trim().to_owned()).unwrap_or_default();
    let build = stamp
        .strip_prefix("build ")
        .map(|r| r.split([' ', '(', ';']).next().unwrap_or("").to_owned())
        .unwrap_or_default();
    (build, commit)
}

// ---------------------------------------------------------------------------------------------
// Reading a session's log
// ---------------------------------------------------------------------------------------------

/// What the caller knows that the log may not: the program, the time.
pub(crate) struct Context {
    /// The build stamp of the program that ran, when the log has no `summary:` line.
    pub stamp: String,
    pub exe: String,
    /// UTC, `2026-12-11T02:19:20Z`; empty: the log's last time stamp.
    pub time: String,
    pub src: &'static str,
}

/// The value of `key=` in a settings line: up to the next `,`, `;` or ` (`.
fn setting(line: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = line[from..].find(key) {
        let at = from + i;
        let before_ok = at == 0 || matches!(line.as_bytes()[at - 1], b' ' | b',' | b';' | b':');
        let rest = &line[at + key.len()..];
        if before_ok && let Some(v) = rest.strip_prefix('=') {
            let end = v.find([',', ';']).unwrap_or(v.len());
            let v = &v[..end];
            let v = v.split(" (").next().unwrap_or(v);
            return Some(v.trim().to_owned());
        }
        from = at + key.len();
    }
    None
}

/// `2560x1440` in `native 2560x1440`, or the text itself.
fn size_in(v: &str) -> String {
    v.split_whitespace()
        .find(|t| t.split_once('x').is_some_and(|(w, h)| !w.is_empty() && !h.is_empty() && w.bytes().all(|b| b.is_ascii_digit()) && h.bytes().all(|b| b.is_ascii_digit())))
        .unwrap_or(v)
        .to_owned()
}

/// The numbers of a `summary:` line.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct SummaryLine {
    pub build: String,
    pub commit: String,
    pub world_s: f64,
    pub avg_ms: f64,
    pub fps: f64,
    pub long_pm: f64,
    pub over100: u64,
    pub longest_ms: u64,
    pub still_compiling: Option<u64>,
}

/// Reads `summary: Mangrove build 34 (e0b6e2d); in the world 2882 s: 23.8 ms a frame (42.0 fps), 7
/// long frames a minute (over 50 ms), 37 over 100 ms, the longest 2816 ms; ...` (also inside
/// `---- ... ----`).
pub(crate) fn parse_summary(line: &str) -> Option<SummaryLine> {
    let at = line.find("summary: ")?;
    let line = &line[at + "summary: ".len()..];
    let (who, rest) = line.split_once("; in the world ")?;
    let (build, commit) = split_stamp(who.trim_start_matches("Mangrove ").trim_start_matches("larp ").trim());
    let (secs, rest) = rest.split_once(" s: ")?;
    let (ms, rest) = rest.split_once(" ms a frame (")?;
    let (fps, rest) = rest.split_once(" fps), ")?;
    let (long, rest) = rest.split_once(" long frames a minute")?;
    let over100 = rest.split_once("(over 50 ms), ")?.1.split_once(" over 100 ms")?.0;
    let longest = rest.split_once("the longest ")?.1.split_once(" ms")?.0;
    let still = rest.split_once("; ").map(|(_, r)| r).and_then(|r| {
        if r.starts_with("no shaders left") {
            Some(0)
        } else {
            r.split_once(" shaders still compiling").and_then(|(n, _)| n.trim().parse().ok())
        }
    });
    Some(SummaryLine {
        build,
        commit,
        world_s: secs.trim().parse().ok()?,
        avg_ms: ms.trim().parse().ok()?,
        fps: fps.trim().parse().ok()?,
        long_pm: long.trim().parse().ok()?,
        over100: over100.trim().parse().ok()?,
        longest_ms: longest.trim().parse().ok()?,
        still_compiling: still,
    })
}

fn last_time_stamp(text: &str) -> Option<String> {
    let mut last = None;
    for line in text.lines() {
        let l = crate::summary::plain(line);
        let b = l.as_bytes();
        if b.len() > 20 && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':' {
            last = Some(format!("{}Z", &l[..19]));
        }
    }
    last
}

/// The session a log tells of, or `None` when it tells of no session (no launcher line, no
/// summary: a log of something else).
pub(crate) fn from_log(text: &str, ctx: &Context) -> Option<Record> {
    let lines: Vec<String> = text.lines().map(crate::summary::plain).collect();
    let mut r = Record { exe: ctx.exe.clone(), src: ctx.src.to_owned(), ..Record::default() };
    let mut launcher_line = false;
    let mut exit_code: Option<Option<i64>> = None;
    for l in &lines {
        let l = l.as_str();
        if let Some(rest) = l.strip_prefix("PC scan: card: ") {
            r.card = rest.split(" (").next().unwrap_or(rest).trim().to_owned();
            if let Some((_, d)) = rest.split_once(", driver ") {
                r.driver = d.split([',', ';', ' ']).next().unwrap_or("").to_owned();
            }
        } else if let Some(rest) = l.strip_prefix("PC scan: CPU: ") {
            r.cpu = rest.split(':').next().unwrap_or(rest).trim().to_owned();
        } else if let Some(rest) = l.strip_prefix("Mangrove ")
            && let Some((head, root)) = rest.split_once(" in ")
            && r.exe.is_empty()
        {
            // `Mangrove 0.1.0 build 34 (e0b6e2d) in <folder>`: launcher.log's second line.
            if let Some((_, stamp)) = head.split_once(' ') {
                let (b, c) = split_stamp(stamp);
                if r.build.is_empty() {
                    r.build = b;
                    r.commit = c;
                }
            }
            r.exe = format!("{}\\mangrove.exe", root.trim().trim_end_matches('\\'));
        } else if l.starts_with("---- launcher: ") {
            launcher_line = true;
            if l.contains("Xbox Series S") {
                r.console = "S".into();
            } else if l.contains("Xbox Series X") {
                r.console = "X".into();
            }
            if let Some((_, rest)) = l.split_once("; card ")
                && r.card.is_empty()
            {
                r.card = rest.split(';').next().unwrap_or("").trim().to_owned();
            }
            exit_code = Some(parse_exit(l));
        } else if (l.starts_with("exit Some(") || l.starts_with("exit None")) && exit_code.is_none() {
            exit_code = Some(parse_exit(l));
        } else if l.starts_with("game: ") && r.console.is_empty() {
            if l.ends_with("Series S") {
                r.console = "S".into();
            } else if l.ends_with("Series X") {
                r.console = "X".into();
            }
        } else if l.contains("options set: ") && l.starts_with("settings ") {
            let up = setting(l, "upscaler_mode").or_else(|| setting(l, "upscaler"));
            r.upscaler = up.unwrap_or_default();
            r.fg = setting(l, "frame_generation").unwrap_or_default();
            r.rate = setting(l, "frame_rate").map(|v| size_in(&v)).unwrap_or_default();
            r.res = setting(l, "resolution").map(|v| size_in(&v)).unwrap_or_default();
        } else if let Some((_, v)) = l.split_once("light mode: ") {
            let v = v.split_whitespace().next().unwrap_or("");
            if v == "on" || v == "off" {
                r.light = v.to_owned();
            }
        } else if r.shaders_start.is_none() && l.contains(" draws/frame") && l.contains(" being made)") {
            r.shaders_start = number_before_made(l);
        }
    }
    // The play's numbers: the log's own summary line, else made from its frame lines.
    let own = lines.iter().rev().find_map(|l| parse_summary(l));
    let made = || {
        let sum = crate::summary::of_log(text);
        let stamp = if ctx.stamp.is_empty() { "build ?" } else { ctx.stamp.as_str() };
        sum.line(stamp).and_then(|l| parse_summary(&l))
    };
    let sum = own.or_else(made);
    if sum.is_none() && !launcher_line {
        return None;
    }
    if let Some(s) = &sum {
        if !s.build.is_empty() || !s.commit.is_empty() {
            r.build = s.build.clone();
            r.commit = s.commit.clone();
        }
        r.world_s = s.world_s;
        r.avg_ms = s.avg_ms;
        r.fps = s.fps;
        r.frames = (s.world_s * 1000.0 / s.avg_ms.max(0.001)).round() as u64;
        r.long_pm = s.long_pm;
        r.over100 = s.over100;
        r.longest_ms = s.longest_ms;
    }
    if r.build.is_empty() && r.commit.is_empty() {
        let (b, c) = split_stamp(&ctx.stamp);
        r.build = b;
        r.commit = c;
    }
    r.end = match exit_code {
        Some(code) => End::of_code(code),
        None => End::Unknown,
    };
    r.time = if ctx.time.is_empty() { last_time_stamp(text).unwrap_or_default() } else { ctx.time.clone() };
    Some(r)
}

/// `exit Some(-2005270523)` or `exit None` in a line.
fn parse_exit(l: &str) -> Option<i64> {
    let at = l.rfind("exit ")?;
    let rest = &l[at + 5..];
    let n = rest.strip_prefix("Some(")?.split(')').next()?;
    n.trim().parse().ok()
}

fn number_before_made(l: &str) -> Option<u64> {
    let head = &l[..l.find(" being made)")?];
    let d = head.len() - head.bytes().rev().take_while(u8::is_ascii_digit).count();
    head[d..].parse().ok()
}

// ---------------------------------------------------------------------------------------------
// The file
// ---------------------------------------------------------------------------------------------

/// `%LOCALAPPDATA%\mangrove\history.tsv`.
pub(crate) fn history_path() -> Option<PathBuf> {
    std::env::var_os("LARP_HISTORY_FILE")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("mangrove").join("history.tsv")))
}

pub(crate) fn load_from(path: &Path) -> Vec<Record> {
    let text = std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    text.lines().filter_map(Record::from_line).collect()
}

/// Every record of the history file, oldest first as written.
pub(crate) fn load() -> Vec<Record> {
    history_path().map(|p| load_from(&p)).unwrap_or_default()
}

/// Adds `records` to the file at `path` that it does not have yet (by [`Record::key`]); how many.
pub(crate) fn append_to(path: &Path, records: &[Record]) -> usize {
    let have: std::collections::HashSet<String> = load_from(path).iter().map(Record::key).collect();
    let mut seen = have;
    let fresh: Vec<&Record> = records.iter().filter(|r| seen.insert(r.key())).collect();
    append_lines(path, &fresh)
}

/// Adds `records` to the file at `path` as they are (no look for twins); how many.
fn append_lines(path: &Path, fresh: &[&Record]) -> usize {
    use std::io::Write;
    if fresh.is_empty() {
        return 0;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) else { return 0 };
    let mut n = 0;
    for r in fresh {
        if writeln!(f, "{}", r.to_line()).is_ok() {
            n += 1;
        }
    }
    n
}

/// The session logs of a game's logs folder, as records: the same play in two files is one record
/// that has what both have (`launcher.log` has the program's folder, `play.log` the settings).
pub(crate) fn from_logs_folder(logs: &Path) -> Vec<Record> {
    let mut by_key: Vec<Record> = Vec::new();
    for name in ["play.log", "play-prev.log", "launcher.log"] {
        let path = logs.join(name);
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok().map(utc).unwrap_or_default();
        let ctx = Context { stamp: String::new(), exe: String::new(), time: String::new(), src: "seed" };
        let Some(mut r) = from_log(&text, &ctx) else { continue };
        if r.time.is_empty() {
            r.time = mtime;
        }
        match by_key.iter_mut().find(|o| o.key() == r.key()) {
            Some(o) => merge(o, &r),
            None => by_key.push(r),
        }
    }
    by_key
}

/// Fills what `a` lacks from `b`.
fn merge(a: &mut Record, b: &Record) {
    for (x, y) in [
        (&mut a.exe, &b.exe),
        (&mut a.console, &b.console),
        (&mut a.res, &b.res),
        (&mut a.upscaler, &b.upscaler),
        (&mut a.fg, &b.fg),
        (&mut a.rate, &b.rate),
        (&mut a.light, &b.light),
        (&mut a.card, &b.card),
        (&mut a.driver, &b.driver),
        (&mut a.cpu, &b.cpu),
    ] {
        if x.is_empty() {
            x.clone_from(y);
        }
    }
    if a.shaders_start.is_none() {
        a.shaders_start = b.shaders_start;
    }
    if a.end == End::Unknown {
        a.end = b.end;
    }
}

/// The game's logs seeded into the history file; how many records were new. Safe to repeat.
pub(crate) fn seed(logs: &Path) -> usize {
    match history_path() {
        Some(p) => append_to(&p, &from_logs_folder(logs)),
        None => 0,
    }
}

/// The session that just ended, from `log` (the game's log with the launcher's lines and summary
/// at its end), appended to the history. The first time, the earlier logs of the folder go in
/// first. `play.rs` calls this after the `summary:` line is in the log; it says what it did, in a
/// line for the launcher's log.
pub(crate) fn record_session(log: &Path, logs: &Path, exe: &Path) -> String {
    record_session_rec(log, logs, exe).0
}

/// [`record_session`] and the record it made (for the questionnaire after the run).
pub(crate) fn record_session_rec(log: &Path, logs: &Path, exe: &Path) -> (String, Option<Record>) {
    let Some(path) = history_path() else { return ("history: no place for it (no LOCALAPPDATA)".into(), None) };
    let first = !path.exists();
    let Ok(bytes) = std::fs::read(log) else { return (format!("history: {} not read", log.display()), None) };
    let ctx = Context { stamp: crate::summary::build_stamp(), exe: exe.to_string_lossy().into_owned(), time: utc(SystemTime::now()), src: "live" };
    // This session first, with its program and time: its twins in the logs are then duplicates.
    let record = from_log(&String::from_utf8_lossy(&bytes), &ctx);
    // A session that just ended is always a new one, even with the key of an earlier one (two
    // starts that both ended before the world): it is added as it is.
    let added = match &record {
        Some(r) => append_lines(&path, &[r]),
        None => 0,
    };
    let seeded = if first { append_to(&path, &from_logs_folder(logs)) } else { 0 };
    let earlier = if first { format!(" ({seeded} earlier ones from the logs)") } else { String::new() };
    (format!("history: {added} session added to {}{earlier}", path.display()), record)
}

// ---------------------------------------------------------------------------------------------
// The questionnaire after a run
// ---------------------------------------------------------------------------------------------

/// The picture problems the questionnaire offers: the stored word and the text shown.
pub(crate) const PROBLEMS: [(&str, &str); 6] = [
    ("flicker", "Flicker or blinking"),
    ("banding", "Banding"),
    ("popin", "Pop-in"),
    ("missing", "Black or missing objects"),
    ("shadow_lag", "Shadow lag"),
    ("blurry", "Blurry"),
];

/// A player's answers about one run.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Survey {
    /// 1 to 5, `None`: not answered.
    pub rating: Option<u8>,
    pub problems: Vec<String>,
    pub froze: Option<bool>,
    pub note: String,
}

impl Survey {
    /// The answers as the fields of a history line.
    fn fields(&self) -> Vec<(&'static str, String)> {
        let mut f = Vec::new();
        if let Some(r) = self.rating {
            f.push(("rating", r.to_string()));
        }
        if !self.problems.is_empty() {
            f.push(("problems", self.problems.join("|")));
        }
        if let Some(b) = self.froze {
            f.push(("froze", if b { "yes" } else { "no" }.to_owned()));
        }
        let note = clean(&self.note).replace('|', "/");
        if !note.is_empty() {
            f.push(("note", note));
        }
        f
    }
}

/// Puts `answers` on the line of the session `key` ([`Record::session_id`]) in the history at `path`:
/// its earlier answers are replaced, every other field and line stays. `false`: no such session
/// or the file could not be written.
pub(crate) fn set_survey(path: &Path, key: &str, answers: &Survey) -> bool {
    let Ok(bytes) = std::fs::read(path) else { return false };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let Some(i) = lines.iter().rposition(|l| Record::from_line(l).is_some_and(|r| r.session_id() == key)) else { return false };
    let mut parts: Vec<String> = lines[i].split('\t').filter(|p| !matches!(p.split_once('=').map(|(k, _)| k), Some("rating" | "problems" | "froze" | "note"))).map(str::to_owned).collect();
    parts.extend(answers.fields().into_iter().map(|(k, v)| format!("{k}={v}")));
    lines[i] = parts.join("\t");
    let tmp = path.with_extension("tsv.new");
    std::fs::write(&tmp, lines.join("\n") + "\n").is_ok() && std::fs::rename(&tmp, path).is_ok()
}

/// The UTC time as `2026-12-11T02:19:26Z`.
pub(crate) fn utc(time: SystemTime) -> String {
    let secs = time.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

// ---------------------------------------------------------------------------------------------
// Numbers per build
// ---------------------------------------------------------------------------------------------

/// A session with less time in the world than this has no frame numbers worth a median (it still
/// counts as a session, and its end counts).
pub(crate) const MIN_WORLD_S: f64 = 120.0;
/// Fewer sessions than this, or less play than [`SMALL_HOURS`], is a small sample.
pub(crate) const SMALL_SESSIONS: usize = 3;
pub(crate) const SMALL_HOURS: f64 = 1.0;

/// The numbers of a set of sessions.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Agg {
    pub sessions: usize,
    /// Sessions with frame numbers (at least [`MIN_WORLD_S`] in the world).
    pub played: usize,
    pub hours: f64,
    /// Medians over the sessions' averages.
    pub median_ms: Option<f64>,
    pub median_fps: Option<f64>,
    /// Frames over 50 ms a minute, over the time in the world.
    pub long_pm: Option<f64>,
    /// Frames over 100 ms an hour.
    pub over100_ph: Option<f64>,
    pub crashes: usize,
    pub removals: usize,
    pub killed: usize,
    pub last: String,
    /// Sessions the player rated, and the average of their ratings.
    pub rated: usize,
    pub rating: Option<f64>,
    /// The problems reported, how many sessions named each (most first).
    pub problems: Vec<(String, usize)>,
}

impl Agg {
    pub(crate) fn small(&self) -> bool {
        self.played < SMALL_SESSIONS || self.hours < SMALL_HOURS
    }
}

pub(crate) fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

pub(crate) fn aggregate(rs: &[&Record]) -> Agg {
    let timed: Vec<&&Record> = rs.iter().filter(|r| r.world_s >= MIN_WORLD_S && r.avg_ms > 0.0).collect();
    let secs: f64 = timed.iter().map(|r| r.world_s).sum();
    let mut ms: Vec<f64> = timed.iter().map(|r| r.avg_ms).collect();
    let mut fps: Vec<f64> = timed.iter().map(|r| r.fps).collect();
    let long = timed.iter().map(|r| r.long_pm * r.world_s).sum::<f64>();
    let over = timed.iter().map(|r| r.over100).sum::<u64>() as f64;
    let ratings: Vec<f64> = rs.iter().filter_map(|r| r.rating).map(f64::from).collect();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for p in rs.iter().flat_map(|r| r.problems.iter()) {
        *counts.entry(p.as_str()).or_default() += 1;
    }
    let mut problems: Vec<(String, usize)> = counts.into_iter().map(|(k, n)| (k.to_owned(), n)).collect();
    problems.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Agg {
        sessions: rs.len(),
        played: timed.len(),
        hours: rs.iter().map(|r| r.world_s).sum::<f64>() / 3600.0,
        median_ms: median(&mut ms),
        median_fps: median(&mut fps),
        long_pm: (secs > 0.0).then(|| long / secs),
        over100_ph: (secs > 0.0).then(|| over / (secs / 3600.0)),
        crashes: rs.iter().filter(|r| r.end == End::Crash).count(),
        removals: rs.iter().filter(|r| r.end == End::Removed).count(),
        killed: rs.iter().filter(|r| r.end == End::Killed).count(),
        last: rs.iter().map(|r| r.time.as_str()).max().unwrap_or("").to_owned(),
        rated: ratings.len(),
        rating: (!ratings.is_empty()).then(|| ratings.iter().sum::<f64>() / ratings.len() as f64),
        problems,
    }
}

/// One build's numbers, overall and per console and settings fingerprint.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BuildStats {
    pub build: String,
    pub commit: String,
    pub all: Agg,
    /// `(console, fingerprint)` with its numbers, the most played first.
    pub groups: Vec<((String, String), Agg)>,
}

impl BuildStats {
    pub(crate) fn label(&self) -> String {
        label(&self.build, &self.commit)
    }
}

/// The numbers per build, the newest build first (by the last session, then the build number).
pub(crate) fn per_build(records: &[Record]) -> Vec<BuildStats> {
    let mut by: BTreeMap<(String, String), Vec<&Record>> = BTreeMap::new();
    for r in records {
        by.entry((r.build.clone(), r.commit.clone())).or_default().push(r);
    }
    let mut out: Vec<BuildStats> = by
        .into_iter()
        .map(|((build, commit), rs)| {
            let mut g: BTreeMap<(String, String), Vec<&Record>> = BTreeMap::new();
            for r in &rs {
                g.entry((r.console.clone(), r.fingerprint())).or_default().push(r);
            }
            let mut groups: Vec<_> = g.into_iter().map(|(k, v)| (k, aggregate(&v))).collect();
            groups.sort_by(|a, b| b.1.hours.total_cmp(&a.1.hours));
            BuildStats { build, commit, all: aggregate(&rs), groups }
        })
        .collect();
    out.sort_by(|a, b| {
        let n = |s: &BuildStats| s.build.parse::<u64>().unwrap_or(0);
        n(b).cmp(&n(a)).then_with(|| b.all.last.cmp(&a.all.last))
    });
    out
}

fn f1(v: Option<f64>) -> String {
    v.map_or("-".to_owned(), |v| format!("{v:.1}"))
}

fn hours(h: f64) -> String {
    if h < 1.0 { format!("{:.0} min", h * 60.0) } else { format!("{h:.1} h") }
}

/// The columns of [`table_rows`].
pub(crate) const HEADERS: [&str; 12] = [
    "Build", "Settings", "Sessions", "Played", "Median fps", "Median ms", "Long/min", ">100 ms/h", "Crashes", "Device lost", "Rating", "Problems",
];

/// `flicker 2, banding 1` (the stored words), or `-`.
pub(crate) fn problems_text(p: &[(String, usize)]) -> String {
    if p.is_empty() {
        return "-".to_owned();
    }
    p.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")
}

fn row(name: String, settings: String, a: &Agg) -> Vec<String> {
    vec![
        if a.small() && a.sessions > 0 && !name.is_empty() { format!("{name} (few)") } else { name },
        settings,
        a.sessions.to_string(),
        hours(a.hours),
        f1(a.median_fps),
        f1(a.median_ms),
        f1(a.long_pm),
        f1(a.over100_ph),
        a.crashes.to_string(),
        a.removals.to_string(),
        a.rating.map_or("-".to_owned(), |r| format!("{r:.1} ({})", a.rated)),
        problems_text(&a.problems),
    ]
}

/// Plain text rows for a table under [`HEADERS`]: per build one row for everything ("all
/// settings") and one per console and settings fingerprint (the build's name left empty after
/// the first). "(few)" after a name: a small sample.
pub(crate) fn table_rows(stats: &[BuildStats]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for s in stats {
        rows.push(row(s.label(), "all settings".to_owned(), &s.all));
        if s.groups.len() > 1 || s.groups.iter().any(|(k, _)| k.1.contains('?')) {
            for ((console, fp), a) in &s.groups {
                rows.push(row(String::new(), format!("{}{fp}", if console.is_empty() { String::new() } else { format!("Series {console}: ") }), a));
            }
        } else if let Some(((console, fp), _)) = s.groups.first() {
            let last = rows.len() - 1;
            rows[last][1] = format!("{}{fp}", if console.is_empty() { String::new() } else { format!("Series {console}: ") });
        }
    }
    rows
}

/// One line of a comparison.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompareRow {
    pub metric: &'static str,
    pub a: String,
    pub b: String,
    /// `b` against `a`, in words (`+4.2 fps`, `-12 %`).
    pub delta: String,
    /// `Some(true)`: `b` is better.
    pub b_better: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Comparison {
    pub a: String,
    pub b: String,
    /// The settings the numbers are of, or "all settings" when no group is shared.
    pub settings: String,
    pub rows: Vec<CompareRow>,
    pub notes: Vec<String>,
}

/// `a` and `b` (a [`BuildStats::label`]) side by side. Only sessions with the same console and
/// settings are comparable: the group both have the most play in; with none shared, everything,
/// with a note.
pub(crate) fn compare(stats: &[BuildStats], a: &str, b: &str) -> Option<Comparison> {
    let sa = stats.iter().find(|s| s.label() == a)?;
    let sb = stats.iter().find(|s| s.label() == b)?;
    let mut notes = Vec::new();
    let shared = sa
        .groups
        .iter()
        .filter_map(|(k, x)| sb.groups.iter().find(|(k2, _)| k2 == k).map(|(_, y)| (k, x, y)))
        .max_by(|p, q| p.1.hours.min(p.2.hours).total_cmp(&q.1.hours.min(q.2.hours)));
    let (settings, x, y) = match shared {
        Some((k, x, y)) => (format!("{}{}", if k.0.is_empty() { String::new() } else { format!("Series {}: ", k.0) }, k.1), x, y),
        None => {
            notes.push("No settings in common: the two builds were played with other settings, so the difference may not be the build's.".to_owned());
            ("all settings".to_owned(), &sa.all, &sb.all)
        }
    };
    for (name, g) in [(a, x), (b, y)] {
        if g.played == 0 {
            notes.push(format!("{name}: no session with {MIN_WORLD_S:.0} s in the world: no frame numbers."));
        } else if g.small() {
            notes.push(format!("{name}: small sample ({} sessions, {}): treat the difference with care.", g.played, hours(g.hours)));
        }
    }
    let m = |metric, va: Option<f64>, vb: Option<f64>, higher_is_better: bool, unit: &str| {
        let (da, db) = match (va, vb) {
            (Some(p), Some(q)) => (p, q),
            _ => return CompareRow { metric, a: f1(va), b: f1(vb), delta: "-".into(), b_better: None },
        };
        let d = db - da;
        let pct = if da.abs() > f64::EPSILON { format!(", {:+.0} %", d / da * 100.0) } else { String::new() };
        CompareRow {
            metric,
            a: f1(va),
            b: f1(vb),
            delta: format!("{d:+.1}{unit}{pct}"),
            b_better: (d.abs() > 1e-9).then_some((d > 0.0) == higher_is_better),
        }
    };
    let rows = vec![
        m("Median fps", x.median_fps, y.median_fps, true, " fps"),
        m("Median frame ms", x.median_ms, y.median_ms, false, " ms"),
        m("Long frames a minute", x.long_pm, y.long_pm, false, ""),
        m(">100 ms an hour", x.over100_ph, y.over100_ph, false, ""),
        m("Crashes", Some(x.crashes as f64), Some(y.crashes as f64), false, ""),
        m("Device lost", Some(x.removals as f64), Some(y.removals as f64), false, ""),
        m("Sessions", Some(x.sessions as f64), Some(y.sessions as f64), true, ""),
        m("Hours", Some(x.hours), Some(y.hours), true, " h"),
    ];
    Some(Comparison { a: a.to_owned(), b: b.to_owned(), settings, rows, notes })
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // Lines as the launcher logs them (a real session of 12-11), paths scrubbed.
    const LAUNCHER_LOG: &str = "\
logs: C:\\Games\\Game\\mangrove-logs (the game's folder)
Mangrove 0.1.0 build 34 (e0b6e2d) in C:\\Games\\Game\\mangrove
dialogs: shown
PC scan: card: NVIDIA GeForce RTX 5080 (NVIDIA, RTX 50 series), 15977 MB of its own, the system's budget 15209 MB, driver 621.01
PC scan: CPU: AMD Ryzen 7 9800X3D 8-Core Processor: 8 cores, 16 logical processors; one kind of core; L3: 96 MB for 16 logical
log: C:\\Games\\Game\\mangrove-logs\\play.log
summary: Mangrove build 34 (e0b6e2d); in the world 2882 s: 23.8 ms a frame (42.0 fps), 7 long frames a minute (over 50 ms), 37 over 100 ms, the longest 2816 ms; no shaders left to compile at the end
exit Some(0) after 2987 s
";

    const PLAY_LOG: &str = "\
PC scan: card: NVIDIA GeForce RTX 5080 (NVIDIA, RTX 50 series), 15977 MB of its own, the system's budget 15209 MB, driver 621.01
PC scan: CPU: AMD Ryzen 7 9800X3D 8-Core Processor: 8 cores, 16 logical processors; one kind of core; L3: 96 MB for 16 logical
\u{1b}[2m2026-12-11T02:19:20.677931Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mlarp_hle::light\u{1b}[0m\u{1b}[2m:\u{1b}[0m light mode: off
settings       C:\\Users\\someone\\AppData\\Local\\mangrove\\data\\7952987A\\settings.ini: 7 of 110 options set: upscaler_mode=balanced, frame_generation=3x, desired_fps=60, water_reflection_res_y=1024; fixed by the environment: resolution=native 2560x1440 (screen 2560x1440) (LARP_RESOLUTION), frame_rate=120 (LARP_FRAME_RATE)
\u{1b}[2m2026-12-11T02:19:32.068819Z\u{1b}[0m INFO larp_gpu::host: 69.1 fps, 14.5 ms/frame (0.1 ms preparing), 1 draws/frame; dropped per frame: 0 without a host pipeline (40469 being made), 0 indirect executions
---- launcher: Xbox Series X; card NVIDIA GeForce RTX 5080 15977 MB; auto settings none; game program C:\\Games\\Game\\mangrove-run\\mangrove-game.exe; played 2987 s; exit Some(0) ----
---- summary: Mangrove build 34 (e0b6e2d); in the world 2882 s: 23.8 ms a frame (42.0 fps), 7 long frames a minute (over 50 ms), 37 over 100 ms, the longest 2816 ms; no shaders left to compile at the end ----
";

    const REMOVED: &str = "summary: Mangrove build 33 (cafe123); in the world 640 s: 31.2 ms a frame (32.1 fps), 12 long frames a minute (over 50 ms), 5 over 100 ms, the longest 420 ms; 8812 shaders still compiling at the end
---- launcher: Xbox Series S; card NVIDIA GeForce RTX 4060 8188 MB; played 650 s; exit Some(-2005270523) ----";

    fn ctx(stamp: &str) -> Context {
        Context { stamp: stamp.into(), exe: String::new(), time: String::new(), src: "seed" }
    }

    #[test]
    fn a_summary_line_is_read_back() {
        let s = parse_summary("---- summary: Mangrove build 33 (cafe123); in the world 640 s: 31.2 ms a frame (32.1 fps), 12 long frames a minute (over 50 ms), 5 over 100 ms, the longest 420 ms; 8812 shaders still compiling at the end ----").unwrap();
        assert_eq!(
            s,
            SummaryLine {
                build: "33".into(),
                commit: "cafe123".into(),
                world_s: 640.0,
                avg_ms: 31.2,
                fps: 32.1,
                long_pm: 12.0,
                over100: 5,
                longest_ms: 420,
                still_compiling: Some(8812)
            }
        );
        let t = parse_summary("summary: Mangrove unnumbered build; in the world 90 s: 16.7 ms a frame (60.0 fps), 0 long frames a minute (over 50 ms), 0 over 100 ms, the longest 31 ms").unwrap();
        assert_eq!((t.build.as_str(), t.commit.as_str(), t.still_compiling), ("", "", None));
        assert!(parse_summary("exit Some(0) after 12 s").is_none());
    }

    #[test]
    fn the_launchers_log_makes_a_record() {
        let r = from_log(LAUNCHER_LOG, &ctx("")).unwrap();
        assert_eq!((r.build.as_str(), r.commit.as_str()), ("34", "e0b6e2d"));
        assert_eq!(r.exe, "C:\\Games\\Game\\mangrove\\mangrove.exe");
        assert_eq!((r.card.as_str(), r.driver.as_str()), ("NVIDIA GeForce RTX 5080", "621.01"));
        assert_eq!(r.cpu, "AMD Ryzen 7 9800X3D 8-Core Processor");
        assert_eq!((r.world_s, r.avg_ms, r.over100, r.longest_ms), (2882.0, 23.8, 37, 2816));
        assert_eq!(r.end, End::Exit);
        assert_eq!(r.frames, 121_092);
    }

    #[test]
    fn the_games_log_has_the_settings() {
        let r = from_log(PLAY_LOG, &ctx("build 34 (e0b6e2d)")).unwrap();
        assert_eq!((r.console.as_str(), r.res.as_str(), r.upscaler.as_str(), r.fg.as_str(), r.rate.as_str(), r.light.as_str()), ("X", "2560x1440", "balanced", "3x", "120", "off"));
        assert_eq!(r.fingerprint(), "2560x1440 balanced fg 3x cap 120");
        assert_eq!(r.shaders_start, Some(40469));
        assert_eq!(r.time, "2026-12-11T02:19:32Z");
        assert_eq!(r.end, End::Exit);
    }

    #[test]
    fn device_removed_and_the_other_ends() {
        let r = from_log(REMOVED, &ctx("")).unwrap();
        assert_eq!((r.end, r.console.as_str(), r.card.as_str()), (End::Removed, "S", "NVIDIA GeForce RTX 4060 8188 MB"));
        assert_eq!(End::of_code(Some(0)), End::Exit);
        assert_eq!(End::of_code(Some(-1073741819)), End::Crash);
        assert_eq!(End::of_code(Some(1)), End::Killed);
        assert_eq!(End::of_code(None), End::Killed);
        assert!(from_log("nothing of a session\n", &ctx("")).is_none());
    }

    #[test]
    fn the_line_round_trips() {
        let mut r = from_log(PLAY_LOG, &ctx("build 34 (e0b6e2d)")).unwrap();
        r.exe = "C:\\Games\\Game\\mangrove\\mangrove.exe".into();
        r.cpu = "A\tB".into();
        let line = r.to_line();
        assert!(!line.contains('\n') && line.split('\t').count() > 20);
        let back = Record::from_line(&line).unwrap();
        r.cpu = "A B".into();
        assert_eq!(back, r);
        assert!(Record::from_line("garbage").is_none());
    }

    #[test]
    fn the_same_play_in_two_logs_is_one_record() {
        let dir = std::env::temp_dir().join(format!("mangrove-history-{}", std::process::id()));
        let logs = dir.join("logs");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("play.log"), PLAY_LOG).unwrap();
        std::fs::write(logs.join("launcher.log"), LAUNCHER_LOG).unwrap();
        std::fs::write(logs.join("play-prev.log"), REMOVED).unwrap();
        let rs = from_logs_folder(&logs);
        assert_eq!(rs.len(), 2);
        let a = rs.iter().find(|r| r.build == "34").unwrap();
        // The settings of play.log and the folder of launcher.log.
        assert_eq!((a.res.as_str(), a.exe.as_str()), ("2560x1440", "C:\\Games\\Game\\mangrove\\mangrove.exe"));
        let file = dir.join("history.tsv");
        assert_eq!(append_to(&file, &rs), 2);
        assert_eq!(append_to(&file, &rs), 0);
        assert_eq!(load_from(&file).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rec(build: &str, console: &str, fps: f64, world_s: f64, over100: u64, end: End) -> Record {
        Record {
            time: format!("2026-12-11T0{}:00:00Z", build.len()),
            build: build.into(),
            commit: "abc".into(),
            console: console.into(),
            res: "2560x1440".into(),
            upscaler: "balanced".into(),
            fg: "3x".into(),
            rate: "120".into(),
            world_s,
            avg_ms: 1000.0 / fps,
            fps,
            long_pm: 6.0,
            over100,
            end,
            ..Record::default()
        }
    }

    #[test]
    fn the_median_is_the_middle() {
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&mut [4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(&mut []), None);
    }

    #[test]
    fn numbers_per_build_and_settings() {
        let mut other = rec("34", "S", 25.0, 1800.0, 0, End::Exit);
        other.upscaler = "quality".into();
        let rs = vec![
            rec("34", "X", 40.0, 3600.0, 10, End::Exit),
            rec("34", "X", 50.0, 3600.0, 20, End::Removed),
            rec("34", "X", 30.0, 3600.0, 30, End::Crash),
            // Too short for frame numbers, still a session and a crash.
            rec("34", "X", 5.0, 30.0, 0, End::Crash),
            other,
            rec("33", "X", 35.0, 600.0, 50, End::Exit),
        ];
        let st = per_build(&rs);
        assert_eq!(st.iter().map(|s| s.build.as_str()).collect::<Vec<_>>(), ["34", "33"]);
        let b = &st[0];
        assert_eq!((b.all.sessions, b.all.played, b.all.crashes, b.all.removals), (5, 4, 2, 1));
        assert_eq!(b.all.median_fps, Some(35.0));
        assert!((b.all.hours - (3.0 * 3600.0 + 30.0 + 1800.0) / 3600.0).abs() < 1e-9);
        assert!((b.all.over100_ph.unwrap() - 60.0 / ((3.0 * 3600.0 + 1800.0) / 3600.0)).abs() < 1e-9);
        assert_eq!(b.groups.len(), 2);
        assert_eq!(b.groups[0].0, ("X".to_owned(), "2560x1440 balanced fg 3x cap 120".to_owned()));
        assert_eq!(b.groups[0].1.sessions, 4);
        assert!(!b.groups[0].1.small() || b.groups[0].1.played < 3);
        assert!(st[1].all.small());
        let rows = table_rows(&st);
        assert_eq!(rows[0].len(), HEADERS.len());
        assert!(rows.iter().any(|r| r[0] == "build 33 (abc) (few)"));
    }

    #[test]
    fn comparing_two_builds_in_the_shared_settings() {
        let rs = vec![
            rec("34", "X", 40.0, 3600.0, 10, End::Exit),
            rec("34", "X", 44.0, 3600.0, 10, End::Exit),
            rec("34", "X", 42.0, 3600.0, 10, End::Exit),
            rec("35", "X", 50.0, 600.0, 2, End::Exit),
        ];
        let st = per_build(&rs);
        let c = compare(&st, "build 34 (abc)", "build 35 (abc)").unwrap();
        assert_eq!(c.settings, "Series X: 2560x1440 balanced fg 3x cap 120");
        assert_eq!(c.rows[0].delta, "+8.0 fps, +19 %");
        assert_eq!(c.rows[0].b_better, Some(true));
        assert!(c.notes.iter().any(|n| n.starts_with("build 35 (abc): no session with 120 s") || n.contains("small sample")), "{:?}", c.notes);
        // Another console: nothing shared.
        let mut s = rec("36", "S", 30.0, 3600.0, 1, End::Exit);
        s.upscaler = "performance".into();
        let st = per_build(&[rs[0].clone(), s]);
        let c = compare(&st, "build 34 (abc)", "build 36 (abc)").unwrap();
        assert!(c.notes[0].starts_with("No settings in common"));
        assert!(compare(&st, "build 1", "build 36 (abc)").is_none());
    }

    fn rec_at(time: &str, world: f64) -> Record {
        Record { time: time.into(), build: "34".into(), commit: "abc".into(), world_s: world, avg_ms: 20.0, fps: 50.0, ..Record::default() }
    }

    #[test]
    fn answers_survive_the_line_and_stay_apart_from_the_numbers() {
        let mut r = rec_at("2026-12-11T01:00:00Z", 600.0);
        r.rating = Some(4);
        r.problems = vec!["flicker".into(), "banding".into()];
        r.froze = Some(false);
        r.note = "sky was fine".into();
        let line = r.to_line();
        assert!(line.contains("\trating=4\t") && line.contains("problems=flicker|banding"), "{line}");
        let back = Record::from_line(&line).unwrap();
        assert_eq!(back, r);
        // The answers are not part of what makes two records one session.
        assert_eq!(back.key(), rec_at("2026-12-11T01:00:00Z", 600.0).key());
        // A rating outside 1 to 5 is not an answer.
        assert_eq!(Record::from_line(&line.replace("rating=4", "rating=9")).unwrap().rating, None);
    }

    #[test]
    fn answers_are_stored_on_their_sessions_line_only() {
        let dir = std::env::temp_dir().join(format!("mangrove-survey-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("history.tsv");
        let (a, b) = (rec_at("2026-12-11T01:00:00Z", 600.0), rec_at("2026-12-11T02:00:00Z", 900.0));
        assert_eq!(append_to(&path, &[a.clone(), b.clone()]), 2);
        let first = Survey { rating: Some(2), problems: vec!["popin".into()], froze: Some(true), note: "tab\tand | bar".into() };
        assert!(set_survey(&path, &b.session_id(), &first));
        // Answering again replaces the earlier answers.
        let second = Survey { rating: Some(5), problems: vec![], froze: Some(false), note: String::new() };
        assert!(set_survey(&path, &b.session_id(), &second));
        let got = load_from(&path);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].rating, None);
        assert_eq!((got[1].rating, got[1].froze, got[1].problems.len()), (Some(5), Some(false), 0));
        assert_eq!(got[1].fps, 50.0);
        assert!(!set_survey(&path, "no|such|session|0|0", &first));
        // The first answers' note had a tab and a bar: one field, no extra columns.
        assert!(set_survey(&path, &a.session_id(), &first));
        let again = load_from(&path);
        assert_eq!(again[0].note, "tab and / bar");
        assert_eq!(again[0].problems, vec!["popin".to_owned()]);
        // Two sessions with one key (both ended before the world): the answers go to the one
        // named by its time, the newer one is not lost nor answered for the older.
        let (c, d) = (rec_at("2026-12-11T03:00:00Z", 0.0), rec_at("2026-12-11T04:00:00Z", 0.0));
        assert_eq!(c.key(), d.key());
        assert_eq!(append_lines(&path, &[&c]) + append_lines(&path, &[&d]), 2);
        assert!(set_survey(&path, &c.session_id(), &second));
        let last = load_from(&path);
        assert_eq!(last.len(), 4);
        assert_eq!((last[2].rating, last[3].rating), (Some(5), None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ratings_and_problems_are_averaged_and_counted_per_build() {
        let mut v = Vec::new();
        for (i, (rating, problems)) in [(Some(5), vec!["flicker"]), (Some(2), vec!["flicker", "banding"]), (None, vec![])].into_iter().enumerate() {
            let mut r = rec_at(&format!("2026-12-11T0{i}:00:00Z"), 600.0 + i as f64);
            r.rating = rating;
            r.problems = problems.into_iter().map(str::to_owned).collect();
            v.push(r);
        }
        let stats = per_build(&v);
        let a = &stats[0].all;
        assert_eq!((a.sessions, a.rated), (3, 2));
        assert!((a.rating.unwrap() - 3.5).abs() < 1e-9);
        assert_eq!(a.problems, vec![("flicker".to_owned(), 2), ("banding".to_owned(), 1)]);
        let rows = table_rows(&stats);
        assert_eq!(rows[0][10], "3.5 (2)");
        assert_eq!(rows[0][11], "flicker 2, banding 1");
        // A build nobody answered for shows dashes.
        let plain = table_rows(&per_build(&[rec_at("2026-12-11T09:00:00Z", 700.0)]));
        assert_eq!((plain[0][10].as_str(), plain[0][11].as_str()), ("-", "-"));
    }
}
