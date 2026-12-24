//! The builds of Mangrove on this PC and on GitHub, and the choice between them (user 12-11:
//! "build chooser + metrics for each build on the PC"). The data layer of the launcher's Builds
//! page; the numbers per build are `history.rs`.
//!
//! # Finding the builds ([`list`])
//!
//! A build is a `mangrove.exe` (or `mangrove-*.exe`) in
//! - the launcher's own folder,
//! - a sibling: a folder `mangrove` or `mangrove-*` beside the launcher's folder or in the game's
//!   folder (`mangrove-logs` and `mangrove-run` are not builds),
//! - a folder the player added ([`add_folder`], `build_folders` in options.ini, `|` between).
//!
//! # Knowing which build it is ([`read_stamp`])
//!
//! Never by starting it. The program carries its stamp as text (`<<MANGROVE-STAMP build=34
//! commit=e0b6e2d>>`, made by `build.rs` from `MANGROVE_BUILD` and `MANGROVE_COMMIT`, [`STAMP_MARK`]),
//! found in the file's bytes. A program from before that has none: the running program says its
//! own stamp (`summary::build_stamp`), another is looked up in the play history by its path (a
//! session of it, written after the file was), else it is "unknown" with the file's date.
//! `mangrove.exe version` prints the stamp, for a person.
//!
//! # Choosing ([`chosen`], [`set_chosen`], [`hand_off`])
//!
//! options.ini's `build = <path to the exe>`: PLAY starts that build. When it is not the program
//! that runs, `play.rs` calls [`hand_off`] right before it would copy itself to the run folder:
//! the chosen program is started with `play --series-x|--series-s` and `MANGROVE_HANDED_OFF=1` (it
//! asks nothing again and does not hand off again), and its exit code is this one's.
//!
//! # Local zips and GitHub
//!
//! [`zips`] lists `mangrove-build*.zip` in Downloads, [`unpack`] makes `mangrove-buildNN` beside the
//! other builds from one. [`releases`] lists the GitHub releases of [`REPO`] and [`download`]
//! fetches one's zip and unpacks it, only when called (the page calls it on the player's click).
//! Both use the `curl.exe` and `tar.exe` Windows ships, a console window never shown; a slow call
//! belongs on a thread of the page's.

// The Builds page (the launcher window) calls what the program does not yet.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(crate) const REPO: &str = "Skyfrye/mangrove";

/// The stamp as text in the program: read from the file's bytes by [`read_stamp`].
#[used]
pub(crate) static STAMP_MARK: &str = env!("MANGROVE_STAMP_MARK");

const NO_WINDOW: u32 = 0x0800_0000;

/// Where a build was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The launcher's own folder.
    Own,
    /// A folder `mangrove*` beside it or in the game's folder.
    Sibling,
    /// A folder the player added.
    Added,
}

/// How its stamp is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Known {
    /// Read from the program's bytes.
    Marker,
    /// It is the program that runs.
    Running,
    /// A session of it in the history says.
    History,
    /// Not known: a program from before the stamp, never played from here.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Build {
    pub exe: PathBuf,
    pub dir: PathBuf,
    /// The build number, empty for an unnumbered or unknown one.
    pub build: String,
    pub commit: String,
    pub known: Known,
    pub origin: Origin,
    /// The file's date, UTC `2026-12-11T05:28:00Z`.
    pub modified: String,
    pub size: u64,
    /// The one options.ini's `build` names (PLAY starts it).
    pub chosen: bool,
    /// The program that runs this code.
    pub running: bool,
}

impl Build {
    /// `build 34 (e0b6e2d)`, as `history::BuildStats::label` writes it: the key to the numbers.
    pub(crate) fn label(&self) -> String {
        match (self.build.is_empty(), self.commit.is_empty(), self.known) {
            (_, _, Known::Unknown) => "unknown build".to_owned(),
            (false, false, _) => format!("build {} ({})", self.build, self.commit),
            (false, true, _) => format!("build {}", self.build),
            (true, false, _) => format!("unnumbered build ({})", self.commit),
            (true, true, _) => "unnumbered build".to_owned(),
        }
    }

    /// The folder's name, to tell two of one build apart.
    pub(crate) fn folder(&self) -> String {
        self.dir.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())
    }

    /// One line for the page: `build 34 (e0b6e2d)  mangrove  5.2 MB  2026-12-11`.
    pub(crate) fn line(&self) -> String {
        let mb = self.size as f64 / 1_048_576.0;
        let name = self.exe.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let day = self.modified.split('T').next().unwrap_or("");
        let flags = [(self.running, "running"), (self.chosen, "chosen")].iter().filter(|(on, _)| *on).map(|(_, w)| *w).collect::<Vec<_>>();
        let flags = if flags.is_empty() { String::new() } else { format!("  [{}]", flags.join(", ")) };
        format!("{}  {}\\{name}  {mb:.1} MB  {day}{flags}", self.label(), self.folder())
    }
}

// ---------------------------------------------------------------------------------------------
// The stamp of a program
// ---------------------------------------------------------------------------------------------

/// The build number and commit in a program's bytes: `Some(("34", "e0b6e2d"))`; both empty for
/// a build made without them; `None` for no stamp at all.
pub(crate) fn stamp_in(bytes: &[u8]) -> Option<(String, String)> {
    // The pattern is joined here so that the program does not hold it whole but in its mark.
    let head = ["<<MANGROVE", "-STAMP build="].concat();
    let at = memchr::memmem::find(bytes, head.as_bytes())? + head.len();
    let end = at + memchr::memmem::find(&bytes[at..bytes.len().min(at + 200)], b">>")?;
    let text = std::str::from_utf8(&bytes[at..end]).ok()?;
    let (build, commit) = text.split_once(" commit=")?;
    Some((build.trim().to_owned(), commit.trim().to_owned()))
}

/// The stamp the program at `exe` carries, without starting it.
pub(crate) fn read_stamp(exe: &Path) -> Option<(String, String)> {
    stamp_in(&std::fs::read(exe).ok()?)
}

/// What the running program is (its own stamp).
fn own_stamp() -> (String, String) {
    crate::history::split_stamp(&crate::summary::build_stamp())
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'))
}

// ---------------------------------------------------------------------------------------------
// Local builds
// ---------------------------------------------------------------------------------------------

/// A program of a build in `dir`: `mangrove.exe`, `mangrove-<anything>.exe`; not the run copy.
pub(crate) fn programs_in(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            e.path().is_file() && n.ends_with(".exe") && (n == "mangrove.exe" || n.starts_with("mangrove-")) && n != "mangrove-game.exe"
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// A folder that holds a build: `mangrove` or `mangrove-<anything>` but not the logs or the run copy.
fn is_build_folder(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    (n == "mangrove" || n.starts_with("mangrove-")) && n != "mangrove-logs" && n != "mangrove-run" && n != "mangrove-downloads"
}

/// The builds on this PC: `own_exe` (the program that runs) and its folder, the siblings in
/// `game_dir` and beside the launcher's folder, and the `extra` folders (also the first-level
/// folders in them named like a build). The chosen one is marked from `chosen_exe`. Newest file
/// first, the running one at the top.
pub(crate) fn list(own_exe: &Path, game_dir: Option<&Path>, extra: &[PathBuf], chosen_exe: Option<&Path>) -> Vec<Build> {
    let own_dir = own_exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut dirs: Vec<(PathBuf, Origin)> = vec![(own_dir.clone(), Origin::Own)];
    let mut roots: Vec<PathBuf> = Vec::new();
    roots.extend(game_dir.map(Path::to_path_buf));
    roots.extend(own_dir.parent().map(Path::to_path_buf));
    for root in roots {
        for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            if e.path().is_dir() && is_build_folder(&e.file_name().to_string_lossy()) {
                dirs.push((e.path(), Origin::Sibling));
            }
        }
    }
    for d in extra {
        dirs.push((d.clone(), Origin::Added));
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().is_dir() && is_build_folder(&e.file_name().to_string_lossy()) {
                dirs.push((e.path(), Origin::Added));
            }
        }
    }
    let history = crate::history::load();
    let mut out: Vec<Build> = Vec::new();
    for (dir, origin) in dirs {
        for exe in programs_in(&dir) {
            if out.iter().any(|b| same_path(&b.exe, &exe)) {
                continue;
            }
            let meta = std::fs::metadata(&exe).ok();
            let modified = meta.as_ref().and_then(|m| m.modified().ok()).map(crate::history::utc).unwrap_or_default();
            let running = same_path(&exe, own_exe);
            let (known, (build, commit)) = if running {
                (Known::Running, own_stamp())
            } else if let Some(s) = read_stamp(&exe) {
                (Known::Marker, s)
            } else if let Some(s) = from_history(&history, &exe, &modified) {
                (Known::History, s)
            } else {
                (Known::Unknown, (String::new(), String::new()))
            };
            out.push(Build {
                chosen: chosen_exe.is_some_and(|c| same_path(c, &exe)),
                dir: dir.clone(),
                size: meta.map_or(0, |m| m.len()),
                exe,
                build,
                commit,
                known,
                origin,
                modified,
                running,
            });
        }
    }
    out.sort_by(|a, b| b.running.cmp(&a.running).then_with(|| b.modified.cmp(&a.modified)));
    out
}

/// The stamp of the newest session of the program at `exe` that was played after the file was
/// written (an older record is of a file since replaced).
fn from_history(history: &[crate::history::Record], exe: &Path, modified: &str) -> Option<(String, String)> {
    history
        .iter()
        .filter(|r| !r.exe.is_empty() && same_path(Path::new(&r.exe), exe) && (modified.is_empty() || r.time.as_str() >= modified))
        .max_by(|a, b| a.time.cmp(&b.time))
        .map(|r| (r.build.clone(), r.commit.clone()))
}

// ---------------------------------------------------------------------------------------------
// options.ini
// ---------------------------------------------------------------------------------------------

/// The value of `key` in an ini file (`key = value`, `;` and `#` start lines of comments; the
/// whole rest of the line is the value, paths hold `;` and `#`).
pub(crate) fn ini_get(ini: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(ini).ok()?;
    text.lines()
        .filter_map(|l| {
            let t = l.trim().trim_start_matches('\u{feff}');
            if t.starts_with(';') || t.starts_with('#') {
                return None;
            }
            let (k, v) = t.split_once('=')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim().trim_matches('"').to_owned())
        })
        .next_back()
}

/// `key = value` in place of the key's line, every other line kept; added at the end when missing.
pub(crate) fn ini_set(ini: &Path, key: &str, value: &str) -> std::io::Result<()> {
    // a file that is there but cannot be read is an error, not an empty file to write one line over
    let text = crate::play::launcher::ini::read_text(ini)?;
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let at = lines.iter().rposition(|l| {
        let t = l.trim_start().trim_start_matches('\u{feff}');
        !t.starts_with([';', '#']) && t.split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
    });
    match at {
        Some(i) => lines[i] = format!("{key} = {value}"),
        None => lines.push(format!("{key} = {value}")),
    }
    crate::play::launcher::ini::write_atomic(ini, (lines.join("\r\n") + "\r\n").as_bytes())
}

/// The build options.ini names, if its program is there.
pub(crate) fn chosen(ini: &Path) -> Option<PathBuf> {
    ini_get(ini, "build").filter(|s| !s.is_empty()).map(PathBuf::from).filter(|p| p.is_file())
}

/// Stores the choice (`None`: the program that runs), with the build number of the program that
/// made it (`build_chosen_by`, [`chosen_for_start`]).
pub(crate) fn set_chosen(ini: &Path, exe: Option<&Path>) -> std::io::Result<()> {
    ini_set(ini, "build", &exe.map(|e| e.to_string_lossy().into_owned()).unwrap_or_default())?;
    let by = exe.and_then(|_| own_number()).map(|n| n.to_string()).unwrap_or_default();
    ini_set(ini, "build_chosen_by", &by)
}

/// The running program's build number, from its own stamp.
fn own_number() -> Option<u32> {
    own_stamp().0.trim().parse().ok()
}

/// Whether a choice of build `chosen` is left over from before this program (build `own`) was put
/// in: the chosen build is older than this one, and the choice was stored by an older program
/// (`chosen_by`) or by one that did not say (every choice before build 64). The owner 12-21 copied
/// build 62 into the game's `mangrove` folder and played build 60: a choice once made on the
/// Builds page kept handing every start to it. A choice of an older build made by this program
/// or a newer one stands (going back on purpose). Unknown numbers: the choice stands.
fn stale_choice(own: Option<u32>, chosen: Option<u32>, chosen_by: Option<u32>) -> bool {
    match (own, chosen) {
        (Some(own), Some(chosen)) if chosen < own => chosen_by.is_none_or(|by| by < own),
        _ => false,
    }
}

/// The build a start hands over to ([`chosen`]), but for a choice left over from before this
/// program was put in ([`stale_choice`]): that one is cleared (this program plays from now on) and
/// a line for the log says so.
pub(crate) fn chosen_for_start(ini: &Path) -> (Option<PathBuf>, Option<String>) {
    let Some(exe) = chosen(ini) else { return (None, None) };
    let number = |e: &Path| read_stamp(e).and_then(|(b, _)| b.trim().parse::<u32>().ok());
    let by = ini_get(ini, "build_chosen_by").and_then(|v| v.trim().parse::<u32>().ok());
    let (own, theirs) = (own_number(), number(&exe));
    if !stale_choice(own, theirs, by) {
        return (Some(exe), None);
    }
    let cleared = set_chosen(ini, None).map_or_else(|e| format!(" (not cleared: {e})"), |()| String::new());
    let line = format!(
        "build: the chosen build {} ({}) is older than this build {} and was chosen before it was put in: this build \
         plays, the choice is cleared{cleared} (choose an older build again on the Builds page)",
        theirs.unwrap_or(0),
        exe.display(),
        own.unwrap_or(0)
    );
    (None, Some(line))
}

/// The folders the player added.
pub(crate) fn extra_folders(ini: &Path) -> Vec<PathBuf> {
    ini_get(ini, "build_folders").unwrap_or_default().split('|').map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from).collect()
}

/// Adds a folder to look in (once).
pub(crate) fn add_folder(ini: &Path, dir: &Path) -> std::io::Result<()> {
    let mut all = extra_folders(ini);
    if !all.iter().any(|d| same_path(d, dir)) {
        all.push(dir.to_path_buf());
    }
    ini_set(ini, "build_folders", &all.iter().map(|d| d.to_string_lossy().into_owned()).collect::<Vec<_>>().join("|"))
}

/// Takes a folder out of the list.
pub(crate) fn remove_folder(ini: &Path, dir: &Path) -> std::io::Result<()> {
    let all: Vec<String> = extra_folders(ini).into_iter().filter(|d| !same_path(d, dir)).map(|d| d.to_string_lossy().into_owned()).collect();
    ini_set(ini, "build_folders", &all.join("|"))
}

/// Whether this process was started by another build's [`hand_off`].
pub(crate) fn handed_off() -> bool {
    std::env::var_os("MANGROVE_HANDED_OFF").is_some()
}

/// What a start hands to the chosen build besides the console: the options.ini the player's
/// choices are in (`MANGROVE_OPTIONS`), the launcher window's choices held for this start only
/// (`MANGROVE_THIS_START`, `key=value` pairs, and `MANGROVE_THIS_START_ENV`, `LARP_` switches),
/// read back by the chosen build's `play.rs` ([`this_start`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HandOver {
    pub options_ini: PathBuf,
    pub this_start: Vec<(String, String)>,
    pub env: Vec<(String, String)>,
}

fn pairs_text(v: &[(String, String)]) -> String {
    v.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",")
}

/// `k=v,k=v` back as pairs (a token without `=` is left out).
pub(crate) fn pairs(text: &str) -> Vec<(String, String)> {
    text.split(',').filter_map(|t| t.split_once('=')).map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())).filter(|(k, _)| !k.is_empty()).collect()
}

/// In a handed-off start: the options.ini to read (the launcher's that handed off), this start's
/// options and its `LARP_` switches. `None` when this is no hand-off.
pub(crate) fn this_start() -> Option<HandOver> {
    if !handed_off() {
        return None;
    }
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    Some(HandOver {
        options_ini: std::env::var_os("MANGROVE_OPTIONS").map(PathBuf::from).filter(|p| p.is_file()).unwrap_or_default(),
        this_start: pairs(&var("MANGROVE_THIS_START")),
        env: pairs(&var("MANGROVE_THIS_START_ENV")).into_iter().filter(|(k, _)| k.starts_with("LARP_")).collect(),
    })
}

/// The command [`hand_off`] runs: `play` with the console named, `--intro` when asked for, and the
/// hand-over in the environment. Built here so a test can read it.
fn hand_off_command(chosen: &Path, series_s: bool, intro: bool, over: &HandOver) -> Command {
    let mut cmd = Command::new(chosen);
    cmd.arg("play").arg(if series_s { "--series-s" } else { "--series-x" });
    if intro {
        cmd.arg("--intro");
    }
    cmd.env("MANGROVE_HANDED_OFF", "1")
        .env("MANGROVE_OPTIONS", &over.options_ini)
        .env("MANGROVE_THIS_START", pairs_text(&over.this_start))
        .env("MANGROVE_THIS_START_ENV", pairs_text(&over.env));
    if let Some(dir) = chosen.parent() {
        cmd.current_dir(dir);
    }
    cmd
}

/// Starts `chosen` in place of `own` when it is another program ([`hand_off_command`]), waits, and
/// gives its exit code. `None`: nothing to hand off (no choice, the same program, this already is
/// a hand-off so it never goes round, not an .exe, the file is gone). `Some(Err)`: it did not start
/// (this program plays instead).
pub(crate) fn hand_off(chosen: Option<&Path>, own: &Path, series_s: bool, intro: bool, over: &HandOver) -> Option<Result<i32, String>> {
    let chosen = chosen?;
    let exe = chosen.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if handed_off() || same_path(chosen, own) || !exe || !chosen.is_file() {
        return None;
    }
    Some(hand_off_command(chosen, series_s, intro, over).status().map(|s| s.code().unwrap_or(1)).map_err(|e| format!("{}: {e}", chosen.display())))
}

// ---------------------------------------------------------------------------------------------
// The library: where builds are kept, outside the game's folder
// ---------------------------------------------------------------------------------------------

/// `%LOCALAPPDATA%\mangrove\builds`, the library when options.ini names none.
pub(crate) fn default_library() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("mangrove").join("builds"))
}

/// The folder builds are kept in: options.ini's `build_library`, else [`default_library`].
pub(crate) fn library(ini: &Path) -> PathBuf {
    ini_get(ini, "build_library").filter(|s| !s.is_empty()).map(PathBuf::from).or_else(default_library).unwrap_or_else(|| PathBuf::from("builds"))
}

/// Stores the library folder (`None`: the default).
pub(crate) fn set_library(ini: &Path, dir: Option<&Path>) -> std::io::Result<()> {
    ini_set(ini, "build_library", &dir.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default())
}

/// The name a build's folder gets in the library: `mangrove-` before it unless it has that already
/// (the lists find a build by that name).
pub(crate) fn library_name(name: &str) -> String {
    if name.to_ascii_lowercase().starts_with("mangrove") { name.to_owned() } else { format!("mangrove-{name}") }
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

/// Copies a build's folder (one with a program in it) into the library. The new folder; the
/// original stays.
pub(crate) fn add_to_library(src: &Path, library: &Path) -> Result<PathBuf, String> {
    if programs_in(src).is_empty() {
        return Err(format!("{} has no mangrove.exe", src.display()));
    }
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "build".to_owned());
    let dest = library.join(library_name(&name));
    if dest.exists() {
        return Err(format!("{} is there already", dest.display()));
    }
    if dest.starts_with(src) {
        return Err("the library is inside that folder".to_owned());
    }
    let tmp = library.join(format!(".mangrove-copy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let done = copy_dir(src, &tmp).and_then(|()| std::fs::rename(&tmp, &dest));
    if let Err(e) = done {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("{}: {e}", dest.display()));
    }
    Ok(dest)
}

/// Why a folder must not be moved (or copied and then removed): it is not a build's own folder.
/// Only a folder named like a build (`mangrove`, `mangrove-*`), with a build's program in it, that
/// holds neither the game, nor the running program, nor the library, nor a package's `data` (saves
/// where Windows names no AppData) is moved; anything else (a package the launcher runs from, the
/// game's folder, a folder the player added with other things in it) stays where it is.
pub(crate) fn not_movable(src: &Path, library: &Path, running: &Path) -> Option<String> {
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !is_build_folder(&name) {
        return Some(format!("{} is not a build's own folder (named mangrove or mangrove-...): it stays where it is.", src.display()));
    }
    if programs_in(src).is_empty() {
        return Some(format!("{} has no mangrove.exe", src.display()));
    }
    if src.join("game_scarlett_master.exe").exists() || src.join("data").exists() {
        return Some(format!("{} holds the game or saves: it stays where it is.", src.display()));
    }
    let running_dir = running.parent().unwrap_or(running);
    if running_dir.starts_with(src) || same_path(running_dir, src) {
        return Some("This build is the one running this window: it cannot be moved.".to_owned());
    }
    if library.starts_with(src) {
        return Some("the library is inside that folder".to_owned());
    }
    None
}

/// Moves a build's folder into the library (a rename; across drives a copy, then the original is
/// removed). The new folder. Refused for a folder [`not_movable`] names.
pub(crate) fn move_to_library(src: &Path, library: &Path) -> Result<PathBuf, String> {
    if let Some(why) = not_movable(src, library, &std::env::current_exe().unwrap_or_default()) {
        return Err(why);
    }
    std::fs::create_dir_all(library).map_err(|e| format!("{}: {e}", library.display()))?;
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "build".to_owned());
    let dest = library.join(library_name(&name));
    if dest.exists() {
        return Err(format!("{} is there already", dest.display()));
    }
    match std::fs::rename(src, &dest) {
        Ok(()) => return Ok(dest),
        // ERROR_NOT_SAME_DEVICE: another drive, so copied and then removed. Any other refusal (a file in
        // use, no access) is reported and nothing is removed.
        Err(e) if e.raw_os_error() != Some(17) => return Err(format!("{} could not be moved: {e}", src.display())),
        Err(_) => {}
    }
    let copied = add_to_library(src, library)?;
    std::fs::remove_dir_all(src).map_err(|e| format!("copied to {}, but {} could not be removed: {e}", copied.display(), src.display()))?;
    Ok(copied)
}

// ---------------------------------------------------------------------------------------------
// Zips
// ---------------------------------------------------------------------------------------------

/// A `mangrove-build*.zip` to unpack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Zip {
    pub path: PathBuf,
    /// `34` in `mangrove-build34.zip`.
    pub build: Option<String>,
    pub size: u64,
}

/// `34` in `mangrove-build34.zip` or `mangrove-build34 (1).zip`.
pub(crate) fn zip_build(name: &str) -> Option<String> {
    let n = name.to_ascii_lowercase();
    let rest = n.strip_prefix("mangrove-build")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

/// The Downloads folder.
pub(crate) fn downloads() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join("Downloads"))
}

/// The zips named `mangrove-build*.zip` in `folder`.
pub(crate) fn zips(folder: &Path) -> Vec<Zip> {
    let mut out: Vec<Zip> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let l = name.to_ascii_lowercase();
            (l.starts_with("mangrove-build") && l.ends_with(".zip") && e.path().is_file()).then(|| Zip {
                build: zip_build(&name),
                size: e.metadata().map_or(0, |m| m.len()),
                path: e.path(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let n = |z: &Zip| z.build.as_deref().and_then(|b| b.parse::<u64>().ok()).unwrap_or(0);
        n(b).cmp(&n(a))
    });
    out
}

/// Where a zip of `build` unpacks to in the library folder: `mangrove-build34`.
pub(crate) fn unpack_target(game_dir: &Path, name: &str) -> PathBuf {
    game_dir.join(format!("mangrove-{}", name.trim_start_matches("mangrove-").trim_end_matches(".zip")))
}

/// Unpacks `zip` (a folder `mangrove` inside, as the release zips have) as `dest`. The folder
/// is made beside `dest` first and moved in, so a half-unpacked build is never there.
pub(crate) fn unpack(zip: &Path, dest: &Path) -> Result<PathBuf, String> {
    if dest.exists() {
        return Err(format!("{} is there already", dest.display()));
    }
    let parent = dest.parent().ok_or("no folder to unpack into")?;
    let tmp = parent.join(format!(".mangrove-unpack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let done = (|| {
        // Windows' own bsdtar: it refuses names with `..` or a drive and leaves no link to write
        // through (zip-slip), and it is the one in System32, not another `tar` on the PATH.
        run_quiet(Command::new(system_tool("tar.exe")).arg("-xf").arg(zip).arg("-C").arg(&tmp))?;
        // The release has `mangrove\mangrove.exe`; a zip made by hand may have the files at its top.
        let inner = std::fs::read_dir(&tmp)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.is_dir() && !programs_in(p).is_empty())
            .or_else(|| (!programs_in(&tmp).is_empty()).then(|| tmp.clone()))
            .ok_or_else(|| format!("{} has no mangrove.exe", zip.display()))?;
        std::fs::rename(&inner, dest).map_err(|e| format!("{}: {e}", dest.display()))
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    done.map(|()| dest.to_path_buf())
}

/// A program Windows ships, by its full path in System32 (the name alone where that is unknown).
pub(crate) fn system_tool(name: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32").join(name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

pub(crate) fn run_quiet(cmd: &mut Command) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let out = cmd
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", cmd.get_program().to_string_lossy()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!("{} failed: {}", cmd.get_program().to_string_lossy(), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

// ---------------------------------------------------------------------------------------------
// GitHub
// ---------------------------------------------------------------------------------------------

/// A release of [`REPO`] with a zip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Release {
    pub tag: String,
    pub name: String,
    /// `2026-12-11T01:33:05Z`.
    pub published: String,
    pub prerelease: bool,
    pub zip_name: String,
    pub zip_url: String,
    pub zip_size: u64,
}

impl Release {
    /// The build number in the tag (`build34`).
    pub(crate) fn build(&self) -> Option<String> {
        let d: String = self.tag.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
        (!d.is_empty()).then_some(d)
    }

    /// Why this release is not downloaded: its zip is not one of [`REPO`]'s release files over HTTPS,
    /// or its tag or file name could name a place outside the library. `None`: it is fine.
    pub(crate) fn unusable(&self) -> Option<String> {
        let prefix = format!("https://github.com/{REPO}/releases/download/");
        let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        if !self.zip_url.starts_with(&prefix) || self.zip_url[prefix.len()..].contains("..") {
            return Some(format!("the release's zip is not a file of {REPO}'s releases: not downloaded"));
        }
        if !plain(&self.tag) || !plain(&self.zip_name) {
            return Some("the release's name has characters a folder cannot take: not downloaded".to_owned());
        }
        None
    }

    /// Where it unpacks to in `game_dir`: `mangrove-build34`.
    pub(crate) fn folder(&self, game_dir: &Path) -> PathBuf {
        unpack_target(game_dir, &self.tag)
    }
}

/// The releases of the repository, newest first. Needs the network.
pub(crate) fn releases() -> Result<Vec<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=30");
    let body = run_quiet(Command::new(system_tool("curl.exe")).args([
        "-sS",
        "-L",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "20",
        "-H",
        "User-Agent: mangrove-launcher",
        "-H",
        "Accept: application/vnd.github+json",
        &url,
    ]))?;
    parse_releases(&body)
}

/// The releases in GitHub's answer (`json` mini-reader below): those with a `.zip` asset.
pub(crate) fn parse_releases(body: &str) -> Result<Vec<Release>, String> {
    let v = json::parse(body)?;
    let list = v.as_array().ok_or_else(|| match v.get("message").and_then(json::Value::as_str) {
        Some(m) => format!("GitHub says: {m}"),
        None => "GitHub's answer is not a list of releases".to_owned(),
    })?;
    let mut out = Vec::new();
    for r in list {
        if r.get("draft").and_then(json::Value::as_bool) == Some(true) {
            continue;
        }
        let s = |k: &str| r.get(k).and_then(json::Value::as_str).unwrap_or("").to_owned();
        let zip = r.get("assets").and_then(json::Value::as_array).and_then(|a| {
            a.iter().find(|a| a.get("name").and_then(json::Value::as_str).is_some_and(|n| n.to_ascii_lowercase().ends_with(".zip")))
        });
        let Some(zip) = zip else { continue };
        out.push(Release {
            tag: s("tag_name"),
            name: s("name"),
            published: s("published_at"),
            prerelease: r.get("prerelease").and_then(json::Value::as_bool) == Some(true),
            zip_name: zip.get("name").and_then(json::Value::as_str).unwrap_or("").to_owned(),
            zip_url: zip.get("browser_download_url").and_then(json::Value::as_str).unwrap_or("").to_owned(),
            zip_size: zip.get("size").and_then(json::Value::as_f64).unwrap_or(0.0) as u64,
        });
    }
    Ok(out)
}

/// Downloads `release`'s zip into `<library>\mangrove-downloads` and unpacks it as
/// `<library>\mangrove-<tag>`; the zip is deleted once unpacked. The folder. Nothing goes into the
/// game's folder.
pub(crate) fn download(release: &Release, library: &Path) -> Result<PathBuf, String> {
    if let Some(why) = release.unusable() {
        return Err(why);
    }
    let dest = release.folder(library);
    if dest.exists() {
        return Err(format!("{} is there already", dest.display()));
    }
    let dl = library.join("mangrove-downloads");
    std::fs::create_dir_all(&dl).map_err(|e| format!("{}: {e}", dl.display()))?;
    let part = dl.join(format!("{}.part", release.zip_name));
    // HTTPS only, the redirect to GitHub's file host too; a stalled transfer ends (under 1 KB/s for
    // a minute) instead of holding the page.
    let got = run_quiet(
        Command::new(system_tool("curl.exe"))
            .args(["-sS", "-L", "--fail", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "30", "--speed-limit", "1024", "--speed-time", "60"])
            .args(["--max-time", "7200", "--max-filesize", "2147483648"])
            .args(["-H", "User-Agent: mangrove-launcher", "-o"])
            .arg(&part)
            .arg(&release.zip_url),
    );
    if let Err(e) = got {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let zip = dl.join(&release.zip_name);
    std::fs::rename(&part, &zip).map_err(|e| format!("{}: {e}", zip.display()))?;
    let folder = unpack(&zip, &dest)?;
    let _ = std::fs::remove_file(&zip);
    Ok(folder)
}

/// Just enough JSON for GitHub's answer.
pub(crate) mod json {
    #[derive(Debug, Clone, PartialEq)]
    pub(crate) enum Value {
        Null,
        Bool(bool),
        Num(f64),
        Str(String),
        Arr(Vec<Value>),
        Obj(Vec<(String, Value)>),
    }

    impl Value {
        pub(crate) fn get(&self, key: &str) -> Option<&Value> {
            match self {
                Value::Obj(o) => o.iter().find(|(k, _)| k == key).map(|(_, v)| v),
                _ => None,
            }
        }
        pub(crate) fn as_str(&self) -> Option<&str> {
            if let Value::Str(s) = self { Some(s) } else { None }
        }
        pub(crate) fn as_bool(&self) -> Option<bool> {
            if let Value::Bool(b) = self { Some(*b) } else { None }
        }
        pub(crate) fn as_f64(&self) -> Option<f64> {
            if let Value::Num(n) = self { Some(*n) } else { None }
        }
        pub(crate) fn as_array(&self) -> Option<&Vec<Value>> {
            if let Value::Arr(a) = self { Some(a) } else { None }
        }
    }

    pub(crate) fn parse(text: &str) -> Result<Value, String> {
        let mut p = P { b: text.as_bytes(), i: 0, depth: 0 };
        let v = p.value()?;
        p.ws();
        if p.i == p.b.len() { Ok(v) } else { Err(format!("JSON: text after the value at {}", p.i)) }
    }

    struct P<'a> {
        b: &'a [u8],
        i: usize,
        depth: usize,
    }

    impl P<'_> {
        fn ws(&mut self) {
            while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
        }

        fn eat(&mut self, lit: &str, v: Value) -> Result<Value, String> {
            if self.b[self.i..].starts_with(lit.as_bytes()) {
                self.i += lit.len();
                Ok(v)
            } else {
                Err(format!("JSON: unexpected text at {}", self.i))
            }
        }

        fn value(&mut self) -> Result<Value, String> {
            self.ws();
            self.depth += 1;
            if self.depth > 64 {
                return Err("JSON: nested too deep".to_owned());
            }
            let v = match self.b.get(self.i) {
                None => Err("JSON: ends too soon".to_owned()),
                Some(b'{') => {
                    self.i += 1;
                    let mut o = Vec::new();
                    loop {
                        self.ws();
                        if self.b.get(self.i) == Some(&b'}') {
                            self.i += 1;
                            break;
                        }
                        let k = self.string()?;
                        self.ws();
                        if self.b.get(self.i) != Some(&b':') {
                            return Err(format!("JSON: ':' expected at {}", self.i));
                        }
                        self.i += 1;
                        o.push((k, self.value()?));
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b'}') => {}
                            _ => return Err(format!("JSON: ',' or '}}' expected at {}", self.i)),
                        }
                    }
                    Ok(Value::Obj(o))
                }
                Some(b'[') => {
                    self.i += 1;
                    let mut a = Vec::new();
                    loop {
                        self.ws();
                        if self.b.get(self.i) == Some(&b']') {
                            self.i += 1;
                            break;
                        }
                        a.push(self.value()?);
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b']') => {}
                            _ => return Err(format!("JSON: ',' or ']' expected at {}", self.i)),
                        }
                    }
                    Ok(Value::Arr(a))
                }
                Some(b'"') => self.string().map(Value::Str),
                Some(b't') => self.eat("true", Value::Bool(true)),
                Some(b'f') => self.eat("false", Value::Bool(false)),
                Some(b'n') => self.eat("null", Value::Null),
                Some(_) => {
                    let s = self.i;
                    while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                        self.i += 1;
                    }
                    std::str::from_utf8(&self.b[s..self.i]).ok().and_then(|t| t.parse().ok()).map(Value::Num).ok_or(format!("JSON: not a value at {s}"))
                }
            };
            self.depth -= 1;
            v
        }

        fn string(&mut self) -> Result<String, String> {
            if self.b.get(self.i) != Some(&b'"') {
                return Err(format!("JSON: a string expected at {}", self.i));
            }
            self.i += 1;
            let mut out: Vec<u8> = Vec::new();
            loop {
                let Some(&c) = self.b.get(self.i) else { return Err("JSON: a string is not closed".to_owned()) };
                self.i += 1;
                match c {
                    b'"' => break,
                    b'\\' => {
                        let e = *self.b.get(self.i).ok_or("JSON: a string ends in a backslash")?;
                        self.i += 1;
                        match e {
                            b'n' => out.push(b'\n'),
                            b't' => out.push(b'\t'),
                            b'r' => out.push(b'\r'),
                            b'b' | b'f' => out.push(b' '),
                            b'u' => {
                                let hex = self.b.get(self.i..self.i + 4).and_then(|h| std::str::from_utf8(h).ok()).ok_or("JSON: bad \\u")?;
                                let n = u32::from_str_radix(hex, 16).map_err(|_| "JSON: bad \\u".to_owned())?;
                                self.i += 4;
                                let ch = char::from_u32(n).unwrap_or('\u{fffd}');
                                let mut buf = [0u8; 4];
                                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                            }
                            other => out.push(other),
                        }
                    }
                    c => out.push(c),
                }
            }
            Ok(String::from_utf8_lossy(&out).into_owned())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The `larp builds` command
// ---------------------------------------------------------------------------------------------

/// `larp builds`: the builds on this PC and the numbers per build; with `releases`, GitHub's.
/// `game` names the game's folder, else options.ini's beside the program, else a look for it.
pub(crate) fn command(game: Option<PathBuf>, with_releases: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    let own = std::env::current_exe().context("the program's path")?;
    let own_dir = own.parent().map(Path::to_path_buf).unwrap_or_default();
    let ini = own_dir.join("options.ini");
    let game = game
        .or_else(|| ini_get(&ini, "game_dir").map(PathBuf::from).filter(|d| d.is_dir()))
        .or_else(|| crate::play::find_game_folder(&own_dir));
    let chosen_exe = chosen(&ini);
    let mut extra = extra_folders(&ini);
    extra.push(library(&ini));
    let list = list(&own, game.as_deref(), &extra, chosen_exe.as_deref());
    println!("game folder: {}", game.as_ref().map_or("not found".to_owned(), |g| g.display().to_string()));
    println!("\nbuilds on this PC ({}):", list.len());
    for b in &list {
        println!("  {}", b.line());
        if b.known == Known::Unknown {
            println!("      (no stamp in the file and no session of it in the history)");
        }
    }
    if let Some(dl) = downloads() {
        let z = zips(&dl);
        if !z.is_empty() {
            println!("\nzips in {}:", dl.display());
            for z in z {
                let lib = library(&ini);
                let dest = Some(unpack_target(&lib, &z.path.file_stem().unwrap_or_default().to_string_lossy()));
                let state = match dest {
                    Some(d) if d.exists() => "unpacked".to_owned(),
                    Some(d) => format!("to unpack as {}", d.file_name().unwrap_or_default().to_string_lossy()),
                    None => "no game folder to unpack into".to_owned(),
                };
                println!("  {}  {:.1} MB  {state}", z.path.file_name().unwrap_or_default().to_string_lossy(), z.size as f64 / 1_048_576.0);
            }
        }
    }
    // The first time: the game's earlier logs go in (safe to repeat).
    if let Some(g) = &game {
        let n = crate::history::seed(&g.join("mangrove-logs"));
        if n > 0 {
            println!("\nseeded {n} earlier sessions from {}", g.join("mangrove-logs").display());
        }
    }
    let history = crate::history::load();
    let path = crate::history::history_path().map_or(String::new(), |p| p.display().to_string());
    println!("\nplay history: {} sessions ({path})", history.len());
    let stats = crate::history::per_build(&history);
    if !stats.is_empty() {
        let rows = crate::history::table_rows(&stats);
        let mut widths: Vec<usize> = crate::history::HEADERS.iter().map(|h| h.chars().count()).collect();
        for r in &rows {
            for (w, c) in widths.iter_mut().zip(r) {
                *w = (*w).max(c.chars().count());
            }
        }
        let line = |cells: Vec<&str>| {
            let s: Vec<String> = cells.iter().zip(&widths).map(|(c, w)| format!("{c:<w$}")).collect();
            println!("  {}", s.join("  ").trim_end());
        };
        line(crate::history::HEADERS.to_vec());
        for r in &rows {
            line(r.iter().map(String::as_str).collect());
        }
    }
    if with_releases {
        println!("\nreleases of {REPO}:");
        match releases() {
            Ok(rs) => {
                for r in rs {
                    let here = game.as_ref().is_some_and(|g| r.folder(g).exists());
                    println!(
                        "  {}  {}  {}  {:.0} MB{}{}",
                        r.tag,
                        r.name,
                        r.published.split('T').next().unwrap_or(""),
                        r.zip_size as f64 / 1_048_576.0,
                        if r.prerelease { "  pre-release" } else { "" },
                        if here { "  (on this PC)" } else { "" }
                    );
                }
            }
            Err(e) => println!("  not read: {e}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mangrove-builds-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fake_exe(dir: &Path, name: &str, mark: Option<&str>) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let mut bytes = vec![0x4d, 0x5a, 0, 0, 7, 7];
        if let Some(m) = mark {
            bytes.extend_from_slice(m.as_bytes());
            bytes.extend_from_slice(&[0, 1, 2]);
        }
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn the_stamp_is_found_in_the_bytes() {
        let mark = ["<<MANGROVE", "-STAMP build=34 commit=e0b6e2d>>"].concat();
        let mut bytes = b"MZ\0\0".to_vec();
        bytes.extend_from_slice(mark.as_bytes());
        assert_eq!(stamp_in(&bytes), Some(("34".to_owned(), "e0b6e2d".to_owned())));
        let none = ["<<MANGROVE", "-STAMP build= commit=>>"].concat();
        assert_eq!(stamp_in(none.as_bytes()), Some((String::new(), String::new())));
        assert_eq!(stamp_in(b"MZ nothing here"), None);
        // This program's own mark is what the build was made with.
        assert!(STAMP_MARK.starts_with("<<MANGROVE-STAMP build="));
    }

    #[test]
    fn builds_are_found_beside_and_in_added_folders() {
        let game = temp("game");
        let own_dir = game.join("mangrove");
        let own = fake_exe(&own_dir, "mangrove.exe", None);
        fake_exe(&own_dir, "mangrove-b30.exe", None);
        fake_exe(&own_dir, "mangrove-game.exe", Some("x"));
        fake_exe(&game.join("mangrove-build33"), "mangrove.exe", Some(&["<<MANGROVE", "-STAMP build=33 commit=cafe123>>"].concat()));
        fake_exe(&game.join("mangrove-run"), "mangrove.exe", None);
        fake_exe(&game.join("mangrove-logs"), "mangrove.exe", None);
        fake_exe(&game.join("other"), "mangrove.exe", None);
        let added = temp("added");
        fake_exe(&added, "mangrove.exe", Some(&["<<MANGROVE", "-STAMP build= commit=ab12>>"].concat()));
        let chosen33 = game.join("mangrove-build33").join("mangrove.exe");
        let l = list(&own, Some(&game), &[added.clone()], Some(&chosen33));
        let names: Vec<String> = l.iter().map(|b| format!("{}\\{}", b.folder(), b.exe.file_name().unwrap().to_string_lossy())).collect();
        assert_eq!(l.len(), 4, "{names:?}");
        assert!(l[0].running && l[0].known == Known::Running);
        let b33 = l.iter().find(|b| b.build == "33").unwrap();
        assert_eq!((b33.commit.as_str(), b33.known, b33.origin, b33.chosen), ("cafe123", Known::Marker, Origin::Sibling, true));
        assert_eq!(b33.label(), "build 33 (cafe123)");
        let a = l.iter().find(|b| b.origin == Origin::Added).unwrap();
        assert_eq!(a.label(), "unnumbered build (ab12)");
        assert!(l.iter().any(|b| b.known == Known::Unknown && b.label() == "unknown build"));
        let _ = std::fs::remove_dir_all(&game);
        let _ = std::fs::remove_dir_all(&added);
    }

    #[test]
    fn the_choice_and_the_folders_live_in_options_ini() {
        let d = temp("ini");
        let ini = d.join("options.ini");
        std::fs::write(&ini, "; options\r\ngame_dir = C:\\Games\\A;B\r\nconsole = x\r\n").unwrap();
        let exe = fake_exe(&d.join("mangrove-build33"), "mangrove.exe", None);
        assert_eq!(chosen(&ini), None);
        // A choice is stale only when the chosen build is older and the choice older than this one.
        assert!(stale_choice(Some(63), Some(60), None));
        assert!(stale_choice(Some(63), Some(60), Some(61)));
        assert!(!stale_choice(Some(63), Some(60), Some(63)));
        assert!(!stale_choice(Some(63), Some(60), Some(64)));
        assert!(!stale_choice(Some(63), Some(64), None));
        assert!(!stale_choice(Some(63), Some(63), None));
        assert!(!stale_choice(None, Some(60), None));
        assert!(!stale_choice(Some(63), None, None));
        set_chosen(&ini, Some(&exe)).unwrap();
        assert_eq!(chosen(&ini), Some(exe.clone()));
        set_chosen(&ini, None).unwrap();
        assert_eq!(chosen(&ini), None);
        add_folder(&ini, Path::new("D:\\builds\\a#1")).unwrap();
        add_folder(&ini, Path::new("D:\\builds\\b")).unwrap();
        add_folder(&ini, Path::new("d:\\builds\\B")).unwrap();
        assert_eq!(extra_folders(&ini), [PathBuf::from("D:\\builds\\a#1"), PathBuf::from("D:\\builds\\b")]);
        remove_folder(&ini, Path::new("D:\\builds\\a#1")).unwrap();
        assert_eq!(extra_folders(&ini), [PathBuf::from("D:\\builds\\b")]);
        // The other lines are kept.
        assert_eq!(ini_get(&ini, "game_dir").as_deref(), Some("C:\\Games\\A;B"));
        assert_eq!(ini_get(&ini, "console").as_deref(), Some("x"));
        // Nothing to hand off to the same program, or without a choice.
        assert_eq!(hand_off(None, &exe, false, false, &HandOver::default()), None);
        assert_eq!(hand_off(Some(&exe), &exe, false, false, &HandOver::default()), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn zips_in_downloads() {
        assert_eq!(zip_build("mangrove-build34.zip").as_deref(), Some("34"));
        assert_eq!(zip_build("Mangrove-build7 (1).zip").as_deref(), Some("7"));
        assert_eq!(zip_build("mangrove-logs.zip"), None);
        let d = temp("zips");
        for n in ["mangrove-build30.zip", "mangrove-build34.zip", "mangrove-logs.zip", "notes.txt"] {
            std::fs::write(d.join(n), b"zip").unwrap();
        }
        let z = zips(&d);
        assert_eq!(z.iter().map(|z| z.build.clone().unwrap()).collect::<Vec<_>>(), ["34", "30"]);
        assert_eq!(unpack_target(Path::new("C:\\G"), "mangrove-build34"), PathBuf::from("C:\\G\\mangrove-build34"));
        assert_eq!(unpack_target(Path::new("C:\\G"), "build34"), PathBuf::from("C:\\G\\mangrove-build34"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn github_releases_are_read() {
        let body = r#"[{"url":"u","author":{"login":"x","id":1},"tag_name":"build34","name":"Mangrove build 34",
            "draft":false,"prerelease":false,"published_at":"2026-12-11T01:33:05Z",
            "assets":[{"name":"notes.txt","size":3,"browser_download_url":"https://x/notes.txt"},
            {"url":"a","uploader":{"login":"x"},"name":"mangrove-build34.zip","size":123456789,
             "browser_download_url":"https://github.com/Skyfrye/mangrove/releases/download/build34/mangrove-build34.zip"}],
            "body":"line \"quoted\" \u00e9\nnext"},
            {"tag_name":"build33","name":"Build 33","draft":true,"assets":[]},
            {"tag_name":"build1","name":"No zip","draft":false,"assets":[]}]"#;
        let r = parse_releases(body).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].tag.as_str(), r[0].zip_size, r[0].build().as_deref()), ("build34", 123_456_789, Some("34")));
        assert!(r[0].zip_url.ends_with("/build34/mangrove-build34.zip"));
        assert_eq!(r[0].folder(Path::new("C:\\G")), PathBuf::from("C:\\G\\mangrove-build34"));
        let e = parse_releases(r#"{"message":"API rate limit exceeded"}"#).unwrap_err();
        assert!(e.contains("rate limit"), "{e}");
        assert!(parse_releases("[{").is_err());
        // Only the repository's own release files over HTTPS, with plain names, are downloaded.
        assert_eq!(r[0].unusable(), None);
        let with = |f: &dyn Fn(&mut Release)| {
            let mut x = r[0].clone();
            f(&mut x);
            x.unusable()
        };
        assert!(with(&|x| x.zip_url = "http://github.com/Skyfrye/mangrove/releases/download/build34/m.zip".into()).is_some());
        assert!(with(&|x| x.zip_url = "https://github.com/someone/else/releases/download/build34/m.zip".into()).is_some());
        assert!(with(&|x| x.zip_url = "https://github.com/Skyfrye/mangrove-evil/releases/download/b/m.zip".into()).is_some());
        assert!(with(&|x| x.zip_url = "https://github.com/Skyfrye/mangrove/releases/download/../../x/m.zip".into()).is_some());
        assert!(with(&|x| x.tag = "../../escape".into()).is_some());
        assert!(with(&|x| x.tag = "a\\b".into()).is_some());
        assert!(with(&|x| x.zip_name = "..\\x.zip".into()).is_some());
        assert!(with(&|x| x.zip_name = "x.zip:stream".into()).is_some());
    }

    #[test]
    fn the_hand_off_starts_the_chosen_build_once_with_the_same_choices() {
        let over = HandOver {
            options_ini: PathBuf::from("C:\\P\\options.ini"),
            this_start: vec![("light".into(), "on".into())],
            env: vec![("LARP_FRAME_GENERATION".into(), "2x".into()), ("LARP_UPSCALER_SCALE".into(), "0.58".into())],
        };
        let cmd = hand_off_command(Path::new("C:\\L\\mangrove-build30\\mangrove.exe"), true, true, &over);
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["play", "--series-s", "--intro"]);
        let env: std::collections::HashMap<String, String> =
            cmd.get_envs().filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))).collect();
        assert_eq!(env["MANGROVE_HANDED_OFF"], "1");
        assert_eq!(env["MANGROVE_OPTIONS"], "C:\\P\\options.ini");
        assert_eq!(pairs(&env["MANGROVE_THIS_START"]), over.this_start);
        assert_eq!(pairs(&env["MANGROVE_THIS_START_ENV"]), over.env);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("C:\\L\\mangrove-build30")));
        // Nothing to hand off: no choice, the program itself, not a program.
        let own = Path::new("C:\\L\\mangrove\\mangrove.exe");
        assert!(hand_off(None, own, false, false, &over).is_none());
        assert!(hand_off(Some(own), own, false, false, &over).is_none());
        assert!(hand_off(Some(Path::new("C:\\L\\run.bat")), own, false, false, &over).is_none());
    }

    #[test]
    fn only_a_builds_own_folder_is_moved() {
        let base = std::env::temp_dir().join(format!("mangrove-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("library");
        let running = base.join("pkg").join("mangrove.exe");
        // A folder the player added that holds other things: not a build's own folder.
        fake_exe(&base.join("Games"), "mangrove.exe", None);
        assert!(not_movable(&base.join("Games"), &lib, &running).is_some());
        assert!(move_to_library(&base.join("Games"), &lib).is_err());
        assert!(base.join("Games").join("mangrove.exe").is_file(), "left as it was");
        // The game's folder, or a package with its saves: never.
        fake_exe(&base.join("mangrove-g"), "mangrove.exe", None);
        std::fs::write(base.join("mangrove-g").join("game_scarlett_master.exe"), b"x").unwrap();
        assert!(not_movable(&base.join("mangrove-g"), &lib, &running).is_some());
        fake_exe(&base.join("mangrove-d"), "mangrove.exe", None);
        std::fs::create_dir_all(base.join("mangrove-d").join("data")).unwrap();
        assert!(not_movable(&base.join("mangrove-d"), &lib, &running).is_some());
        // The running program's package (its exe there or in its bin): never.
        let pkg = base.join("mangrove-run1");
        fake_exe(&pkg, "mangrove-old.exe", None);
        assert!(not_movable(&pkg, &lib, &pkg.join("bin").join("mangrove.exe")).is_some());
        assert!(not_movable(&pkg, &lib, &pkg.join("mangrove.exe")).is_some());
        // A build's own folder is fine.
        assert!(not_movable(&pkg, &lib, &running).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_library_takes_builds_by_copy_or_move_and_never_into_the_game_folder() {
        let base = std::env::temp_dir().join(format!("mangrove-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (game, lib) = (base.join("game"), base.join("library"));
        fake_exe(&game.join("mangrove-build33"), "mangrove.exe", Some(&["<<MANGROVE", "-STAMP build=33 commit=cafe123>>"].concat()));
        std::fs::create_dir_all(game.join("mangrove-build33").join("D3D12")).unwrap();
        std::fs::write(game.join("mangrove-build33").join("D3D12").join("x.dll"), b"x").unwrap();
        fake_exe(&base.join("elsewhere"), "mangrove.exe", None);
        // The setting: default, then the player's.
        let ini = base.join("options.ini");
        std::fs::write(&ini, "; o\r\n").unwrap();
        assert_eq!(library(&ini), default_library().unwrap_or_else(|| PathBuf::from("builds")));
        set_library(&ini, Some(&lib)).unwrap();
        assert_eq!(library(&ini), lib);
        // A folder with a program is copied in (named like a build); the original stays.
        let copied = add_to_library(&base.join("elsewhere"), &lib).unwrap();
        assert_eq!(copied, lib.join("mangrove-elsewhere"));
        assert!(base.join("elsewhere").join("mangrove.exe").is_file() && copied.join("mangrove.exe").is_file());
        assert!(add_to_library(&base.join("elsewhere"), &lib).is_err(), "twice");
        assert!(add_to_library(&base, &lib).is_err(), "no program in it");
        // A build in the game's folder is moved, with what is inside it.
        let moved = move_to_library(&game.join("mangrove-build33"), &lib).unwrap();
        assert_eq!(moved, lib.join("mangrove-build33"));
        assert!(!game.join("mangrove-build33").exists() && moved.join("D3D12").join("x.dll").is_file());
        // The list finds the library's builds by the stamp, with the library as a folder to search.
        let own = base.join("own").join("mangrove.exe");
        let found = list(&own, Some(&game), &[lib.clone()], None);
        assert!(found.iter().any(|b| b.build == "33" && b.dir == moved), "{found:?}");
        // Downloads and unpacks target the library.
        assert_eq!(unpack_target(&lib, "mangrove-build34.zip"), lib.join("mangrove-build34"));
        assert_eq!(library_name("build35"), "mangrove-build35");
        let _ = std::fs::remove_dir_all(&base);
    }
}
