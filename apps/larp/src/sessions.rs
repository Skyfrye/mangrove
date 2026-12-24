// Ported from Ignition's MainForm.cs (`AddPlayTime`), (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The play time the launcher's Play page shows, and when it was last played: one line per session in
//! `%LOCALAPPDATA%\mangrove\sessions.tsv` (`start`, `end`, `build`, `commit`; UTC), kept outside the
//! builds' folders so that every build's launcher shows the same total.
//!
//! A session's start and end are the first and the last time stamp of its game log (`play.log`); the
//! build is the `build NN (hash)` of the log's header. The same reading serves both ways in:
//!
//! - [`record_log`], after a session ended (`play.rs`);
//! - [`import_once`], when the ledger is not there yet: the two logs the game folder keeps,
//!   `mangrove-logs\play.log` and `play-prev.log`, and no other file.
//!
//! A session is in the ledger once, whichever way it came: its start is its key.

use std::path::{Path, PathBuf};

/// A session shorter than this is not play (`AddPlayTime` leaves it out too).
const MIN_SECONDS: u64 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    /// UTC, `2026-12-11T03:09:13Z`.
    pub start: String,
    pub end: String,
    pub build: String,
    pub commit: String,
}

impl Session {
    pub fn seconds(&self) -> u64 {
        match (parse_utc(&self.start), parse_utc(&self.end)) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        }
    }

    fn line(&self) -> String {
        format!("start={}\tend={}\tbuild={}\tcommit={}", self.start, self.end, self.build, self.commit)
    }

    fn from_line(line: &str) -> Option<Session> {
        let get = |k: &str| line.split('\t').find_map(|f| f.strip_prefix(k).and_then(|v| v.strip_prefix('='))).map(str::to_owned);
        Some(Session { start: get("start")?, end: get("end")?, build: get("build").unwrap_or_default(), commit: get("commit").unwrap_or_default() })
    }
}

pub fn ledger_path() -> PathBuf {
    crate::ui_logic::home().join("sessions.tsv")
}

/// `2026-12-11T03:09:13...Z` as seconds since 1970 (the fraction is dropped).
pub fn parse_utc(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // civil date to days (Howard Hinnant's algorithm)
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// The time stamp a log line starts with (`2026-12-11T03:09:13.097491Z  INFO ...`), cut to whole seconds.
fn stamp_of(line: &str) -> Option<String> {
    let head = line.get(..19)?;
    parse_utc(head)?;
    line[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit()).starts_with('Z').then(|| format!("{head}Z"))
}

/// The `build NN (hash)` the log's header names: the word `build`, the number (with any suffix),
/// the commit in brackets.
fn build_of(text: &str) -> Option<(String, String)> {
    for line in text.lines().take(200) {
        let mut rest = line;
        while let Some(at) = rest.find("build ") {
            rest = &rest[at + 6..];
            let num: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            let after = rest[num.len()..].trim_start();
            if !num.is_empty() && num.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                if let Some(commit) = after.strip_prefix('(').and_then(|r| r.split_once(')')).map(|(c, _)| c.trim().to_owned()) {
                    return Some((num, commit));
                }
            }
        }
    }
    None
}

/// The session a game log holds: the first and the last time stamp in the file (the game's own lines
/// have none; the GPU watch's, written while it ran, have) and the build its header names. The file is
/// read once, line by line, and nothing is kept of it.
pub fn read_log(path: &Path) -> Option<Session> {
    use std::io::BufRead;
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let (mut start, mut end, mut build) = (None, None, None);
    let mut head = String::new();
    let mut buf = Vec::new();
    let mut n = 0usize;
    while f.read_until(b'\n', &mut buf).ok()? > 0 {
        n += 1;
        // the time stamp is ASCII at the start of the line: no need to decode the rest
        if let Some(stamp) = stamp_of(&String::from_utf8_lossy(&buf[..buf.len().min(40)])) {
            start.get_or_insert_with(|| stamp.clone());
            end = Some(stamp);
        }
        if n <= 200 && build.is_none() {
            head.push_str(&String::from_utf8_lossy(&buf));
            build = build_of(&head);
        }
        buf.clear();
    }
    let (build, commit) = build.unwrap_or_default();
    Some(Session { start: start?, end: end?, build, commit })
}

/// The ledger's sessions.
pub fn load_from(path: &Path) -> Vec<Session> {
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(Session::from_line).collect()
}

/// Adds the sessions the ledger does not have (by start; one of under [`MIN_SECONDS`] is left out);
/// how many went in.
fn add_to(path: &Path, found: &[Session]) -> usize {
    let have = load_from(path);
    let mut fresh: Vec<&Session> = Vec::new();
    for s in found {
        if s.seconds() >= MIN_SECONDS && !have.iter().any(|h| h.start == s.start) && !fresh.iter().any(|h| h.start == s.start) {
            fresh.push(s);
        }
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = std::fs::read_to_string(path).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for s in &fresh {
        text.push_str(&s.line());
        text.push('\n');
    }
    // written even when nothing is new: the file's being there says the logs were looked at
    if std::fs::write(path, text).is_err() {
        return 0;
    }
    fresh.len()
}

/// A session that just ended (its log) into the ledger; whether it was new.
pub fn record_log(log: &Path) -> bool {
    record_log_in(&ledger_path(), log)
}

pub fn record_log_in(ledger: &Path, log: &Path) -> bool {
    read_log(log).is_some_and(|s| add_to(ledger, &[s]) == 1)
}

/// The first time: the game folder's `play.log` and `play-prev.log` (nothing else of the folder is
/// read), when the ledger is not there yet. How many sessions came in; 0 when it was there.
pub fn import_once(logs: &Path) -> usize {
    import_once_in(&ledger_path(), logs)
}

pub fn import_once_in(ledger: &Path, logs: &Path) -> usize {
    if ledger.exists() || !logs.is_dir() {
        return 0;
    }
    let found: Vec<Session> = ["play-prev.log", "play.log"].iter().filter_map(|n| read_log(&logs.join(n))).collect();
    add_to(ledger, &found)
}

/// The play time so far in seconds, and the end of the last session (UTC).
pub fn totals(ledger: &Path) -> (u64, Option<String>) {
    let all = load_from(ledger);
    let last = all.iter().map(|s| s.end.clone()).max();
    (all.iter().map(Session::seconds).sum(), last)
}

/// Play time, the newest end and the number of sessions over the ledger and the play history's records
/// it lacks (games started some other way than this launcher: their logs went into the history only), so
/// the Play page and the Reports page give the same numbers.
pub fn totals_all() -> (u64, Option<String>, usize) {
    let extra: Vec<(String, u64)> = crate::history::load().iter().map(|r| (r.time.clone(), r.world_s.max(0.0) as u64)).collect();
    totals_with(&ledger_path(), &extra)
}

/// [`totals_all`] with the history's records as (end in UTC, seconds in the world). A record ending
/// inside a ledger session (a minute either way), or within a minute of one already counted, is that
/// session.
pub fn totals_with(ledger: &Path, extra: &[(String, u64)]) -> (u64, Option<String>, usize) {
    let all = load_from(ledger);
    let spans: Vec<(u64, u64)> = all.iter().filter_map(|s| Some((parse_utc(&s.start)?, parse_utc(&s.end)?))).collect();
    let mut secs: u64 = all.iter().map(Session::seconds).sum();
    let mut last = all.iter().map(|s| s.end.clone()).max();
    let mut n = all.len();
    let mut counted: Vec<u64> = Vec::new();
    for (end, s) in extra {
        let Some(t) = parse_utc(end) else { continue };
        if spans.iter().any(|&(a, b)| t + 60 >= a && t <= b + 60) || counted.iter().any(|&c| c.abs_diff(t) <= 60) {
            continue;
        }
        counted.push(t);
        secs += s;
        n += 1;
        if last.as_ref().is_none_or(|l| end > l) {
            last = Some(end.clone());
        }
    }
    (secs, last, n)
}

/// `LastPlayedText`: "Today, 21:40", "Yesterday, 21:40", "5 Dec, 21:40", or None for never (local time).
pub fn last_played_text(end_utc: &str, now_utc: u64) -> Option<String> {
    let at = parse_utc(end_utc)?;
    let off = local_offset_seconds();
    let (l_at, l_now) = (at as i64 + off, now_utc as i64 + off);
    let (d_at, d_now) = (l_at.div_euclid(86_400), l_now.div_euclid(86_400));
    let time = format!("{:02}:{:02}", l_at.rem_euclid(86_400) / 3600, l_at.rem_euclid(86_400) / 60 % 60);
    Some(if d_at == d_now {
        format!("Today, {time}")
    } else if d_at == d_now - 1 {
        format!("Yesterday, {time}")
    } else {
        let (_, m, d) = civil(d_at);
        format!("{d} {}, {time}", ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][m as usize - 1])
    })
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// This PC's offset from UTC now, seconds (what the file time conversion of Windows says).
fn local_offset_seconds() -> i64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    const SKEW: u64 = 11_644_473_600; // 1601 to 1970
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let ticks = (now + SKEW) * 10_000_000;
    let from = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut to = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: two valid FILETIME pointers.
    if unsafe { FileTimeToLocalFileTime(&from, &mut to) } == 0 {
        return 0;
    }
    let local = (u64::from(to.dwHighDateTime) << 32) | u64::from(to.dwLowDateTime);
    (local as i64 - ticks as i64) / 10_000_000
}

pub fn now_utc() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mangrove-sessions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The game's own lines have no time; the GPU watch's lines are at the end of the file.
    fn log(first: &str, last: &str, build: &str) -> String {
        format!("PC scan: card: x\nmangrove       build {build}\n{}{first}  INFO gpu-watch: adapter: x\n{last}  INFO gpu-watch: done: 0 events\n---- summary: Mangrove build {build}; in the world ----\n", "frame line without a time\n".repeat(20_000))
    }

    #[test]
    fn times_and_build_come_from_the_log() {
        let d = dir("read");
        std::fs::write(d.join("play.log"), log("2026-12-11T03:09:13.097491Z", "2026-12-11T04:19:20.375084Z", "34 (e0b6e2d)")).unwrap();
        let s = read_log(&d.join("play.log")).unwrap();
        assert_eq!(s, Session { start: "2026-12-11T03:09:13Z".into(), end: "2026-12-11T04:19:20Z".into(), build: "34".into(), commit: "e0b6e2d".into() });
        assert_eq!(s.seconds(), 70 * 60 + 7);
    }

    #[test]
    fn the_import_reads_the_two_logs_once_and_never_twice() {
        let d = dir("once");
        let logs = d.join("mangrove-logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("play-prev.log"), log("2026-12-11T02:19:10.1Z", "2026-12-11T02:19:20.3Z", "34 (e0b6e2d)")).unwrap();
        std::fs::write(logs.join("play.log"), log("2026-12-11T03:09:13.0Z", "2026-12-11T04:19:20.3Z", "34 (e0b6e2d)")).unwrap();
        // a third file in the folder is never read
        std::fs::write(logs.join("launcher.log"), log("2026-12-10T01:00:00.0Z", "2026-12-10T02:00:00.0Z", "33 (aaaaaaa)")).unwrap();
        let ledger = d.join("sessions.tsv");
        assert_eq!(import_once_in(&ledger, &logs), 2);
        assert_eq!(import_once_in(&ledger, &logs), 0);
        // the live recording of the same play (the same log) adds nothing either
        assert!(!record_log_in(&ledger, &logs.join("play.log")));
        let (secs, last) = totals(&ledger);
        assert_eq!(secs, 10 + 70 * 60 + 7);
        assert_eq!(last.as_deref(), Some("2026-12-11T04:19:20Z"));
        // a new play is new once
        std::fs::write(logs.join("play.log"), log("2026-12-11T05:00:00.0Z", "2026-12-11T05:30:00.0Z", "35 (abcdef0)")).unwrap();
        assert!(record_log_in(&ledger, &logs.join("play.log")));
        assert!(!record_log_in(&ledger, &logs.join("play.log")));
        assert_eq!(load_from(&ledger).len(), 3);
    }

    #[test]
    fn a_log_without_times_and_a_missing_folder_add_nothing() {
        let d = dir("none");
        std::fs::write(d.join("play.log"), "PC scan: x\nno times here\n").unwrap();
        assert!(read_log(&d.join("play.log")).is_none());
        assert_eq!(import_once_in(&d.join("a.tsv"), &d.join("missing")), 0);
        assert!(!d.join("a.tsv").exists());
    }

    /// The Play page's and the Reports page's numbers: the ledger plus the history's games it lacks.
    #[test]
    fn totals_take_the_historys_other_games_once() {
        let d = dir("totals");
        let ledger = d.join("sessions.tsv");
        std::fs::write(&ledger, "start=2026-12-11T01:37:12Z\tend=2026-12-11T02:19:20Z\tbuild=34\tcommit=a\n").unwrap();
        let extra = [
            // the same game as the ledger's (it ended at its end): not again
            ("2026-12-11T02:19:20Z".to_owned(), 2372),
            // two games started some other way, one read twice
            ("2026-12-17T01:51:40Z".to_owned(), 15554),
            ("2026-12-17T07:45:06Z".to_owned(), 18769),
            ("2026-12-17T07:45:30Z".to_owned(), 18769),
        ];
        let (secs, last, n) = totals_with(&ledger, &extra);
        assert_eq!(n, 3);
        assert_eq!(secs, (2 * 3600 + 19 * 60 + 20 - (3600 + 37 * 60 + 12)) + 15554 + 18769);
        assert_eq!(last.as_deref(), Some("2026-12-17T07:45:06Z"));
    }

    #[test]
    fn dates_read_back() {
        assert_eq!(parse_utc("1970-01-02T00:00:00Z"), Some(86_400));
        assert_eq!(parse_utc("2026-12-11T00:00:00.5Z"), Some(1_796_947_200));
        assert!(parse_utc("20x6-12-11T00:00:00Z").is_none());
        assert_eq!(civil(20_798), (2026, 12, 11));
    }
}
