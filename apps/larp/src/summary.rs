//! What a session's log says of the play itself, in one line a tester can
//! paste: which build, how long in the world, the average frame, the long
//! frames, and the pipelines still being made at the end.
//!
//! The scoreboard (user 12-10: one yardstick of real play, a champion build
//! a new one must beat) reads this line from a tester's log and from ours,
//! so both are judged by one rule: only the time in the world counts, the
//! loading screens and menus (under [`WORLD_DRAWS`] draws a frame) do not.

/// This program's build, as the release names it: `build 25 (8688082)`.
/// `MANGROVE_BUILD` and `MANGROVE_COMMIT` are read when it is compiled (the
/// release script sets them); a build without them says so.
pub(crate) fn build_stamp() -> String {
    stamp(option_env!("MANGROVE_BUILD"), option_env!("MANGROVE_COMMIT"))
}

fn stamp(build: Option<&str>, commit: Option<&str>) -> String {
    let build = build.map(str::trim).filter(|b| !b.is_empty());
    let commit = commit.map(str::trim).filter(|c| !c.is_empty());
    match (build, commit) {
        (Some(b), Some(c)) => format!("build {b} ({c})"),
        (Some(b), None) => format!("build {b}"),
        (None, Some(c)) => format!("unnumbered build ({c})"),
        (None, None) => "unnumbered build".to_owned(),
    }
}

/// A frame line with this many draws or more is of the world; the loading
/// screens and the menus draw tens.
const WORLD_DRAWS: u64 = 500;

/// The play of one session, from its log.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Summary {
    /// Seconds of frame-time lines taken in the world.
    pub world_s: f64,
    pub frames: u64,
    pub over_50: u64,
    pub over_100: u64,
    pub longest_ms: u64,
    /// Pipelines being made at the last frame line that says so.
    pub being_made: Option<u64>,
}

impl Summary {
    /// The line for the log and the launcher, or `None` with no frame of the
    /// world in the log.
    pub(crate) fn line(&self, build: &str) -> Option<String> {
        if self.frames == 0 || self.world_s <= 0.0 {
            return None;
        }
        let ms = self.world_s * 1e3 / self.frames as f64;
        let minutes = self.world_s / 60.0;
        let made = match self.being_made {
            Some(0) => "; no shaders left to compile at the end".to_owned(),
            Some(n) => format!("; {n} shaders still compiling at the end"),
            None => String::new(),
        };
        Some(format!(
            "summary: {APP} {build}; in the world {:.0} s: {ms:.1} ms a frame ({:.1} fps), {:.0} long frames a minute \
             (over 50 ms), {} over 100 ms, the longest {} ms{made}",
            self.world_s,
            1e3 / ms,
            self.over_50 as f64 / minutes,
            self.over_100,
            self.longest_ms,
            APP = "Mangrove",
        ))
    }
}

/// Reads a session's log.
pub(crate) fn of_log(text: &str) -> Summary {
    let mut sum = Summary::default();
    let mut world = false;
    // The time of the frame-times line before, and the day's turns so far.
    let mut before: Option<f64> = None;
    let mut days = 0.0;
    let mut last_clock = 0.0;
    for raw in text.lines() {
        let line = plain(raw);
        let line = line.as_str();
        if line.contains(" draws/frame") && line.contains(" fps, ") {
            if let Some(draws) = number_before(line, " draws/frame") {
                world = draws >= WORLD_DRAWS;
            }
            if let Some(n) = number_before(line, " being made)") {
                sum.being_made = Some(n);
            }
            continue;
        }
        let Some(rest) = line.split_once("frame times since the last such line: ").map(|(_, r)| r) else {
            continue;
        };
        let Some(clock) = clock(line) else { continue };
        if clock + 1.0 < last_clock {
            days += 86_400.0;
        }
        last_clock = clock;
        let now = clock + days;
        let was = before.replace(now);
        let (Some(was), true) = (was, world) else { continue };
        let Some(frames) = number_before(rest, " frames") else { continue };
        sum.world_s += now - was;
        sum.frames += frames;
        sum.over_50 += number_before(rest, " over 50 ms,").unwrap_or(0);
        sum.over_100 += number_before(rest, " over 100 ms").unwrap_or(0);
        if let Some((_, l)) = rest.split_once("the longest ") {
            let ms = l.split(' ').next().and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0);
            sum.longest_ms = sum.longest_ms.max(ms.round() as u64);
        }
    }
    sum
}

/// The line without the terminal's colour codes.
pub(crate) fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The whole number that ends right before `mark`'s first occurrence.
fn number_before(line: &str, mark: &str) -> Option<u64> {
    let head = &line[..line.find(mark)?];
    let digits = head.len() - head.bytes().rev().take_while(u8::is_ascii_digit).count();
    head[digits..].parse().ok()
}

/// Seconds of the day of a line that starts `2026-12-09T20:05:11.504136Z`.
fn clock(line: &str) -> Option<f64> {
    let time = line.split_once('T')?.1.split('Z').next()?;
    let mut parts = time.splitn(3, ':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(at: &str, draws: u32, made: u32) -> String {
        format!(
            "\u{1b}[2m2026-12-09T{at}Z\u{1b}[0m  INFO larp_gpu::host: 35.0 fps, 28.5 ms/frame (1.0 ms preparing), {draws} \
             draws/frame; dropped per frame: 0 without a host pipeline ({made} being made), 0 indirect executions"
        )
    }

    fn times(at: &str, frames: u32, over_50: u32, over_100: u32, longest: u32) -> String {
        format!(
            "2026-12-09T{at}Z  INFO larp_gpu::host: frame times since the last such line: {frames} frames, median 28.0 \
             ms, 95% under 40.0, 99% under 60.0; {over_50} over 50 ms, {over_100} over 100 ms, the longest {longest} ms; \
             over 50 ms: []"
        )
    }

    #[test]
    fn only_the_world_counts() {
        let log = [
            frame("23:59:30.0", 11, 900),
            times("23:59:40.0", 600, 9, 9, 900),
            times("23:59:50.0", 600, 9, 9, 900),
            frame("23:59:50.1", 4000, 800),
            // Past midnight.
            times("00:00:00.0", 400, 3, 1, 120),
            times("00:00:10.0", 350, 2, 0, 80),
            frame("00:00:10.1", 20, 700),
            times("00:00:20.0", 600, 9, 9, 900),
        ]
        .join("\n");
        let sum = of_log(&log);
        assert_eq!(
            sum,
            Summary { world_s: 20.0, frames: 750, over_50: 5, over_100: 1, longest_ms: 120, being_made: Some(700) }
        );
        let line = sum.line("build 25 (8688082)").unwrap();
        assert!(line.starts_with("summary: Mangrove build 25 (8688082); in the world 20 s: 26.7 ms a frame (37.5 fps), 15 long"));
        assert!(line.ends_with("1 over 100 ms, the longest 120 ms; 700 shaders still compiling at the end"), "{line}");
    }

    #[test]
    fn no_world_no_line() {
        let log = [frame("10:00:00.0", 11, 0), times("10:00:10.0", 600, 0, 0, 17)].join("\n");
        assert_eq!(of_log(&log).line("build 1"), None);
    }

    #[test]
    fn the_stamp_says_what_it_knows() {
        assert_eq!(stamp(Some("25"), Some("8688082")), "build 25 (8688082)");
        assert_eq!(stamp(Some(" "), Some("8688082")), "unnumbered build (8688082)");
        assert_eq!(stamp(None, None), "unnumbered build");
    }
}
