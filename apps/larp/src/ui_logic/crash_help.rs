// Ported from Ignition's CrashHelp.cs, (c) 2026 zro, MIT License
//! CrashHelp.cs: what an exit code or a crash offset usually means and what helps, the common
//! problems, and the cause of the last stop read from Mangrove's own logs. The table is Ignition's
//! shape (codes, offsets, name, fix) with Mangrove's words: one program, `mangrove-logs` in the
//! game's folder, no other layer and no chat server link.
//!
//! The cause: `crashes.log` has the game's crash reports (`larp: access violation 0xc0000005 at
//! module+0x1234 (read ...)`, `larp: panic on thread ...`), `launcher.log` the launcher's
//! `exit Some(-1073741819)` or `exit None` line, and `play.log` the error that stopped a run
//! (`play::error_in_log`). [`last_cause`] reads them together.

use std::path::Path;

use super::Package;

/// One thing a code or an offset means.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub codes: &'static [u32],
    /// Offsets in the game's image (`+0x...` in crashes.log).
    pub offsets: &'static [u32],
    pub name: &'static str,
    pub fix: &'static str,
}

const fn code(codes: &'static [u32], name: &'static str, fix: &'static str) -> Entry {
    Entry { codes, offsets: &[], name, fix }
}
const fn offset(offsets: &'static [u32], name: &'static str, fix: &'static str) -> Entry {
    Entry { codes: &[], offsets, name, fix }
}

pub const ENTRIES: &[Entry] = &[
    code(&[0x887A0005, 0x887A0006, 0x887A0007], "The graphics card stopped responding (DXGI device removed, hung or reset).",
        "On NVIDIA cards accept the driver profile prompt at the start (options.ini nvprofile = ask): it sets the driver's shader heap larger. Update the graphics driver, close overlays, and play as Series S with a lower stream budget on a card with 8 GB or less."),
    code(&[0xC0000005], "Access violation: the game or a driver read memory it may not.",
        "Update Mangrove (Builds page), update the graphics driver, then clear the shader cache once so the shaders are made again. If it stays, copy the bug report and send it with crashes.log."),
    code(&[0xC0000409], "The game stopped itself (stack buffer check or an intentional abort).",
        "On a laptop or a PC with two graphics cards, set mangrove.exe to High performance in Windows Settings, System, Display, Graphics. Cards with 8 GB or less: play as Series S and lower stream_budget in options.ini."),
    code(&[0x80000003], "An assertion in the game (a breakpoint).",
        "Open crashes.log in the logs folder and find the +0x number after the game's module on the last crash; type it here (for example +0x3e42541) for the exact cause."),
    code(&[0xC000001D], "Illegal instruction: the processor lacks an instruction Mangrove needs.",
        "Mangrove needs a processor with AVX2 (Intel Haswell, AMD Zen or newer)."),
    code(&[0xC0000135, 0xC0000142], "A DLL is missing or failed to start.",
        "The build's folder is incomplete: unpack the zip again. Install the latest Microsoft Visual C++ Redistributable (x64), then restart Windows."),
    code(&[0xC0000017, 0x8007000E, 0xC000012D], "Out of memory.",
        "The game reserves far more than the PC's RAM: let Windows manage the page file (Win+R, SystemPropertiesPerformance.exe, Advanced, Virtual memory) on an SSD with free space. Close browsers and other heavy programs."),
    code(&[0xC00000FD, 0xC0000374], "Stack overflow or heap corruption inside the game.",
        "Update Mangrove and clear the shader cache. If it keeps happening at the same place, copy the bug report."),
    code(&[0xE06D7363], "An unhandled C++ exception, usually in a graphics driver.",
        "Update the graphics driver to the newest one, then clear the shader cache once."),
    code(&[101], "Mangrove stopped on an internal error (a Rust panic).",
        "play.log has a line with \"panic\" and the reason. Update Mangrove; if it stays, copy the bug report."),
    code(&[1], "Mangrove printed an error and quit before the game started.",
        "Read the first lines of play.log: usually the game folder is wrong (no game_scarlett_master.exe) or options.ini has a bad value."),
    code(&[0xFFFFFFFF, 0x40010004, 0xC000013A], "The game was ended from outside (Task Manager, or its console closed).",
        "Not a crash. Closing it this way loses the pipelines compiled in that run, so the next start compiles them again: close the game with its own close button."),
    code(&[0x887A0001, 0x887A0004, 0x80070057], "Direct3D refused a call (invalid call, unsupported, or invalid argument).",
        "The card may lack DirectX 12 Ultimate (ray tracing, mesh shaders, shader model 6.6): GTX 10 and 16 series cards are not supported. Otherwise update the driver and clear the shader cache."),
    offset(&[0x3e42541], "Crash a few seconds after the title screen: a game file is missing.",
        "The game folder lacks data\\ttdb\\graphics\\ttdb_graphics.ttpf (34,411,776 bytes). Copy it in from a complete copy of the game and check the game folder."),
    offset(&[0x247af2d], "Crash at start after changing the resolution.",
        "Delete the resolution line in settings.ini. Keep the console's own output size and change the upscaler's scale in the game's F10 menu instead."),
    offset(&[0x2219650], "Crash during the boot screens as Series S.",
        "Series S does not support native 1080p. In settings.ini set upscaler_mode to quality or performance, or play as Series X."),
    offset(&[0x2237178, 0x2237320], "Crash within a second: the game's packages could not be opened.",
        "appdata0.rpf is missing, damaged or renamed, or game_scarlett_master.exe is not in the same folder as the .rpf files. Put them together and pick that folder."),
    offset(&[0x1ce6e13, 0x29defb1], "Crash during boot or the first minutes of loading: a damaged game file.",
        "An .rpf file was cut short or filled with zeros by an interrupted copy (often story000_restofworld.rpf or levels.rpf). Copy those files again from the original."),
    offset(&[0x4dcbc9d], "Crash about 15 seconds in: no usable audio output.",
        "Update Mangrove. Setting Spatial sound once on the playback device (Windows Settings, System, Sound, the device) fixed it for others."),
    offset(&[0x2215c35, 0x23cf683], "Freeze for 30 seconds, then a crash: the game's hang watchdog.",
        "Usually the first heavy shader compiling or a slow disk. Start again: what was compiled is kept, so the next start gets further. Keep the game and cache\\ on an SSD."),
];

/// The problems people bring, as (problem, solution).
pub const COMMON: &[(&str, &str)] = &[
    ("Pipelines compile again every time I start the game",
     "Close the game with its own close button, not Task Manager: what was compiled is written when it closes. Start from the same folder every time (cache\\ lives in it), keep antivirus cleanup away from cache\\, and expect one full compile after a driver or a build that changes shaders."),
    ("Moving to a new build lost my compiled shaders",
     "Use the Builds page: a build in the library keeps its own cache\\. Saves are in %LOCALAPPDATA%\\mangrove\\data and stay when a build is replaced."),
    ("The controller or keyboard does not respond at the title screen",
     "Wait until the pipeline counter at the top has finished: input is held until then. Close Steam and DS4Windows; Xbox, DualShock 4 and DualSense pads are read directly."),
    ("My key bindings are ignored",
     "Edit them on the Controls page: bindings.ini must sit next to options.ini."),
    ("The game runs on my laptop's built-in graphics",
     "Windows Settings, System, Display, Graphics: add mangrove.exe and set it to High performance (the Settings page can set it)."),
    ("Stutter every few seconds, or long loads",
     "Keep the game and the build on an SSD, let Windows manage the page file, and close browsers and overlays. The first runs are slow while shaders are translated."),
    ("Windows Defender flags mangrove.exe",
     "A false positive: the program is unsigned and patches the game in memory. Its source is public on GitHub if you would rather build it yourself."),
    ("My GTX 10 or 16 series card does not work",
     "The game needs DirectX 12 Ultimate (ray tracing, mesh shaders, shader model 6.6). Those cards do not have it."),
    ("How do I play full screen?", "Press Alt+Enter in the game for borderless full screen."),
    ("I am stuck in first-person view", "Press V, or turn First person off on the Mods page."),
    ("The game stopped starting after I added or installed a mod",
     "Press All mods off on the Mods page (Mods on brings back the ones that were on), then turn the mods back on one at a time. A mod that is off is not loaded."),
    ("The Play button says Choose a folder", "Pick the folder that holds game_scarlett_master.exe, together with its .rpf files."),
];

/// What the typed text names: an exit code (decimal, negative or 0x hex, "exit -1073741819") or a
/// crash offset ("+0x3e42541"): the text normalised, and its entry when the table has it. None
/// when the text is no code at all.
pub fn try_look_up(text: &str) -> Option<(String, Option<&'static Entry>)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    // "+0x3e42541": an offset.
    if let Some(p) = lower.find('+') && let Some(rest) = lower[p + 1..].trim_start().strip_prefix("0x") {
        let digits: String = rest.chars().take_while(char::is_ascii_hexdigit).take(8).collect();
        if let Ok(o) = u32::from_str_radix(&digits, 16) {
            return Some((format!("+0x{o:x}"), ENTRIES.iter().find(|e| e.offsets.contains(&o))));
        }
    }
    let code: u32 = if let Some(p) = lower.find("0x") {
        let digits: String = lower[p + 2..].chars().take_while(char::is_ascii_hexdigit).take(8).collect();
        u32::from_str_radix(&digits, 16).ok()?
    } else if lower.len() == 8 && lower.bytes().all(|b| b.is_ascii_hexdigit()) && lower.bytes().any(|b| b.is_ascii_alphabetic()) {
        u32::from_str_radix(&lower, 16).ok()?
    } else {
        let start = lower.find(|c: char| c.is_ascii_digit() || c == '-')?;
        let num: String = lower[start..].chars().enumerate().take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && *c == '-')).map(|(_, c)| c).collect();
        let d: i64 = num.parse().ok()?;
        if d < i64::from(i32::MIN) || d > i64::from(u32::MAX) {
            return None;
        }
        d as u32
    };
    let shown = if code > 0xFFFF { format!("0x{code:08X} ({})", code as i32) } else { code.to_string() };
    Some((shown, ENTRIES.iter().find(|e| e.codes.contains(&code))))
}

// ------------------------------------------------------------------ the cause of the last stop

/// What the logs say about the last stop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cause {
    /// The crash line's words (`access violation`).
    pub what: Option<String>,
    /// The exception code (`0xc0000005`), from the crash line or the launcher's exit code.
    pub code: Option<u32>,
    /// The module the crash was in and the offset (`game.dll`, `0x1234`).
    pub module: Option<String>,
    pub offset: Option<u32>,
    pub panic: Option<String>,
    /// The launcher's `exit Some(n)`.
    pub exit_code: Option<i64>,
    /// The error play.log ends with.
    pub error: Option<String>,
}

impl Cause {
    pub fn is_empty(&self) -> bool {
        *self == Cause::default()
    }

    /// The table's entry for the offset, else for the code.
    pub fn entry(&self) -> Option<&'static Entry> {
        self.offset.and_then(|o| ENTRIES.iter().find(|e| e.offsets.contains(&o))).or_else(|| self.code.and_then(|c| ENTRIES.iter().find(|e| e.codes.contains(&c))))
    }

    /// One line for the Crash page.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if let Some(w) = &self.what {
            parts.push(w.clone());
        }
        if let Some(c) = self.code {
            parts.push(format!("0x{c:08X}"));
        }
        if let (Some(m), Some(o)) = (&self.module, self.offset) {
            parts.push(format!("in {m} at +0x{o:x}"));
        }
        if let Some(p) = &self.panic {
            parts.push(format!("panic: {p}"));
        }
        if let Some(e) = self.exit_code {
            parts.push(format!("exit code {e}"));
        }
        parts.join(", ")
    }
}

fn tail(path: &Path, bytes: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(bytes)));
    let mut b = Vec::new();
    let _ = f.read_to_end(&mut b);
    String::from_utf8_lossy(&b).into_owned()
}

/// The last crash report in a crashes.log's text: `larp: <what> 0x<code> at <module>+0x<offset>`
/// or `larp: panic on thread ...`.
pub fn parse_crashes(text: &str) -> Cause {
    let mut c = Cause::default();
    for line in text.lines().rev() {
        let Some(rest) = line.trim().strip_prefix("larp: ") else { continue };
        if rest.starts_with("panic on thread") {
            c.panic = Some(rest.split_once(": ").map_or(rest, |(_, r)| r.split(" at ").next().unwrap_or(r)).chars().take(200).collect());
            break;
        }
        let Some((head, at)) = rest.split_once(" at ") else { continue };
        let Some(code_at) = head.rfind("0x") else { continue };
        let Ok(code) = u32::from_str_radix(head[code_at + 2..].trim(), 16) else { continue };
        c.what = Some(head[..code_at].trim().to_owned()).filter(|w| !w.is_empty());
        c.code = Some(code);
        let loc = at.split([' ', '(']).next().unwrap_or("");
        if let Some((m, o)) = loc.split_once("+0x") {
            c.module = Some(m.to_owned());
            c.offset = u32::from_str_radix(o.trim_end_matches(','), 16).ok();
        }
        break;
    }
    c
}

/// The launcher's last `exit` line in a launcher.log's text: the code, None for `exit None`.
pub fn parse_exit(text: &str) -> Option<i64> {
    text.lines().rev().find_map(|l| {
        let (_, rest) = l.split_once(" exit ")?;
        let rest = rest.trim();
        if rest.starts_with("None") {
            return Some(None);
        }
        let n = rest.strip_prefix("Some(")?.split(')').next()?;
        n.trim().parse::<i64>().ok().map(Some)
    })?
}

/// The cause of the last stop from the logs of this package: crashes.log, launcher.log, play.log.
pub fn last_cause(pkg: &Package) -> Cause {
    let Some(dir) = pkg.logs_dir() else { return Cause::default() };
    // (A record is followed by every thread's stack since build 48, about 100 KB for the 170
    // threads of a run: the last megabyte holds the record's own line.)
    let mut c = parse_crashes(&tail(&dir.join("crashes.log"), 1024 * 1024));
    c.exit_code = parse_exit(&tail(&dir.join("launcher.log"), 64 * 1024));
    if c.code.is_none() {
        c.code = c.exit_code.map(|e| e as u32);
    }
    c.error = crate::play::error_in_log(&dir.join("play.log"));
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_offsets_are_looked_up_in_every_form() {
        let (n, e) = try_look_up("exit -1073741819").unwrap();
        assert_eq!(n, "0xC0000005 (-1073741819)");
        assert!(e.unwrap().name.starts_with("Access violation"));
        assert_eq!(try_look_up("0xC0000005").unwrap().0, "0xC0000005 (-1073741819)");
        assert_eq!(try_look_up("c0000005").unwrap().0, "0xC0000005 (-1073741819)");
        assert_eq!(try_look_up("101").unwrap().0, "101");
        let (n, e) = try_look_up("crash at game+0x3e42541").unwrap();
        assert_eq!(n, "+0x3e42541");
        assert!(e.unwrap().name.contains("game file is missing"));
        assert!(try_look_up("hello").is_none() && try_look_up("  ").is_none());
        assert!(try_look_up("0x12345678").unwrap().1.is_none());
    }

    #[test]
    fn the_last_crash_report_and_exit_line_are_read() {
        let log = "larp: access violation 0xc0000005 at old.dll+0x10 (read 0x0)\n  title said: x\nlarp: access violation 0xc0000005 at game.dll+0x3e42541 (read 0x8: unmapped)\n  #0 foo\n";
        let c = parse_crashes(log);
        assert_eq!((c.what.as_deref(), c.code, c.module.as_deref(), c.offset), (Some("access violation"), Some(0xC0000005), Some("game.dll"), Some(0x3e42541)));
        assert!(c.entry().unwrap().name.contains("game file is missing"), "the offset wins over the code");
        assert!(c.line().contains("+0x3e42541"));
        let p = parse_crashes("larp: panic on thread ThreadId(3): index out of bounds at src/x.rs:1:2\n");
        assert!(p.panic.as_deref().unwrap().starts_with("index out of bounds"));
        assert_eq!(parse_exit("---- launcher: x exit Some(-2005270523)\n"), Some(-2005270523));
        assert_eq!(parse_exit("---- launcher: x exit None\n"), None);
        assert_eq!(parse_exit("nothing"), None);
        assert!(parse_crashes("no report").is_empty());
    }

    #[test]
    fn the_stacks_after_a_record_do_not_hide_it() {
        // Build 48 writes every thread's stack after a crash's record.
        let log = "unix time 1, process 2\nlarp: access violation 0xc0000005 at game.exe+0x4fea2b (read 0x0)\n  #0  game.exe+0x4fea2b\n\n\
                   unix time 1, process 2\nevery thread at the crash above:\nlarp: stacks of this process's threads follow\n\
                   larp: stacks of 2 threads\n  thread 7 \"larp-watchdog-feed\" start mangrove.exe+0x10 priority 0 (base 0)\n    \
                   #0  ntdll.dll+0x1234\n    #1  game.exe+0x99 at a place\n";
        let c = parse_crashes(log);
        assert_eq!((c.code, c.module.as_deref(), c.offset), (Some(0xC0000005), Some("game.exe"), Some(0x4fea2b)));
    }
}
