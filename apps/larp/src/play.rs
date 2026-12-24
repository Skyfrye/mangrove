//! `larp` with no command (a double-click in Explorer), or `larp play`: the player's launcher, in the
//! program itself. One program for both consoles: it asks whether the title runs as an Xbox
//! Series X or an Xbox Series S (remembered when asked to), sets the layer up as the package's
//! scripts did, starts `larp run` on the title and waits for it.
//!
//! The package's folder is the program's own (or the one above, when the program sits in a `bin`
//! folder). In it: `options.ini` (made at the first start, every key explained), `bindings.ini`
//! (the player's keys, optional), and the folders the program fills: `cache\` and `data\` (the
//! game's saves and settings).
//!
//! The logs go into the game's own folder, `<game folder>\mangrove-logs\` ([`LOG_FOLDER`],
//! [`open_logs`]): `launcher.log` this launcher's, `play.log` the game's (with the GPU watch's lines
//! at its end), `crashes.log` the game's crash reports (`LARP_CRASH_LOG`, `run.rs`). Only while the
//! game's folder is not known, or when it cannot be written, they go to `logs\` in the package's
//! folder, and `launcher.log` says why; its first line says where they go. Every box of a failed
//! start names the log.
//!
//! Under `bin\`: SDL3, the upscalers' libraries (`dlss`, `fsr`, `streamline`) and the scripts
//! (`libraries.ps1` downloads the upscalers, `gpu-watch.ps1` records Windows' GPU events). The
//! replacement shaders are in the program itself (`larp_gpu::shader_replace`, `build.rs`);
//! `D3D12\` beside it holds the Agility SDK's runtime (`agility.rs`).
//!
//! First of all the package is checked ([`package_problem`]): started from inside a zip (the
//! program alone in the temporary folder, where Explorer and other archive openers put the one
//! file they run) or with its own files missing, a box says what to do and nothing else happens.
//! Missing upscalers do not stop it (step 3 below).
//!
//! No start fails without a word: the game's non-zero exit shows a box with its own error line
//! from `play.log` ([`error_in_log`]) and the log's path; an error of the launcher itself, or its
//! panic, shows one too. Dialogs are for the player ([`dialogs_policy`]): this path (a
//! double-click, a shortcut, an archive opener, a terminal) shows them, but not with
//! `LARP_NO_DIALOGS=1`, nor when a script captures the output (standard output and standard
//! error each a file or a pipe). Then nothing waits on a person: what a box would say goes to
//! standard error and `launcher.log`, the console is options.ini's (else the one the card
//! suggests), no download and no administrator prompt is offered, and the exit code is the
//! game's (1 for a start that was stopped). The harness starts `larp run` directly, which shows
//! no dialog at all.
//!
//! In turn: the game's folder (options.ini; else looked for on every drive; else asked for with
//! Windows' folder picker), the console (options.ini's `console = x|s`, or asked; holding Shift at
//! the start asks again), the upscalers' libraries (offered for download once while missing),
//! the program the game runs as ([`run_copy`]), the PC key icons (`larp pc-icons`, unless a
//! controller is connected at the start), the switches, then the game.
//!
//! The game runs as a copy of this program in the game's folder, `<game folder>\mangrove-run\`
//! ([`RUN_FOLDER`]), under a file name no NVIDIA driver profile has ([`RUN_EXE`]), with `D3D12\`
//! beside it; each file is copied only when its bytes differ. In any driver profile the driver
//! loads its Smooth Motion layer into the game (~0.8 GB of the card, `larp_gpu::nvprofile`), and
//! every tester who ran an earlier build has mangrove.exe in our profile "larp". The path stays
//! the same from one build to the next, wherever a build is unpacked, so the driver's compiled
//! shaders (kept by the program's path) carry over; a build unpacked into a new folder takes the
//! newest earlier build's `cache\` by a rename at its first start ([`carry_cache`]), so the
//! layer's translations and pipeline blobs do too. Nothing is written into the driver's settings
//! (no administrator prompt); `larp nvprofile` on the copy says in launcher.log which profile it is
//! in. The exception ([`profile_wanted`], 2026-12-11, BACKLOG 1r): on an NVIDIA card of more than
//! 10 GB (`LARP_NV_PROFILE` unset or `auto`), or with `LARP_NV_PROFILE=1` (the environment or
//! options.ini's `switches`), the copy's driver profile gets NVIDIA's shader heap setting (1 GiB,
//! `larp nvprofile --write` run on the copy, as administrator once): without it the driver keeps
//! its 512 MiB default, and build 33 (the first without the profile) was removed from a 5080
//! tester's card after 656 s with no fault and no TDR, the signature of the 12-06 no-profile
//! crash. The copy keeps its path either way, so the driver's compiled shaders carry over.
//! `LARP_NV_PROFILE=0` writes nothing on any card. `LARP_LAUNCH_DRY=1` does every step but the
//! game's start (and the profile's write: it reads which profile the copy is in) and says the
//! command it would run.
//! Before the console question the PC is scanned (`pcscan.rs`): a `PC scan:` block in launcher.log
//! and at the top of play.log; the rule table (`autoset.rs`) suggests the console and gives the
//! switches and settings for this PC, each said as an `auto:` line, the player's own values kept.
//! Launched from Explorer the console window is let go at once, so only the game's window shows.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};

/// The launcher window (`launcher.rs`): the console question's place at a double-click.
#[path = "launcher.rs"]
pub mod launcher;

/// The title's executable in its folder.
pub(crate) const TITLE_EXE: &str = "game_scarlett_master.exe";
/// `CREATE_NO_WINDOW`: a console program started with no console window.
const NO_WINDOW: u32 = 0x0800_0000;

/// What `larp play` takes; a double-click is `Args::default()`.
#[derive(Default, Clone, Copy)]
pub struct Args {
    /// The console, in place of options.ini's and of the question.
    pub console: Option<crate::Console>,
    /// Ask which console even when options.ini names one.
    pub ask: bool,
    /// Keep the title's intro video (`-skipToIIS` is passed otherwise).
    pub intro: bool,
}

/// The launcher's lines: into `launcher.log` in the logs' folder ([`open_logs`]; kept until it is
/// known), and onto the console when there is one to see.
struct Say {
    file: Option<File>,
    console: bool,
    /// The lines said before the logs' folder was known.
    early: Vec<String>,
}

impl Say {
    fn new(console: bool) -> Say {
        Say { file: None, console, early: Vec::new() }
    }

    fn line(&mut self, s: &str) {
        if self.console {
            println!("{s}");
        }
        match &mut self.file {
            Some(f) => {
                let _ = writeln!(f, "{s}");
            }
            None => self.early.push(s.to_owned()),
        }
    }

    /// `launcher.log` in `dir` (made if missing), `first` its first line, then the lines said so far.
    fn open(&mut self, dir: &Path, first: &str) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("launcher.log");
        let mut f = File::create(&path)?;
        writeln!(f, "{first}")?;
        for l in self.early.drain(..) {
            writeln!(f, "{l}")?;
        }
        self.file = Some(f);
        if self.console {
            println!("{first}");
        }
        Ok(path)
    }
}

/// The logs' folder in the game's folder.
pub(crate) const LOG_FOLDER: &str = "mangrove-logs";

/// The program's name in its boxes and log, and its folder in `%LOCALAPPDATA%`.
const APP: &str = "Mangrove";
pub(crate) const APP_DIR: &str = "mangrove";

/// The folder in `%LOCALAPPDATA%` of the builds before the rename (18 to 21).
const OLD_APP_DIR: &str = "larp-port";

/// `launcher.log` once it is open ([`open_logs`]): named in the boxes of [`run`], which also adds
/// the launcher's own errors to it.
static LAUNCHER_LOG: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

fn launcher_log() -> Option<PathBuf> {
    LAUNCHER_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Opens the logs' folder and `launcher.log` in it, and says where: `<game>\mangrove-logs`, where
/// the player finds them beside the game; else `<package>\logs` while the game's folder is not
/// known (`game` none) or when it cannot be written. The folder.
fn open_logs(say: &mut Say, game: Option<&Path>, root: &Path) -> PathBuf {
    let why = match game {
        Some(game) => {
            let dir = game.join(LOG_FOLDER);
            match say.open(&dir, &format!("logs: {} (the game's folder)", dir.display())) {
                Ok(log) => {
                    *LAUNCHER_LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(log);
                    return dir;
                }
                Err(e) => format!("the game's folder {} cannot be written: {e}", game.display()),
            }
        }
        None => "the game's folder is not known yet".to_owned(),
    };
    let dir = root.join("logs");
    match say.open(&dir, &format!("logs: {} ({why})", dir.display())) {
        Ok(log) => *LAUNCHER_LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(log),
        Err(e) => say.line(&format!("logs: none written, {why}, and {} cannot be written either: {e}", dir.display())),
    }
    dir
}

/// `text` added to `launcher.log`, when it is open.
fn note_in_log(text: &str) {
    if let Some(log) = launcher_log()
        && let Ok(mut f) = OpenOptions::new().append(true).open(log)
    {
        let _ = writeln!(f, "{text}");
    }
}

/// `\n\nLog: <launcher.log>` for a box, when it is open.
fn log_named() -> String {
    launcher_log().map(|l| format!("\n\nLog: {}", l.display())).unwrap_or_default()
}

/// options.ini's keys, their defaults and what each says, in the file's order.
pub(crate) const OPTIONS: [(&str, &str, &str); 24] = [
    ("game_dir", "", "the game's folder, the one with game_scarlett_master.exe (found or asked for at the first start)"),
    ("console", "ask", "the console the launcher window starts with: ask (the one suggested for this PC), x (Xbox Series X) or s (Xbox Series S)"),
    ("frame_rate", "60", "the frame rate cap: 30, 40, 60, 90 or 120 (90 and 120 for fast cards and frame generation on a high refresh display)"),
    ("resolution", "default", "default (the game's own setting) or 3840x2160, 2560x1440, 1920x1080, 1664x936, 1280x720"),
    ("ultrawide", "default", "21:9 and 32:9 screens: default (settings.ini's ultrawide, F10's Picture page, decides; off unless set there), auto (only on a screen wider than 16:9 with resolution at default), on or off (LARP_ULTRAWIDE)"),
    ("stream_budget", "default", "default (the console's own) or a number of MB, lower, for a card with less memory"),
    ("licenses", "all", "the add-ons you own: all, none, or ultimate,vcp"),
    ("mods_off", "", "the mods of the Mangrove folder's mods\\ that are off, their names there separated by | (the Mods page and Menyoo's Mods submenu write it)"),
    ("pc_icons", "auto", "keyboard and mouse pictures in place of the Xbox buttons: auto (unless a controller is connected at the start), on, off"),
    ("light", "off", "Light mode for low-end PCs: on (fewer people and cars, a shorter detail distance, a larger render size; LARP_LIGHT=1) or off (settings.ini's light_mode, F10's Picture page, decides); also a choice in the console question"),
    ("texture_detail", "auto", "auto (one or two levels down on cards with little memory) or full"),
    ("upscalers", "ask", "DLSS, frame generation and FSR libraries while they are missing: ask (once), skip"),
    ("gpu_watch", "on", "Windows' GPU events added to the game's log (mangrove-logs\\play.log in the game's folder): on or off"),
    ("nvprofile", "ask", "on NVIDIA cards (or with switches = LARP_NV_PROFILE=1; LARP_NV_PROFILE=0 never): NVIDIA's shader heap setting (2 GiB; 1 GiB before build 61) for mangrove-game.exe: ask (Windows' administrator prompt once, while it is not set) or skip"),
    ("nvprofile_removal", "0", "the launcher writes it: the unix time of the newest device removal in crashes.log that nvprofile = skip was turned back to ask for (one more question per new removal)"),
    ("pc_checks", "ask", "Windows settings that slow or close the game (pagefile, GPU scheduling): ask (offer the fix while one is wrong) or skip; the log has them either way"),
    ("rebar_notice", "ask", "the notice that Resizable BAR is off (the card's memory is then not written straight from the processor): ask (shown once, then this says shown) or shown"),
    ("link_notice", "ask", "the notice that the graphics card runs on 4 or fewer of its slot's 16 PCIe lanes: ask (shown once, then this says shown) or shown"),
    ("build", "", "the build PLAY starts: the path of its mangrove.exe (empty: this program); chosen in the launcher's Builds page (builds.rs)"),
    ("build_chosen_by", "", "the launcher writes it: the build number of the program that chose `build` (a choice of an older build made before a newer one was put in is cleared at its start)"),
    ("build_folders", "", "more folders to look for builds in, separated by | (the Builds page adds them)"),
    ("build_library", "", "the folder builds are kept in (downloads, unpacked zips, added builds), outside the game's folder; empty: %LOCALAPPDATA%\\mangrove\\builds (the Builds page changes it)"),
    ("survey", "ask", "the small questionnaire after a run (how it played, picture problems): ask or off"),
    ("switches", "", "more of the layer's switches, LARP_NAME=value separated by commas (only when asked to by whoever made the package)"),
];

/// options.ini: every key with its value, defaults where the file has none.
struct Options {
    ini: PathBuf,
    values: Vec<(String, String)>,
}

impl Options {
    fn read(ini: &Path, say: &mut Say) -> Options {
        let mut values: Vec<(String, String)> = OPTIONS.iter().map(|(k, d, _)| ((*k).to_owned(), (*d).to_owned())).collect();
        if !ini.is_file() {
            let mut text = String::from(
                "; Mangrove's options, read at every start. mangrove.exe writes game_dir and console here;\n\
                 ; the rest stays as written. A line left out has its default.\n",
            );
            for (k, d, what) in OPTIONS {
                text.push_str(&format!("\n; {k}: {what}\n{k} = {d}\n"));
            }
            if let Err(e) = std::fs::write(ini, text) {
                say.line(&format!("options.ini not written ({e}); the defaults"));
            }
        }
        let text = std::fs::read_to_string(ini).unwrap_or_default();
        for line in text.lines() {
            let t = line.trim().trim_start_matches('\u{feff}');
            if t.is_empty() || t.starts_with(';') || t.starts_with('#') {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else {
                say.line(&format!("options.ini: not an option, left out: {t}"));
                continue;
            };
            let k = k.trim().to_ascii_lowercase();
            // The folder's name is the rest of its line (it may hold a ; or a #); any other value
            // ends where a comment starts.
            let v = if matches!(k.as_str(), "game_dir" | "build" | "build_folders" | "build_library") {
                v.trim().trim_matches('"').to_owned()
            } else {
                v.split([';', '#']).next().unwrap_or("").trim().to_owned()
            };
            match values.iter_mut().find(|(key, _)| *key == k) {
                Some(slot) => slot.1 = v,
                None => say.line(&format!("options.ini: unknown key {k}, left out")),
            }
        }
        Options { ini: ini.to_owned(), values }
    }

    fn get(&self, key: &str) -> &str {
        self.values.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str())
    }

    fn lower(&self, key: &str) -> String {
        self.get(key).to_ascii_lowercase()
    }

    /// `key` = `value` for this start only: nothing is written to the file.
    fn set_memory(&mut self, key: &str, value: &str) {
        if let Some(slot) = self.values.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value.to_owned();
        }
    }

    /// `key = value` in place of the key's line, every other line kept; at the end when missing.
    fn set(&mut self, key: &str, value: &str, say: &mut Say) {
        if let Some(slot) = self.values.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value.to_owned();
        }
        let text = match launcher::ini::read_text(&self.ini) {
            Ok(t) => t,
            Err(e) => {
                say.line(&format!("options.ini: {key} not written, the file could not be read ({e})"));
                return;
            }
        };
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let at = lines.iter().rposition(|l| {
            let t = l.trim_start().trim_start_matches('\u{feff}');
            !t.starts_with([';', '#']) && t.split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
        });
        match at {
            Some(i) => lines[i] = format!("{key} = {value}"),
            None => lines.push(format!("{key} = {value}")),
        }
        if let Err(e) = launcher::ini::write_atomic(&self.ini, (lines.join("\r\n") + "\r\n").as_bytes()) {
            say.line(&format!("options.ini: {key} not written ({e})"));
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Whether this process is the only one on its console: started from Explorer (a double-click),
/// not from a terminal.
fn own_console() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    let mut ids = [0u32; 4];
    // SAFETY: a buffer of the length given.
    let n = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
    n == 1
}

fn shift_held() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
    // SAFETY: no pointers.
    (unsafe { GetAsyncKeyState(i32::from(VK_SHIFT)) } as u16 & 0x8000) != 0
}

/// Whether this start shows dialogs ([`dialogs_policy`]), set once at its start.
static DIALOGS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn dialogs() -> bool {
    DIALOGS.get().copied().unwrap_or(true)
}

/// Whether the launcher may show dialogs and wait on them, else why not: `LARP_NO_DIALOGS` set
/// (to anything but 0 or off), or the output captured by a script (standard output and standard
/// error each a file or a pipe). A player's start, by a double-click, a shortcut, an archive
/// opener or from a terminal, has a console or nothing there.
fn dialogs_policy() -> Result<(), &'static str> {
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    if std::env::var("LARP_NO_DIALOGS").is_ok_and(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "no")) {
        return Err("LARP_NO_DIALOGS is set");
    }
    if captured(STD_OUTPUT_HANDLE) && captured(STD_ERROR_HANDLE) {
        return Err("the output is captured by a script");
    }
    Ok(())
}

/// Whether the standard handle `which` is a file or a pipe (not a console, nor none).
fn captured(which: windows_sys::Win32::System::Console::STD_HANDLE) -> bool {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::GetStdHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileType(file: HANDLE) -> u32;
    }
    const FILE_TYPE_DISK: u32 = 1;
    const FILE_TYPE_PIPE: u32 = 3;
    // SAFETY: plain calls; the handle is only asked its type.
    unsafe {
        let h = GetStdHandle(which);
        !h.is_null() && h != INVALID_HANDLE_VALUE && matches!(GetFileType(h), FILE_TYPE_DISK | FILE_TYPE_PIPE)
    }
}

/// A message box, above every other window; without dialogs ([`dialogs`]) the text goes to
/// standard error instead.
fn message(title: &str, text: &str, error: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW};
    if !dialogs() {
        eprintln!("{title}: {text}");
        return;
    }
    let (t, m) = (wide(title), wide(text));
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    // SAFETY: terminated strings.
    unsafe { MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_OK | icon | MB_SETFOREGROUND | MB_TOPMOST) };
}

/// Whether `dir` is in the temporary folder (`GetTempPathW`, as `std::env::temp_dir` reads it),
/// their long names compared.
fn in_temp(dir: &Path) -> bool {
    let (Ok(dir), Ok(temp)) = (std::fs::canonicalize(dir), std::fs::canonicalize(std::env::temp_dir())) else {
        return false;
    };
    let (dir, temp) = (dir.to_string_lossy().to_lowercase(), temp.to_string_lossy().to_lowercase());
    let temp = temp.trim_end_matches('\\');
    dir.strip_prefix(temp).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// The package's own files the game cannot start without, beside the program: the Agility SDK's
/// runtime (`agility.rs`: with the program's exports and no such file the loader makes no
/// device). The upscalers' libraries are not among them (step 3 of [`launch`]).
const REQUIRED: [&str; 1] = ["D3D12\\D3D12Core.dll"];

/// What keeps this package from starting, in plain words, or `None`: the program started from
/// inside a zip (in the temporary folder with no `bin\` beside it, or with its own files
/// missing: an archive opener copies out only the file it runs), or its own files missing
/// anywhere else.
fn package_problem(exe: &Path, exe_dir: &Path, bin: &Path) -> Option<String> {
    let name = exe.file_name().map_or_else(|| "mangrove.exe".to_owned(), |n| n.to_string_lossy().into_owned());
    let missing: Vec<&str> = REQUIRED.into_iter().filter(|f| !exe_dir.join(f).is_file()).collect();
    if in_temp(exe_dir) && (!bin.is_dir() || !missing.is_empty()) {
        return Some(format!(
            "Mangrove is running from inside the zip, so its other files are missing. Right-click the zip, choose \
             Extract All, and start {name} from the extracted folder."
        ));
    }
    if missing.is_empty() {
        return None;
    }
    Some(format!(
        "Mangrove cannot start: these files of its package are missing beside {name}:\n\n{}\n\nExtract the whole \
         zip again (right-click it, choose Extract All) and start {name} from the extracted folder, with all its files \
         beside it.\n\nFolder: {}",
        missing.iter().map(|m| format!("    {m}")).collect::<Vec<_>>().join("\n"),
        exe_dir.display()
    ))
}

/// The text without its terminal colour codes (`ESC [ ... letter`).
fn without_colours(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        for d in chars.by_ref() {
            if d.is_ascii_alphabetic() {
                break;
            }
        }
    }
    out
}

/// The game's own words for why it stopped, from the end of its log: the last `Error: ...` line
/// (`larp run`'s error, with its causes) or else the last panic; shortened for a box.
pub(crate) fn error_in_log(log: &Path) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut f = File::open(log).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024))).ok()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).ok()?;
    let text = without_colours(&String::from_utf8_lossy(&bytes));
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let said: Vec<&str> = if let Some(at) = lines.iter().rposition(|l| l.starts_with("Error: ")) {
        // anyhow's form: the error, then a blank line, `Caused by:` and the causes indented.
        let more = lines[at + 1..].iter().take_while(|l| l.is_empty() || l.starts_with("Caused by:") || l.starts_with(' '));
        std::iter::once(lines[at]).chain(more.copied()).take(14).collect()
    } else if let Some(at) = lines.iter().rposition(|l| l.contains("panicked at")) {
        lines[at..].iter().take(3).copied().collect()
    } else {
        return None;
    };
    let said = said.join("\n").trim().to_owned();
    Some(if said.chars().count() > 1200 { said.chars().take(1200).collect::<String>() + " ..." } else { said })
}

/// One Windows task dialog: command links (id, "title\nnote"), the default one, a check box.
/// The id chosen (`None`: closed) and whether the box was ticked. `TaskDialogIndirect` is taken
/// from comctl32 at run time (version 6, which the program's manifest asks for); without it, a
/// message box with Yes for the first link and No for the second.
fn choose(
    title: &str,
    instruction: &str,
    content: &str,
    links: &[(i32, String)],
    default: i32,
    check: Option<&str>,
) -> (Option<i32>, bool) {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::UI::Controls::{
        TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDF_ALLOW_DIALOG_CANCELLATION, TDF_USE_COMMAND_LINKS,
    };
    type TaskDialogIndirect = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> i32;
    let lib = wide("comctl32.dll");
    // SAFETY: a terminated name; the function's type is the SDK's.
    let call: Option<TaskDialogIndirect> = unsafe {
        let module = LoadLibraryW(lib.as_ptr());
        if module.is_null() {
            None
        } else {
            GetProcAddress(module, c"TaskDialogIndirect".as_ptr().cast()).map(|f| std::mem::transmute(f))
        }
    };
    let Some(call) = call else {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IDNO, IDYES, MB_ICONQUESTION, MB_SETFOREGROUND, MB_YESNOCANCEL, MessageBoxW};
        let mut text = format!("{instruction}\n\n{content}\n");
        let names = ["Yes", "No"];
        for (i, (_, link)) in links.iter().take(2).enumerate() {
            text.push_str(&format!("\n{}: {}", names[i], link.replace('\n', " - ")));
        }
        let (t, m) = (wide(title), wide(&text));
        // SAFETY: terminated strings.
        let got = unsafe { MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_YESNOCANCEL | MB_ICONQUESTION | MB_SETFOREGROUND) };
        let id = match got {
            IDYES => links.first().map(|l| l.0),
            IDNO => links.get(1).map(|l| l.0),
            _ => None,
        };
        return (id, false);
    };
    let texts: Vec<Vec<u16>> = links.iter().map(|(_, t)| wide(t)).collect();
    let buttons: Vec<TASKDIALOG_BUTTON> =
        links.iter().zip(&texts).map(|((id, _), t)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: t.as_ptr() }).collect();
    let (t, i, c) = (wide(title), wide(instruction), wide(content));
    let v = check.map(wide);
    let mut cfg = TASKDIALOGCONFIG::default();
    cfg.cbSize = size_of::<TASKDIALOGCONFIG>() as u32;
    cfg.dwFlags = TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION;
    cfg.pszWindowTitle = t.as_ptr();
    cfg.pszMainInstruction = i.as_ptr();
    cfg.pszContent = c.as_ptr();
    cfg.cButtons = buttons.len() as u32;
    cfg.pButtons = buttons.as_ptr();
    cfg.nDefaultButton = default;
    if let Some(v) = &v {
        cfg.pszVerificationText = v.as_ptr();
    }
    let (mut id, mut ticked) = (0i32, 0i32);
    // SAFETY: the configuration's strings and buttons live until the call returns.
    let hr = unsafe { call(&cfg, &mut id, std::ptr::null_mut(), &mut ticked) };
    if hr < 0 || !links.iter().any(|(l, _)| *l == id) {
        return (None, ticked != 0);
    }
    (Some(id), ticked != 0)
}

/// Windows' folder picker; `None` when closed.
fn pick_folder(title: &str) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FILEOPENDIALOGOPTIONS, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows::core::HSTRING;
    // SAFETY: COM on this thread, the dialog's own calls; the path is freed after it is copied.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(options.0 | FOS_PICKFOLDERS.0 | FOS_FORCEFILESYSTEM.0)).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// The controllers connected now: XInput's four slots, then SDL's gamepads (bin\SDL3.dll), which
/// also sees PlayStation, Switch and other pads.
pub(crate) fn controllers(bin: &Path) -> Vec<String> {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    let mut found = Vec::new();
    for i in 0..4u32 {
        // SAFETY: a state to fill.
        let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetState(i, &mut state) } == 0 {
            found.push(format!("XInput pad {}", i + 1));
        }
    }
    if found.is_empty() {
        found.extend(sdl_gamepads(bin));
    }
    found
}

fn sdl_gamepads(bin: &Path) -> Vec<String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let path = wide(&bin.join("SDL3.dll").to_string_lossy());
    // SAFETY: SDL's own functions with their C types; SDL is shut down again before the game
    // starts (in its own process).
    unsafe {
        let module = LoadLibraryW(path.as_ptr());
        if module.is_null() {
            return Vec::new();
        }
        let get = |name: &std::ffi::CStr| GetProcAddress(module, name.as_ptr().cast());
        let (Some(init), Some(pads), Some(name), Some(free), Some(quit)) = (
            get(c"SDL_Init"),
            get(c"SDL_GetGamepads"),
            get(c"SDL_GetGamepadNameForID"),
            get(c"SDL_free"),
            get(c"SDL_Quit"),
        ) else {
            return Vec::new();
        };
        let init: unsafe extern "C" fn(u32) -> bool = std::mem::transmute(init);
        let pads: unsafe extern "C" fn(*mut i32) -> *mut u32 = std::mem::transmute(pads);
        let name: unsafe extern "C" fn(u32) -> *const std::ffi::c_char = std::mem::transmute(name);
        let free: unsafe extern "C" fn(*mut std::ffi::c_void) = std::mem::transmute(free);
        let quit: unsafe extern "C" fn() = std::mem::transmute(quit);
        const SDL_INIT_GAMEPAD: u32 = 0x2000;
        if !init(SDL_INIT_GAMEPAD) {
            return Vec::new();
        }
        let mut n = 0i32;
        let ids = pads(&mut n);
        let mut found = Vec::new();
        if !ids.is_null() {
            for i in 0..n.max(0) as usize {
                let id = *ids.add(i);
                let s = name(id);
                found.push(if s.is_null() { format!("gamepad {id}") } else { std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned() });
            }
            free(ids.cast());
        }
        quit();
        found
    }
}

/// The game's folder: options.ini's if the game is in it; else the first found on any drive
/// (`X:\`, `X:\*`, `X:\*\*`) or above the package; else Windows' folder picker.
fn game_folder(opt: &mut Options, root: &Path, say: &mut Say) -> Option<PathBuf> {
    let has = |d: &Path| d.join(TITLE_EXE).is_file();
    let named = PathBuf::from(opt.get("game_dir"));
    if !opt.get("game_dir").is_empty() {
        if has(&named) {
            return Some(named);
        }
        say.line(&format!("options.ini names {} as the game's folder, which has no {TITLE_EXE}", named.display()));
    }
    let dir = match find_game(root) {
        Some(d) => {
            say.line(&format!("game folder found: {}", d.display()));
            d
        }
        // Nobody to pick one.
        None if !dialogs() => return None,
        None => loop {
            let picked = pick_folder(&format!("The game's folder (the one with {TITLE_EXE})"))?;
            if has(&picked) {
                break picked;
            }
            message(APP, &format!("{} has no {TITLE_EXE}. Pick the game's folder.", picked.display()), true);
        },
    };
    opt.set("game_dir", &dir.to_string_lossy(), say);
    Some(dir)
}

/// The first folder with the game on any drive (`X:\`, `X:\*`, `X:\*\*`) or above the package.
pub(crate) fn find_game_folder(root: &Path) -> Option<PathBuf> {
    find_game(root)
}

fn find_game(root: &Path) -> Option<PathBuf> {
    let has = |d: &Path| d.join(TITLE_EXE).is_file();
    let mut look: Vec<PathBuf> = root.ancestors().skip(1).take(3).map(Path::to_path_buf).collect();
    for letter in b'C'..=b'Z' {
        let drive = PathBuf::from(format!("{}:\\", letter as char));
        if drive.is_dir() {
            look.push(drive);
        }
    }
    let skip = ["windows", "$recycle.bin", "system volume information", "programdata", "recovery"];
    let mut found = None;
    'search: for top in &look {
        if has(top) {
            found = Some(top.clone());
            break;
        }
        let Ok(entries) = std::fs::read_dir(top) else { continue };
        for one in entries.flatten() {
            let p = one.path();
            let name = one.file_name().to_string_lossy().to_ascii_lowercase();
            if !p.is_dir() || skip.contains(&name.as_str()) {
                continue;
            }
            if has(&p) {
                found = Some(p);
                break 'search;
            }
            for two in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                let q = two.path();
                if q.is_dir() && has(&q) {
                    found = Some(q);
                    break 'search;
                }
            }
        }
    }
    found
}

/// The title's folder in a data folder (`data/<title id>`), its saves in `saves`.
pub(crate) const TITLE_ID: &str = "7952987A";

/// The save slots (`SARC*` containers with files) under a title's `saves` folder: how many,
/// and when the newest file was written.
fn save_slots(saves: &Path) -> (usize, Option<SystemTime>) {
    fn newest(dir: &Path, depth: u32, files: &mut usize, time: &mut Option<SystemTime>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() && depth < 3 {
                newest(&e.path(), depth + 1, files, time);
            } else if kind.is_file() {
                *files += 1;
                if let Ok(t) = e.metadata().and_then(|m| m.modified()) {
                    *time = Some(time.map_or(t, |n| n.max(t)));
                }
            }
        }
    }
    let (mut slots, mut time) = (0, None);
    // saves/<user>/<configuration>/<container>/
    for user in std::fs::read_dir(saves).into_iter().flatten().flatten() {
        for config in std::fs::read_dir(user.path()).into_iter().flatten().flatten() {
            for c in std::fs::read_dir(config.path()).into_iter().flatten().flatten() {
                if !c.file_name().to_string_lossy().to_ascii_uppercase().starts_with("SARC") {
                    continue;
                }
                let mut files = 0;
                newest(&c.path(), 0, &mut files, &mut time);
                slots += usize::from(files > 0);
            }
        }
    }
    (slots, time)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<u64> {
    std::fs::create_dir_all(to)?;
    let mut files = 0;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let kind = e.file_type()?;
        if kind.is_dir() {
            files += copy_dir(&e.path(), &to.join(e.file_name()))?;
        } else if kind.is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))?;
            files += 1;
        }
    }
    Ok(files)
}

/// Saves follow the player from build to build. Builds up to 17 kept them in the folder the zip
/// was unpacked into (`<folder>\data`), and Windows' Extract All makes a new folder for each
/// zip, so a new build started with none (a tester's whole progress "lost", 2026-12-09). Now
/// `data` is in AppData; while it has no save slot, the newest saves of the earlier folders
/// are copied in: those this launcher was started from (`%LOCALAPPDATA%\mangrove\installs.txt`),
/// this folder's own `data` and the folders next to it and in the game's folder, and other larp
/// builds' (`%LOCALAPPDATA%\larp\data`). With them the title's local storage and the layer's
/// settings.ini, where `data` has none. Nothing is ever deleted: saves already in `data`
/// without a slot are kept beside, renamed.
fn carry_saves(root: &Path, data: &Path, game_dir: &Path, local: Option<PathBuf>, say: &mut Say) {
    let record = local.as_ref().map(|l| l.join(APP_DIR).join("installs.txt"));
    let old_record = local.as_ref().map(|l| l.join(OLD_APP_DIR).join("installs.txt"));
    let mut earlier: Vec<PathBuf> = Vec::new();
    let known: Vec<PathBuf> = [&record, &old_record]
        .into_iter()
        .flatten()
        .filter_map(|r| std::fs::read_to_string(r).ok())
        .flat_map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect::<Vec<_>>())
        .collect();
    earlier.extend(known.iter().map(|r| r.join("data")));
    if let Some(l) = &local {
        earlier.push(l.join("larp").join("data"));
        // Builds 18 to 21 kept their data in %LOCALAPPDATA%\larp-port\data.
        earlier.push(l.join(OLD_APP_DIR).join("data"));
    }
    let near = [root.parent(), root.parent().and_then(Path::parent), Some(game_dir), game_dir.parent()];
    for base in near.into_iter().flatten() {
        for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                earlier.push(p.join("data"));
                earlier.push(p.join("larp-port").join("data"));
                earlier.push(p.join(APP_DIR).join("data"));
            }
        }
    }
    // This folder in the record, for the builds after this one.
    let same = |a: &Path, b: &Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
    if let Some(r) = &record {
        if !known.iter().any(|k| same(k, root)) {
            let _ = std::fs::create_dir_all(r.parent().unwrap_or(r));
            let line = format!("{}\r\n", root.display());
            let _ = OpenOptions::new().create(true).append(true).open(r).and_then(|mut f| f.write_all(line.as_bytes()));
        }
    }
    let here = data.join(TITLE_ID).join("saves");
    if save_slots(&here).0 > 0 {
        return;
    }
    let mut best: Option<(SystemTime, usize, PathBuf)> = None;
    for d in &earlier {
        let saves = d.join(TITLE_ID).join("saves");
        if same(&saves, &here) || !saves.is_dir() {
            continue;
        }
        // The same folder under another name (a link, a short path) is not an earlier one.
        if std::fs::canonicalize(&saves).ok().is_some_and(|c| std::fs::canonicalize(&here).ok().is_some_and(|h| h == c)) {
            continue;
        }
        if let (slots @ 1.., Some(time)) = save_slots(&saves) {
            if best.as_ref().is_none_or(|b| time > b.0) {
                best = Some((time, slots, saves));
            }
        }
    }
    let Some((time, slots, from)) = best else {
        say.line("saves: none in this folder, and none in earlier builds' folders");
        return;
    };
    if here.exists() {
        let kept = here.with_file_name(format!("saves-before-carry-{}", utc_now().replace(':', "-")));
        if let Err(e) = std::fs::rename(&here, &kept) {
            say.line(&format!("saves: earlier ones at {} not copied: this folder's could not be set aside ({e})", from.display()));
            return;
        }
    }
    match copy_dir(&from, &here) {
        Ok(files) => say.line(&format!(
            "saves: none in this folder; copied {slots} save slot(s), last saved {}, from {} ({files} files)",
            utc(time),
            from.display()
        )),
        Err(e) => say.line(&format!("saves: copying from {} failed ({e}); the copy so far is in {}", from.display(), here.display())),
    }
    // Then the title's local storage and the layer's settings, where there are none yet.
    if let (Some(src), Some(dst)) = (from.parent(), here.parent()) {
        for extra in ["storage", "settings.ini"] {
            let (s, d) = (src.join(extra), dst.join(extra));
            if d.exists() {
                continue;
            }
            let done = if s.is_dir() { copy_dir(&s, &d).map(drop) } else if s.is_file() { std::fs::copy(&s, &d).map(drop) } else { continue };
            if let Err(e) = done {
                say.line(&format!("saves: {} not copied ({e})", s.display()));
            }
        }
    }
}

/// The upscalers' sets (libraries.ps1's): folder and files.
const UPSCALERS: [(&str, &[&str]); 3] = [
    ("dlss", &["nvngx_dlss.dll", "nvngx_dlssd.dll"]),
    ("streamline", &["sl.interposer.dll", "sl.common.dll", "sl.dlss_g.dll", "sl.reflex.dll", "sl.pcl.dll", "nvngx_dlssg.dll"]),
    ("fsr", &["amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_upscaler_dx12.dll", "amd_fidelityfx_framegeneration_dx12.dll"]),
];

pub(crate) fn missing_upscalers(bin: &Path) -> Vec<&'static str> {
    UPSCALERS.iter().filter(|(dir, files)| files.iter().any(|f| !bin.join(dir).join(f).is_file())).map(|(d, _)| *d).collect()
}

/// Downloads the upscalers' libraries (`bin\libraries.ps1`, a window shows the progress); waits for
/// it. The dialog's "Download them now" and the launcher window's button.
pub(crate) fn download_upscalers(bin: &Path) -> Result<u32, String> {
    let script = format!(
        "& {{ . '{0}\\libraries.ps1'; Get-UpscalerLibraries '{0}' -Yes; Start-Sleep -Seconds 3 }}",
        bin.to_string_lossy().replace('\'', "''")
    );
    // Through the shell, a console of its own: a started-by-a-double-click launcher has
    // let its console go (`FreeConsole`), and a child given its stale standard handles
    // is refused (os error 50, every tester's download on 2026-12-08).
    shell_run(
        "open",
        "powershell.exe",
        &format!("-NoProfile -ExecutionPolicy Bypass -Command \"{script}\""),
        windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
    )
}

/// The UTC time as `2026-12-07T10:20:30Z` (gpu-watch.ps1's `-Since`).
fn utc_now() -> String {
    utc(SystemTime::now())
}

/// `time` as `2026-12-07T10:20:30Z`.
fn utc(time: SystemTime) -> String {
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

/// NVIDIA's shader heap setting in the driver's profile of `exe`, the program the game runs as
/// (`larp nvprofile --write` run on it), where [`profile_wanted`] ([`launch`]): read without
/// rights; written as administrator, with Windows' prompt, while options.ini's `nvprofile` is
/// `ask` (a refused prompt sets it to `skip`). In a dry run nothing is written: what the profile
/// holds is read and said.
fn nvprofile(exe: &Path, opt: &mut Options, say: &mut Say) -> String {
    if std::env::var("LARP_LAUNCH_DRY").is_ok_and(|v| v.trim() == "1") {
        return format!(
            "not written (dry run, LARP_LAUNCH_DRY=1: `{} nvprofile --write` would run); {}",
            exe.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            nv_lookup(exe)
        );
    }
    let code = Command::new(exe)
        .args(["nvprofile", "--write"])
        .creation_flags(NO_WINDOW)
        // No standard handle of this process's: after `FreeConsole` they are stale (os error 50).
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .and_then(|s| s.code());
    match code {
        Some(0) => "set".into(),
        Some(3) => "not an NVIDIA card".into(),
        Some(2) if opt.lower("nvprofile") == "skip" => "not set (options.ini: nvprofile = skip)".into(),
        Some(2) if !dialogs() => "not set (no dialogs: no administrator prompt)".into(),
        Some(2) => match run_as_admin(
            exe,
            if std::env::var("LARP_NV_GLOBAL_CACHE").is_ok_and(|v| v.trim() == "1") { "nvprofile --write --global-cache" } else { "nvprofile --write" },
        ) {
            Ok(0) => "set now, as administrator".into(),
            Ok(c) => format!("not set (exit {c} as administrator)"),
            Err(e) => {
                say.line(&format!("nvprofile as administrator: {e}"));
                opt.set("nvprofile", "skip", say);
                "not set (the administrator prompt was declined; options.ini: nvprofile = ask asks again)".into()
            }
        },
        c => format!("not set (exit {c:?})"),
    }
}

/// The unix time of the newest device removal in `logs`' crashes.log (a report naming a removed
/// device), if there is one.
fn last_removal(logs: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(logs.join("crashes.log")).ok()?;
    let (mut at, mut newest) = (None, None);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("unix time ") {
            at = rest.split(',').next().and_then(|t| t.trim().parse::<u64>().ok());
        } else if line.contains("device removed") || line.contains("removed device") {
            newest = newest.max(at);
        }
    }
    newest
}

/// After a declined administrator prompt options.ini says `nvprofile = skip`, and the driver keeps
/// its 512 MiB shader heap. A 6 GB GTX 1660 Ti tester (build 61, 12-20) had 5 device removals with
/// no page fault after declining it; their live pipeline blobs reached 468 MB within 3 minutes. A
/// device removal in crashes.log newer than the last one asked about turns `skip` back to `ask`
/// (once per removal), after a message that says why Windows will ask.
fn ask_heap_again(logs: &Path, opt: &mut Options, say: &mut Say) {
    if opt.lower("nvprofile") != "skip" {
        return;
    }
    let Some(at) = last_removal(logs) else { return };
    if at <= opt.get("nvprofile_removal").trim().parse::<u64>().unwrap_or(0) {
        return;
    }
    opt.set("nvprofile_removal", &at.to_string(), say);
    if !dialogs() {
        say.line(&format!("nvprofile: a device removal at unix time {at} since nvprofile = skip; not asked again (no dialogs)"));
        return;
    }
    opt.set("nvprofile", "ask", say);
    say.line(&format!(
        "nvprofile: asked again: crashes.log has a device removal at unix time {at} since the shader heap question was declined"
    ));
    message(
        APP,
        "The last game session ended with the graphics card being reset by Windows (\"device removed\").\n\n\
         The likely cause is NVIDIA's shader heap: the driver's default (512 MB) is too small for this game. \
         Windows will now ask once for administrator rights to raise it for the game's program (mangrove-game.exe) only. \
         Nothing else is changed.\n\nSay Yes to fix it; No keeps the default and asks again only after another reset.",
        false,
    );
}

/// The game's run folder, in the game's folder ([`run_copy`]).
pub(crate) const RUN_FOLDER: &str = "mangrove-run";

/// The file name the game runs as there: one no NVIDIA driver profile had before build 34. Put
/// into our profile only where [`profile_wanted`] (every NVIDIA card by default).
const RUN_EXE: &str = "mangrove-game.exe";

/// The value the last `name=value` of options.ini's `switches` gives `name`.
fn switch_value(switches: &str, name: &str) -> Option<String> {
    switches
        .split(',')
        .filter_map(|s| s.split_once('='))
        .filter(|(k, _)| k.trim() == name)
        .map(|(_, v)| v.trim().to_owned())
        .last()
}

/// The cards whose driver profile gets the shader heap setting by default: every NVIDIA card of
/// its own (not built into the processor). Until 12-11 only those over 10 GB: being in a profile
/// loaded the driver's Smooth Motion layer (~0.7-1 GB of the card); the profile now turns Smooth
/// Motion off (`larp_gpu::nvprofile`, 40 MB against 645 MB in the probe), so it costs nothing and
/// every NVIDIA card gets the 1 GiB shader heap (user, 12-11).

/// Whether the driver profile gets the shader heap setting, and why: `LARP_NV_PROFILE` from
/// options.ini's `switches` where they name it (they are the game's last word too, [`launch`]
/// step 6), else from the environment this was started with (`env`): `1` yes, `0` (or anything
/// else) no, unset or `auto` by the card (every NVIDIA card of its own; BACKLOG 1r: the build-33
/// removal on a 5080 with the driver's default shader heap).
fn profile_wanted(env: Option<&str>, switches: &str, card: Option<&crate::pcscan::Gpu>) -> (bool, String) {
    let value = switch_value(switches, "LARP_NV_PROFILE").or_else(|| env.map(str::to_owned));
    match value.as_deref().map(str::trim) {
        None | Some("auto") | Some("") => match card {
            Some(c) if c.vendor == crate::pcscan::NVIDIA && !c.integrated => {
                (true, format!("auto: an NVIDIA card of {} MB", c.own_mb))
            }
            Some(c) => (false, format!("auto: {} card of {} MB, not an NVIDIA card of its own", c.vendor_name(), c.own_mb)),
            None => (false, "auto: no card found".to_owned()),
        },
        Some(v) => (larp_hle::nvprofile::on(Some(v)), format!("LARP_NV_PROFILE={v}")),
    }
}

/// Which NVIDIA driver profile `program`'s path is in, as its own `larp nvprofile` (without
/// `--write`: nothing written) says it.
fn nv_lookup(program: &Path) -> String {
    let out = Command::new(program)
        .arg("nvprofile")
        .env_remove("LARP_NV_PROFILE")
        .env_remove("LARP_NV_SET")
        .env_remove("LARP_NV_READ")
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout);
            let line = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("; ");
            // Its words without the command's own "NVIDIA driver profile (...): " in front.
            let said = line.strip_prefix("NVIDIA driver profile").map_or(line.as_str(), |r| r.split_once(": ").map_or(r, |(_, b)| b));
            let name = program.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            if said.is_empty() { format!("{name}: not read (exit {:?})", o.status.code()) } else { format!("{name}: {said}") }
        }
        Err(e) => format!("not read ({e})"),
    }
}

/// Whether `a` and `b` hold the same bytes (`false` where either cannot be read).
fn same_bytes(a: &Path, b: &Path) -> bool {
    use std::io::Read as _;
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (File::open(a), File::open(b)) else {
        return false;
    };
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let n = match fa.read(&mut ba) {
            Ok(0) => return true,
            Ok(n) => n,
            Err(_) => return false,
        };
        if fb.read_exact(&mut bb[..n]).is_err() || ba[..n] != bb[..n] {
            return false;
        }
    }
}

/// `from` copied to `to` unless `to` holds its bytes already: into `<to>.part` first, then put in
/// place, so a copy cut short is never run. `Ok(true)`: copied.
fn copy_if_differs(from: &Path, to: &Path) -> std::io::Result<bool> {
    if same_bytes(from, to) {
        return Ok(false);
    }
    let mut part = to.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    std::fs::copy(from, &part)?;
    // A program still running from `to` cannot be replaced: the error says so.
    if let Err(e) = std::fs::rename(&part, to) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    Ok(true)
}

/// The program the game runs as (the module's comment): `exe` and the files of `D3D12\` beside it
/// (the Agility SDK's runtime, which the D3D12 loader takes from beside the program,
/// `agility.rs`) in `run_dir`, the program as [`RUN_EXE`]; each file copied only when its bytes
/// differ, files of an earlier build's `D3D12\` the package no longer has taken away. `Ok`: the
/// program's path and what was copied; `Err`: why not (the game then runs as `exe`).
fn run_copy(exe: &Path, exe_dir: &Path, run_dir: &Path) -> Result<(PathBuf, String), String> {
    let d3d = exe_dir.join("D3D12");
    let run_d3d = run_dir.join("D3D12");
    std::fs::create_dir_all(&run_d3d).map_err(|e| format!("{}: {e}", run_d3d.display()))?;
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&d3d).map_err(|e| format!("{}: {e}", d3d.display()))?.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            names.push(entry.file_name());
        }
    }
    if let Ok(entries) = std::fs::read_dir(&run_d3d) {
        for entry in entries.flatten() {
            if !names.contains(&entry.file_name()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    // The runtime first: the program, once in place, has its runtime beside it.
    let mut files: Vec<(PathBuf, PathBuf, String)> = names
        .iter()
        .map(|n| (d3d.join(n), run_d3d.join(n), format!("D3D12\\{}", n.to_string_lossy())))
        .collect();
    let program = run_dir.join(RUN_EXE);
    files.push((exe.to_path_buf(), program.clone(), RUN_EXE.to_owned()));
    let mut copied = Vec::new();
    for (from, to, said) in &files {
        if copy_if_differs(from, to).map_err(|e| format!("copying {said}: {e}"))? {
            copied.push(said.as_str());
        }
    }
    let said = if copied.is_empty() {
        "the copy holds this program's bytes already".to_owned()
    } else {
        format!("copied: {}", copied.join(", "))
    };
    Ok((program, said))
}

/// PL1 part a (item 1j): the first start of a build unpacked into a new folder takes the newest
/// earlier build's cache (the folders of `installs.txt`, as [`carry_saves`] reads them): that
/// folder's `cache` renamed into this one's, so the translations, the pipelines' blobs and their
/// lists carry over; with the run folder's stable path ([`run_copy`]) the driver's own shader cache
/// is warm too. Only into an empty `cache`, only by a rename (the same drive: nothing copied); the
/// earlier folder no longer has it. Only for a game run from the run folder: with this program's
/// path (new with each folder) carried blobs would meet a cold driver cache and be compiled on
/// the draw path (`larp_gpu::nvprofile`'s comment).
fn carry_cache(cache: &Path, root: &Path, local: Option<&Path>, say: &mut Say) {
    if std::fs::read_dir(cache).map_or(true, |mut d| d.next().is_some()) {
        return;
    }
    let same = |a: &Path, b: &Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for record in [APP_DIR, OLD_APP_DIR].into_iter().filter_map(|d| local.map(|l| l.join(d).join("installs.txt"))) {
        let Ok(text) = std::fs::read_to_string(&record) else {
            continue;
        };
        for folder in text.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from) {
            if same(&folder, root) {
                continue;
            }
            let from = folder.join("cache");
            let Ok(time) = std::fs::metadata(from.join("pipelines")).and_then(|m| m.modified()) else {
                continue;
            };
            if best.as_ref().is_none_or(|b| time > b.0) {
                best = Some((time, from));
            }
        }
    }
    let Some((time, from)) = best else {
        say.line("cache: new (no earlier build's cache to carry)");
        return;
    };
    match std::fs::remove_dir(cache).and_then(|()| std::fs::rename(&from, cache)) {
        Ok(()) => say.line(&format!(
            "cache: carried from {} (its pipelines last written {}; that folder's build starts without it)",
            from.display(),
            utc(time)
        )),
        Err(e) => {
            let _ = std::fs::create_dir_all(cache);
            say.line(&format!("cache: new; the earlier build's at {} not carried ({e})", from.display()));
        }
    }
}

/// The folder of replacement shaders the game would find beside `exe_dir`'s program
/// (`larp_gpu::shader_replace`'s order: `shader-replace`, `bin\shader-replace`,
/// `..\..\shader-replace`), for a game run from the run folder by a program that carries none.
fn package_shaders(exe_dir: &Path) -> Option<PathBuf> {
    [Some(exe_dir.to_path_buf()), Some(exe_dir.join("bin")), exe_dir.parent().and_then(Path::parent).map(Path::to_path_buf)]
        .into_iter()
        .flatten()
        .map(|d| d.join("shader-replace"))
        .find(|d| d.is_dir())
}

/// The checks of the PC (`pcsetup.rs`): each in the log; while options.ini's `pc_checks` is `ask`
/// and one with a fix is wrong, a dialog offers the fixes (a refusal with the box ticked sets
/// `skip`). Nothing is changed without the player's yes.
fn pc_checks(cache: &Path, opt: &mut Options, say: &mut Say) {
    use crate::pcsetup::Status;
    let checks = crate::pcsetup::checks(cache);
    for check in &checks {
        say.line(&check.line());
    }
    // Resizable BAR off, or the card on few lanes of its slot: no fix from here (the PC's
    // firmware, the PC itself), so a notice of its own each, shown once (options.ini:
    // rebar_notice, link_notice = shown; ask shows it again).
    const NOTICES: [(&str, &str); 2] = [(crate::pcsetup::REBAR, "rebar_notice"), (crate::pcsetup::LINK, "link_notice")];
    for (id, key) in NOTICES {
        let found = checks.iter().find(|c| c.id == id && c.status == Status::Warn);
        if let Some(check) = found
            && opt.lower(key) != "shown"
            && dialogs()
        {
            message(APP, &format!("{}: {}\n\nThis notice is shown once.", check.title, check.detail), false);
            opt.set(key, "shown", say);
            say.line(&format!("PC check: {} notice shown (once; options.ini {key})", check.title));
        }
    }
    let wrong: Vec<_> = checks
        .iter()
        .filter(|c| matches!(c.status, Status::Warn | Status::Bad) && NOTICES.iter().all(|(id, _)| c.id != *id))
        .collect();
    let fixes: Vec<_> = wrong.iter().filter_map(|c| c.fix.as_ref()).collect();
    if fixes.is_empty() || opt.lower("pc_checks") == "skip" || !dialogs() {
        return;
    }
    const FIX: i32 = 2101;
    const SKIP: i32 = 2102;
    let admin = fixes.iter().any(|f| f.admin);
    let restart = fixes.iter().any(|f| f.restart);
    let will = fixes.iter().map(|f| f.what).collect::<Vec<_>>().join("; ");
    let links = [
        (
            FIX,
            format!(
                "Fix now
This will {will}.{}{}",
                if admin { " Windows asks for administrator rights." } else { "" },
                if restart { " Restart Windows afterwards for it to apply." } else { "" }
            ),
        ),
        (SKIP, "Play as it is
Nothing is changed.".to_owned()),
    ];
    let content = wrong.iter().map(|c| format!("{}: {}", c.title, c.detail)).collect::<Vec<_>>().join("

");
    let (got, never) = choose(
        APP,
        "Windows settings that can slow the game or make it close",
        &content,
        &links,
        FIX,
        Some("Don't ask again (options.ini: pc_checks = ask asks again)"),
    );
    if got == Some(FIX) {
        for fix in fixes {
            let done = shell_run(
                if fix.admin { "runas" } else { "open" },
                fix.program,
                &fix.args,
                windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE,
            );
            say.line(&format!("PC check: fix ({}): {done:?}", fix.what));
        }
    } else if never {
        opt.set("pc_checks", "skip", say);
    }
}

/// This program with `args`, as administrator (Windows' prompt), hidden; its exit code.
fn run_as_admin(exe: &Path, args: &str) -> Result<u32, String> {
    shell_run("runas", &exe.to_string_lossy(), args, windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE)
}

/// `file` with `args` through the shell (`verb`: open, runas), shown as `show`, waited for; its
/// exit code. No handle of this process's is given to it.
fn shell_run(verb: &str, file: &str, args: &str, show: i32) -> Result<u32, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    let (verb, file, params) = (wide(verb), wide(file), wide(args));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = show;
    // SAFETY: the strings live until the call returns; the process handle is closed here.
    unsafe {
        if ShellExecuteExW(&mut info) == 0 {
            return Err(format!("not started (error {})", GetLastError()));
        }
        if info.hProcess.is_null() {
            return Err("no process".into());
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        Ok(code)
    }
}

/// The launcher (the module's comment). Its errors and panics, which would end it with no word to
/// a player (the console is let go), are shown in a box; a stopped start ends the process with a
/// non-zero code (the game's when it ran).
/// The launcher window ([`launcher`]) for this PC and this package: `Some(Some(choices))` PLAY,
/// `Some(None)` closed, `None` it could not be shown (the dialogs follow).
#[allow(clippy::too_many_arguments)]
fn launcher_window(
    scan: &crate::pcscan::Scan,
    opt: &Options,
    game_dir: &Path,
    bin: &Path,
    _cache: &Path,
    logs: &Path,
    data: &Path,
    say: &mut Say,
) -> Option<Option<launcher::Choices>> {
    let nv_wanted = profile_wanted(std::env::var("LARP_NV_PROFILE").ok().as_deref(), opt.get("switches"), scan.card.as_ref()).0;
    let title_data = data.join(TITLE_ID);
    let root = bin.parent().unwrap_or(bin);
    let paths = launcher::Paths::new(root, data, logs, game_dir);
    let status = launcher::Status::read(&paths, nv_wanted);
    let model = launcher::Model::new(scan, status, game_dir);
    let settings = launcher::read_settings(&title_data.join("settings.ini"));
    let saved = launcher::Saved::read(opt.get("console"), opt.get("light"), settings.as_deref());
    let suggested_console = saved.series_s.unwrap_or(model.rec.choices.series_s);
    let initial = launcher::Choices::initial(&launcher::recommend_for(scan, suggested_console).choices, &saved);
    match crate::ui::show(game_dir, initial.series_s) {
        Ok(crate::ui::Outcome::Play { series_s }) => {
            // the window's Settings page writes options.ini and settings.ini (console, light, frame
            // generation, upscaler): PLAY goes by the files as they are now, not as they were when it opened
            let now = Options::read(&opt.ini, say);
            let settings = launcher::read_settings(&title_data.join("settings.ini"));
            let saved = launcher::Saved::read(now.get("console"), now.get("light"), settings.as_deref());
            let rec = launcher::recommend_for(scan, series_s);
            say.line(&format!("launcher: recommended for this PC: {}", rec.reason));
            Some(Some(launcher::Choices { series_s, ..launcher::Choices::initial(&rec.choices, &saved) }))
        }
        Ok(crate::ui::Outcome::Closed) => Some(None),
        Err(e) => {
            say.line(&format!("launcher window: {e}; the dialogs instead"));
            None
        }
    }
}

/// `larp launcher-window`: the window itself, for a test; PLAY starts nothing.
pub fn launcher_test_window() -> Result<()> {
    match crate::ui::show(&shot_game_dir(), false).map_err(anyhow::Error::msg)? {
        crate::ui::Outcome::Play { series_s } => println!("PLAY pressed (series_s {series_s}); nothing was started"),
        crate::ui::Outcome::Closed => println!("closed"),
    }
    Ok(())
}

/// `larp launcher-preview`: the Play page of the classic design drawn into a PNG, nothing shown.
pub fn launcher_preview(out: &Path) -> Result<()> {
    crate::ui::shot::render_png("classic", "play", out, &shot_game_dir()).map_err(anyhow::Error::msg)
}

pub fn run(args: Args) -> Result<()> {
    // A second start while Mangrove runs: the running copy comes to the front and this one ends
    // before it touches a log (two copies split the card's memory between them; `once`).
    if crate::once::launcher_should_end() {
        return Ok(());
    }
    let policy = dialogs_policy();
    let _ = DIALOGS.set(policy.is_ok());
    // (For the launcher's process alone. The game runs in one of its own, `larp run`, whose hook writes to the log and
    // opens no box, so none holds a thread of the game: `larp_loader::log_crashes_to`.)
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
        // While the launcher window is open, no box: a panic of its thread closes it and the dialogs
        // follow (`ui::show`); one of a worker thread ends only that work. The log has it either way.
        if crate::ui::window::window_open() {
            note_in_log(&format!("the launcher window's code stopped on an error: {info}"));
            return;
        }
        let text = format!("Mangrove stopped on an error of its own:\n\n{info}");
        note_in_log(&text);
        message(APP, &format!("{text}{}\n\nSend the log with your report.", log_named()), true);
    }));
    match launch(args, policy.err()) {
        Ok(0) => Ok(()),
        Ok(code) => std::process::exit(code),
        Err(e) => {
            let text = format!("Mangrove could not start:\n\n{e:#}");
            note_in_log(&text);
            message(APP, &format!("{text}{}", log_named()), true);
            Err(e)
        }
    }
}

/// What the game's switches follow from (step 5 of [`launch`]), so the launcher's shader compile
/// (`compile_command`) runs with what PLAY would give the game.
struct StartFrom<'a> {
    exe: &'a Path,
    exe_dir: &'a Path,
    root: &'a Path,
    bin: &'a Path,
    cache: &'a Path,
    data: &'a Path,
    logs: &'a Path,
    program: &'a Path,
    nv_profile: bool,
    scan: &'a crate::pcscan::Scan,
    series_s: bool,
    picked_env: &'a [(String, String)],
    handed: bool,
}

/// `k=v` in the game's switches, in place of one `k` had.
fn put_in(env: &mut Vec<(String, String)>, k: &str, v: &str) {
    env.retain(|(key, _)| key != k);
    env.push((k.to_owned(), v.to_owned()));
}

/// Step 5 of [`launch`]: the game's switches from the choices, and the rule table's decision (its
/// lines for the log).
fn switches(f: &StartFrom, opt: &Options) -> (Vec<(String, String)>, crate::autoset::Decision) {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, v: &str| put_in(&mut env, k, v);
    put("LARP_CACHE_DIR", &f.cache.to_string_lossy());
    put("LARP_DATA_DIR", &f.data.to_string_lossy());
    let rate = match opt.get("frame_rate") {
        r @ ("30" | "40" | "60" | "90" | "120") => r.to_owned(),
        _ => "60".to_owned(),
    };
    put("LARP_FRAME_RATE", &rate);
    // Light mode (`larp_hle::light`): only when chosen here; off leaves settings.ini's (F10's).
    if opt.lower("light") == "on" {
        put("LARP_LIGHT", "1");
    }
    let resolution = opt.lower("resolution");
    if resolution != "default" && !resolution.is_empty() {
        put("LARP_RESOLUTION", &resolution);
    }
    // Ultrawide (`crate::ultrawide`): only when chosen here; default leaves settings.ini's (F10's).
    let ultrawide = opt.lower("ultrawide");
    if matches!(ultrawide.as_str(), "auto" | "on" | "off") {
        put("LARP_ULTRAWIDE", &ultrawide);
    }
    put("LARP_DLSS_PATH", &f.bin.join("dlss").to_string_lossy());
    put("LARP_FSR_PATH", &f.bin.join("fsr").to_string_lossy());
    put("LARP_STREAMLINE_DIR", &f.bin.join("streamline").to_string_lossy());
    if f.bin.join("SDL3.dll").is_file() {
        put("LARP_SDL_PATH", &f.bin.to_string_lossy());
    } else if f.exe_dir.join("SDL3.dll").is_file() {
        put("LARP_SDL_PATH", &f.exe_dir.to_string_lossy());
    }
    // What the game finds beside its program, named, so a game run from the run folder has the
    // package's: the driver profile's choice, the Protagonist Swap mod's .ini and .log beside
    // this program as before, and the package's replacement shaders where this program carries none.
    put("LARP_NV_PROFILE", if f.nv_profile { "1" } else { "0" });
    // The Mangrove folder, one of the places Reflex 2 Frame Warp looks for NVIDIA's library.
    put("LARP_MANGROVE_DIR", &f.root.to_string_lossy());
    put("LARP_PROTAGONIST_SWAP_DIR", &f.exe_dir.to_string_lossy());
    if f.program != f.exe
        && crate::SHADER_REPLACE.is_empty()
        && let Some(dir) = package_shaders(f.exe_dir)
    {
        put("LARP_SHADER_REPLACE", &dir.to_string_lossy());
    }
    let owned = match opt.lower("licenses").as_str() {
        "none" => String::new(),
        "all" | "" => "9PN4LLBR8RCH,9PLVSSH8849X".to_owned(),
        list => list
            .split(',')
            .filter_map(|n| match n.trim() {
                "ultimate" => Some("9PN4LLBR8RCH"),
                "vcp" => Some("9PLVSSH8849X"),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(","),
    };
    if !owned.is_empty() {
        put("LARP_OWNED", &owned);
    }
    // The replacement shaders are the program's own (`larp_gpu::shader_replace`): no folder is
    // named, so none of another build's is run.
    // The game's crash reports beside its log.
    put("LARP_CRASH_LOG", &f.logs.join("crashes.log").to_string_lossy());
    // The rule table's choices for this PC (`autoset.rs`), each in the log; what the player set
    // wins: settings.ini (and so F10), options.ini, and the rules' switches in the environment this
    // was started with (passed on, the only ones taken from it).
    let mut player = crate::autoset::Player::default();
    if let Ok(bytes) = std::fs::read(f.data.join(TITLE_ID).join("settings.ini")) {
        player.read_settings(&bytes);
    }
    if opt.lower("texture_detail") == "full" {
        player.add("texture_detail", "full", "options.ini");
    }
    if opt.lower("light") == "on" {
        player.add("light_mode", "on", "options.ini");
    }
    for s in opt.get("switches").split(',').map(str::trim) {
        if let Some((k, v)) = s.split_once('=') {
            player.add(k.trim(), v.trim(), "options.ini switches");
        }
    }
    for name in crate::autoset::rule_names() {
        if let Ok(v) = std::env::var(name) {
            player.add(name, &v, "the environment");
            put(name, &v);
        }
    }
    // The launcher window's choices for this start (not remembered): the player's own values.
    for (k, v) in f.picked_env {
        player.add(k, v, if f.handed { "the launcher window (handed over)" } else { "the launcher window" });
        put(k, v);
    }
    let auto = crate::autoset::decide(f.scan, f.series_s, &player);
    for (k, v) in &auto.switches {
        put(k, v);
    }
    let auto_settings = auto.auto_settings();
    if let Some(a) = &auto_settings {
        put("LARP_AUTO_SETTINGS", a);
    }
    (env, auto)
}

/// options.ini's `switches` (`LARP_NAME=value, ...`), last of the game's switches; what is not one
/// is left out, its line returned.
fn ini_switches(opt: &Options, env: &mut Vec<(String, String)>) -> Vec<String> {
    let mut said = Vec::new();
    for s in opt.get("switches").split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match s.split_once('=') {
            Some((k, v)) if k.trim().starts_with("LARP_") => put_in(env, k.trim(), v.trim()),
            _ => said.push(format!("options.ini switches: not LARP_NAME=value, left out: {s}")),
        }
    }
    said
}

/// What the launcher's shader compile ([`compile_command`]) needs of this start, kept while the
/// launcher window is open.
#[derive(Clone)]
struct CompileFrom {
    exe: PathBuf,
    exe_dir: PathBuf,
    root: PathBuf,
    bin: PathBuf,
    cache: PathBuf,
    data: PathBuf,
    logs: PathBuf,
    game_dir: PathBuf,
    options_ini: PathBuf,
    scan: crate::pcscan::Scan,
    /// What a build that handed this start over said for it.
    this_start: Vec<(String, String)>,
    env: Vec<(String, String)>,
}

static COMPILE_FROM: std::sync::Mutex<Option<CompileFrom>> = std::sync::Mutex::new(None);

/// The launcher's shader compile, as PLAY would start the game now for `series_s` (`compile.rs`):
/// the game's program (the run folder's copy, made current as PLAY makes it; its NVIDIA profile
/// written as PLAY writes it, with no administrator prompt), the game's switches from the same
/// choices (the window's, options.ini's and settings.ini's as they are now, written nowhere), the
/// game's folder; `prepare-shaders` with no window. `count`: only how many it would make, run as
/// this program with the same switches, nothing copied or written. With it the records it reads
/// and the folder of the logs. `Err`: why not.
pub(crate) fn compile_command(series_s: bool, count: bool) -> Result<(Command, PathBuf, PathBuf), String> {
    let (c, program, env) = start_env(series_s, count)?;
    let mut cmd = Command::new(if count { &c.exe } else { &program });
    cmd.arg("prepare-shaders");
    if count {
        cmd.arg("--count");
    }
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with("LARP_") {
            cmd.env_remove(&k);
        }
    }
    cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    cmd.current_dir(&c.root).stdin(Stdio::null()).creation_flags(NO_WINDOW);
    Ok((cmd, c.cache.join("pipelines").join(crate::prepare::RECORDS), c.logs.clone()))
}

/// What the launcher's benchmark (`bench.rs`) gives VIrage to start the game with: the game's
/// program as PLAY would start it now (the run folder's copy made current, its NVIDIA profile
/// written), PLAY's switches without the folders (VIrage gives its own data folder, with a copy of
/// the saves; the pipeline cache is given back to it as `--cache`, so the run is warm), the game's
/// program file, the player's saves, the cache and the logs folder.
pub(crate) struct BenchStart {
    pub program: PathBuf,
    pub env: Vec<(String, String)>,
    pub game_exe: PathBuf,
    pub saves: PathBuf,
    pub cache: PathBuf,
    pub logs: PathBuf,
    pub root: PathBuf,
}

pub(crate) fn bench_start(series_s: bool) -> Result<BenchStart, String> {
    let (c, program, mut env) = start_env(series_s, false)?;
    env.retain(|(k, _)| !matches!(k.to_ascii_uppercase().as_str(), "LARP_DATA_DIR" | "LARP_GAME_DIR" | "LARP_CACHE_DIR"));
    Ok(BenchStart {
        program,
        env,
        game_exe: c.game_dir.join(TITLE_EXE),
        saves: c.data.join(TITLE_ID).join("saves"),
        cache: c.cache.clone(),
        logs: c.logs.clone(),
        root: c.root.clone(),
    })
}

/// The launcher's root and logs folders while its window is open (`bench.rs`).
pub(crate) fn launcher_folders() -> Option<(PathBuf, PathBuf)> {
    COMPILE_FROM.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|c| (c.root.clone(), c.logs.clone()))
}

/// The start's program and switches as PLAY would make them now (`compile_command`, `bench_start`).
fn start_env(series_s: bool, count: bool) -> Result<(CompileFrom, PathBuf, Vec<(String, String)>), String> {
    let c = COMPILE_FROM.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or("the launcher window is not open")?;
    if let Some(other) = crate::builds::chosen_for_start(&c.options_ini).0
        && !other.to_string_lossy().eq_ignore_ascii_case(&c.exe.to_string_lossy())
    {
        return Err(format!("another build plays ({}): it compiles at its own start", other.display()));
    }
    let mut say = Say::new(false);
    let mut opt = Options::read(&c.options_ini, &mut say);
    for (k, v) in &c.this_start {
        opt.set_memory(k, v);
    }
    // The window's choices as PLAY takes them (`launcher_window`), and their plan, kept in memory.
    let title_data = c.data.join(TITLE_ID);
    let settings = launcher::read_settings(&title_data.join("settings.ini"));
    let saved = launcher::Saved::read(opt.get("console"), opt.get("light"), settings.as_deref());
    let rec = launcher::recommend_for(&c.scan, series_s);
    let plan = launcher::Choices { series_s, ..launcher::Choices::initial(&rec.choices, &saved) }.plan();
    for (k, v) in plan.options.iter().chain(&plan.this_start) {
        opt.set_memory(k, v);
    }
    let mut picked_env = c.env.clone();
    picked_env.extend(plan.env.into_iter().map(|(k, v)| (k.to_owned(), v)));
    let (nv_profile, _) = profile_wanted(std::env::var("LARP_NV_PROFILE").ok().as_deref(), opt.get("switches"), c.scan.card.as_ref());
    // The count writes nothing: this program (the same bytes the copy gets) with the copy's switches.
    let program = if count {
        c.game_dir.join(RUN_FOLDER).join(RUN_EXE)
    } else {
        run_copy(&c.exe, &c.exe_dir, &c.game_dir.join(RUN_FOLDER)).map_or_else(|_| c.exe.clone(), |(p, _)| p)
    };
    if nv_profile && !count && std::env::var("LARP_LAUNCH_DRY").is_err() {
        let _ = Command::new(&program)
            .args(["nvprofile", "--write"])
            .creation_flags(NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let from = StartFrom {
        exe: &c.exe,
        exe_dir: &c.exe_dir,
        root: &c.root,
        bin: &c.bin,
        cache: &c.cache,
        data: &c.data,
        logs: &c.logs,
        program: &program,
        nv_profile,
        scan: &c.scan,
        series_s,
        picked_env: &picked_env,
        handed: !c.this_start.is_empty() || !c.env.is_empty(),
    };
    let (mut env, _) = switches(&from, &opt);
    let _ = ini_switches(&opt, &mut env);
    if count {
        // (no driver profile written for this program's name: not in the pipelines' identity)
        put_in(&mut env, "LARP_NV_PROFILE", "0");
    }
    Ok((c, program, env))
}

/// The launcher's steps; the process's exit code: 0, the game's own when it failed, or 1 when
/// the start was stopped (and the player told).
fn launch(args: Args, no_dialogs: Option<&str>) -> Result<i32> {
    let exe = std::env::current_exe().context("the program's path")?;
    let exe_dir = exe.parent().context("the program's folder")?.to_owned();
    let root = if exe_dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin")) {
        exe_dir.parent().map_or(exe_dir.clone(), Path::to_path_buf)
    } else {
        exe_dir.clone()
    };
    let bin = root.join("bin");
    let explorer = own_console();
    if explorer {
        // Started by a double-click: no console window beside the game's.
        use windows_sys::Win32::System::Console::FreeConsole;
        // SAFETY: no pointers; nothing of this process writes to the console after this.
        unsafe { FreeConsole() };
    }
    let mut say = Say::new(!explorer);
    say.line(&format!("{APP} {} {} in {}", env!("CARGO_PKG_VERSION"), crate::summary::build_stamp(), root.display()));
    say.line(&match no_dialogs {
        None => "dialogs: shown".to_owned(),
        Some(why) => format!("dialogs: none ({why}): options.ini's choices, no downloads, no administrator prompt"),
    });
    // 0. The package, before anything is made beside the program (a zip's temporary copy): the
    // log goes into the game's folder when options.ini names it or a look over the drives finds
    // it (no picker), else beside the program.
    if let Some(problem) = package_problem(&exe, &exe_dir, &bin) {
        say.line(&problem);
        let ini = root.join("options.ini");
        let named = ini.is_file().then(|| PathBuf::from(Options::read(&ini, &mut say).get("game_dir")));
        let game = named
            .filter(|d| !d.as_os_str().is_empty() && d.join(TITLE_EXE).is_file())
            .or_else(|| find_game(&root));
        open_logs(&mut say, game.as_deref(), &root);
        message(APP, &format!("{problem}{}", log_named()), true);
        return Ok(1);
    }
    let cache = root.join("cache");
    // The saves and the title's own data live in the user's AppData, kept whatever happens to
    // this folder (a new build unpacked elsewhere, this folder deleted); this folder's `data`
    // only where Windows names no AppData.
    let data = std::env::var_os("LOCALAPPDATA")
        .map_or_else(|| root.join("data"), |l| PathBuf::from(l).join(APP_DIR).join("data"));
    for d in [&cache, &data] {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    // Started by another build's launcher for the build chosen there (`builds::hand_off`): that
    // launcher's options.ini (the player's choices) and its window's choices for this start.
    let handed = crate::builds::this_start();
    let options_ini = handed.as_ref().map(|h| h.options_ini.clone()).filter(|p| p.is_file()).unwrap_or_else(|| root.join("options.ini"));
    let mut opt = Options::read(&options_ini, &mut say);
    let mut picked_env: Vec<(String, String)> = Vec::new();
    if let Some(h) = &handed {
        say.line(&format!("handed over by another build: options from {}; for this start {:?} {:?}", options_ini.display(), h.this_start, h.env));
        for (k, v) in &h.this_start {
            opt.set_memory(k, v);
        }
        picked_env.extend(h.env.iter().cloned());
    }

    // 1. The game, and the logs in its folder.
    let Some(game_dir) = game_folder(&mut opt, &root, &mut say) else {
        open_logs(&mut say, None, &root);
        let text = format!("No game folder: Mangrove needs the folder with {TITLE_EXE}.");
        say.line(&text);
        message(APP, &format!("{text}{}", log_named()), true);
        return Ok(1);
    };
    let logs = open_logs(&mut say, Some(game_dir.as_path()), &root);
    let title = game_dir.join(TITLE_EXE);
    carry_saves(&root, &data, &game_dir, std::env::var_os("LOCALAPPDATA").map(PathBuf::from), &mut say);

    // 2. The PC scan (`pcscan.rs`), and the console it suggests (`autoset.rs`).
    let scan = crate::pcscan::scan();
    let scan_lines = scan.lines();
    for l in &scan_lines {
        say.line(l);
    }
    let (suggest_s, suggested) = crate::autoset::suggest(&scan);
    let card = scan.card.as_ref().map(|c| (c.name.clone(), c.own_mb));

    // The console.
    let named = match opt.lower("console").as_str() {
        "x" | "series-x" | "seriesx" => Some(false),
        "s" | "series-s" | "seriess" => Some(true),
        _ => None,
    };
    // The launcher window opens at every start by a double-click: a remembered console only picks
    // the window's choice. It used to stay away once Play had remembered one (Shift brought it
    // back), so from the second click on the game started with no window, which testers took for a
    // launcher that does not open. `play --series-x|--series-s` (another build's hand-off, scripts)
    // still starts the game at once. `None`: no window (`LARP_LAUNCHER_WINDOW=0`, or it could not
    // be made), the dialogs follow. `Some(None)`: closed.
    let asks = args.console.is_none() && dialogs();
    let from_window = if asks && launcher::enabled() {
        *COMPILE_FROM.lock().unwrap_or_else(|e| e.into_inner()) = Some(CompileFrom {
            exe: exe.clone(),
            exe_dir: exe_dir.clone(),
            root: root.clone(),
            bin: bin.clone(),
            cache: cache.clone(),
            data: data.clone(),
            logs: logs.clone(),
            game_dir: game_dir.clone(),
            options_ini: options_ini.clone(),
            scan: scan.clone(),
            this_start: handed.as_ref().map(|h| h.this_start.clone()).unwrap_or_default(),
            env: picked_env.clone(),
        });
        let picked = launcher_window(&scan, &opt, &game_dir, &bin, &cache, &logs, &data, &mut say);
        // The Library page's shader compile ends with the window: PLAY starts the game after it.
        if let Some(line) = crate::compile::end() {
            say.line(&line);
        }
        if let Some(line) = crate::bench::end() {
            say.line(&line);
        }
        if matches!(picked, Some(Some(_))) {
            // this start goes by options.ini as the window's Settings page left it (frame rate,
            // resolution, licenses ...), with what a handing-over build said for this start on top
            opt = Options::read(&options_ini, &mut say);
            if let Some(h) = &handed {
                for (k, v) in &h.this_start {
                    opt.set_memory(k, v);
                }
            }
        }
        picked
    } else {
        None
    };
    // This start's options from the window (not written), for a build handed the start.
    let mut this_start: Vec<(String, String)> = Vec::new();
    let series_s = if let Some(picked) = from_window {
        let Some(c) = picked else {
            say.line("launcher window closed: nothing started");
            return Ok(0);
        };
        let plan = c.plan();
        for (k, v) in &plan.options {
            opt.set(k, v, &mut say);
        }
        for (k, v) in &plan.this_start {
            opt.set_memory(k, v);
            this_start.push(((*k).to_owned(), v.clone()));
        }
        if !plan.settings.is_empty() {
            let ini = data.join(TITLE_ID).join("settings.ini");
            match launcher::write_settings(&ini, &plan.settings) {
                Ok(()) => say.line(&format!("launcher window: {} written to {}", launcher::keys(&plan.settings), ini.display())),
                Err(e) => say.line(&format!("launcher window: {} not written ({e})", ini.display())),
            }
        }
        say.line(&format!("launcher window: {c:?}"));
        picked_env.extend(plan.env.into_iter().map(|(k, v)| (k.to_owned(), v)));
        c.series_s
    } else {
        match (args.console, named) {
        (Some(c), _) => matches!(c, crate::Console::SeriesS),
        (None, Some(s)) if !args.ask && !shift_held() => s,
        // Nobody to ask: options.ini's, else the one the card suggests (the question's default).
        (None, named) if !dialogs() => named.unwrap_or(suggest_s),
        _ => {
            const X: i32 = 1001;
            const S: i32 = 1002;
            const FOLDER: i32 = 1003;
            const LIGHT: i32 = 1004;
            let card_line = match &card {
                Some((name, mb)) => format!("Your card: {name}, {:.1} GB.", *mb as f64 / 1024.0),
                None => "Your card: not known.".to_owned(),
            };
            loop {
                let links = [
                    (X, "Xbox Series X\nThe full console: the game's higher detail and resolution. For cards with 10 GB or more.".to_owned()),
                    (S, "Xbox Series S\nThe smaller console: lower detail and resolution, lighter on the card and the processor. For 8 GB cards.".to_owned()),
                    (FOLDER, format!("Another game folder\nNow: {}", game_dir.display())),
                    (
                        LIGHT,
                        if opt.lower("light") == "on" {
                            "Light mode: on (choose to turn it off)\nFewer people and cars and a shorter detail distance; the time saved renders a sharper picture.".to_owned()
                        } else {
                            "Light mode: off (choose to turn it on)\nFor low-end PCs: fewer people and cars and a shorter detail distance; the time saved renders a sharper picture.".to_owned()
                        },
                    ),
                ];
                let (got, remember) = choose(
                    APP,
                    "Start the game as which Xbox?",
                    &format!("{card_line} Either way the game is the same; the console sets how much it draws."),
                    &links,
                    if suggest_s { S } else { X },
                    Some("Always start this way (hold Shift while starting to choose again)"),
                );
                match got {
                    Some(X) | Some(S) => {
                        let s = got == Some(S);
                        opt.set("console", if remember { if s { "s" } else { "x" } } else { "ask" }, &mut say);
                        break s;
                    }
                    Some(LIGHT) => {
                        let to = if opt.lower("light") == "on" { "off" } else { "on" };
                        opt.set("light", to, &mut say);
                    }
                    Some(FOLDER) => {
                        if let Some(p) = pick_folder(&format!("The game's folder (the one with {TITLE_EXE})")) {
                            if p.join(TITLE_EXE).is_file() {
                                opt.set("game_dir", &p.to_string_lossy(), &mut say);
                                // Start again with the new folder.
                                return launch(args, no_dialogs);
                            }
                            message(APP, &format!("{} has no {TITLE_EXE}.", p.display()), true);
                        }
                    }
                    _ => return Ok(0),
                }
            }
        }
        }
    };
    say.line(&format!("game: {}, as an Xbox Series {}", title.display(), if series_s { "S" } else { "X" }));
    if let Some(line) = &suggested {
        say.line(line);
    }

    // 3. The upscalers' libraries.
    let missing = missing_upscalers(&bin);
    // Asked after the launcher window too: its Best settings page has a Download button, but a player
    // who never opens it got no DLSS at all (an RTX 5080 tester's window said DLSS wasn't
    // supported, 12-12: the files had never been offered since the window took the console question).
    if !missing.is_empty() && opt.lower("upscalers") != "skip" && bin.join("libraries.ps1").is_file() && dialogs() {
        const GET: i32 = 2001;
        const SKIP: i32 = 2002;
        let links = [
            (GET, "Download them now\nAbout 200 MB from NVIDIA's and AMD's own GitHub pages, each file checked. A window shows the progress.".to_owned()),
            (SKIP, "Play without them\nThe game's own upscaler; no DLSS, no frame generation.".to_owned()),
        ];
        let (got, never) = choose(
            APP,
            "DLSS, DLSS frame generation and FSR are not here yet",
            &format!("Missing: {}. The package does not carry NVIDIA's and AMD's libraries.", missing.join(", ")),
            &links,
            GET,
            Some("Don't ask again (options.ini: upscalers = ask asks again)"),
        );
        if got == Some(GET) {
            let done = download_upscalers(&bin);
            say.line(&format!("upscalers' download: {done:?}; missing now: {:?}", missing_upscalers(&bin)));
        } else if never {
            opt.set("upscalers", "skip", &mut say);
        }
    }

    // 4. The program the game runs as: a copy in the game's folder under its own name; on
    // NVIDIA cards (or LARP_NV_PROFILE=1) NVIDIA's shader heap setting goes into the copy's
    // driver profile, else nothing is written into the driver's settings (the module's comment).
    let (nv_profile, why) =
        profile_wanted(std::env::var("LARP_NV_PROFILE").ok().as_deref(), opt.get("switches"), scan.card.as_ref());
    // Another build chosen in the Builds page (options.ini's `build`): that program plays (builds.rs),
    // with the same console, intro and this start's choices. Not for `play --series-x|--series-s`
    // (scripts and the hand-off itself): a named console runs this program, as before.
    if args.console.is_none() {
        let over = crate::builds::HandOver { options_ini: options_ini.clone(), this_start: this_start.clone(), env: picked_env.clone() };
        let (chosen, stale) = crate::builds::chosen_for_start(&options_ini);
        if let Some(line) = stale {
            say.line(&line);
        }
        match crate::builds::hand_off(chosen.as_deref(), &exe, series_s, args.intro, &over) {
            Some(Ok(code)) => {
                say.line(&format!("build: handed over to the chosen program; it ended with {code}"));
                return Ok(code);
            }
            Some(Err(e)) => say.line(&format!("build: the chosen program did not start ({e}); this one plays")),
            None => {}
        }
    }
    let program = match run_copy(&exe, &exe_dir, &game_dir.join(RUN_FOLDER)) {
        Ok((program, said)) => {
            say.line(&format!("game program: {} ({said})", program.display()));
            program
        }
        Err(why) => {
            say.line(&format!(
                "game program: {} (no copy in the game's folder: {why}; this program's driver profile, if it has one, applies)",
                exe.display()
            ));
            exe.clone()
        }
    };
    if nv_profile {
        ask_heap_again(&logs, &mut opt, &mut say);
    }
    let nv = if nv_profile {
        format!("shader heap setting {} ({why})", nvprofile(&program, &mut opt, &mut say))
    } else {
        format!("nothing written ({why}; LARP_NV_PROFILE=1 writes); {}", nv_lookup(&program))
    };
    say.line(&format!("NVIDIA driver profile: {nv}"));
    // Menyoo DX12, when the Mods page installed it in the run folder: the Story characters plugin
    // copied into its plugins folder when this package's changed (`ui_logic::menyoo`).
    let menyoo_plugin = crate::ui_logic::menyoo::plugin_in_package(&root, &exe_dir);
    if let Some(line) = crate::ui_logic::menyoo::sync_plugin(&game_dir.join(RUN_FOLDER), menyoo_plugin.as_deref()) {
        say.line(&line);
    }
    if program != exe {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        carry_cache(&cache, &root, local.as_deref(), &mut say);
    }

    // 4b. The PC: every check in the log; the ones with a fix are offered once a start.
    pc_checks(&cache, &mut opt, &mut say);

    // 5. The switches: only these, none taken over from where this was started.
    let from = StartFrom { exe: &exe, exe_dir: &exe_dir, root: &root, bin: &bin, cache: &cache, data: &data, logs: &logs, program: &program, nv_profile, scan: &scan, series_s, picked_env: &picked_env, handed: handed.is_some() };
    let (mut env, auto) = switches(&from, &opt);
    let mut put = |k: &str, v: &str| put_in(&mut env, k, v);
    let auto_settings = auto.auto_settings();
    for l in &auto.lines {
        say.line(l);
    }

    // 6. Keys and their pictures.
    let bindings = root.join("bindings.ini");
    // The player's keys: the defaults at the first start, so mouse and keyboard work with a
    // controller connected too, and the Key Bindings page has a file to write.
    if !bindings.is_file()
        && let Err(e) = std::fs::write(&bindings, larp_pc_icons::bindings::DEFAULTS)
    {
        say.line(&format!("bindings.ini not written ({e})"));
    }
    put("LARP_MNK_BINDINGS_USER", &bindings.to_string_lossy());
    if bindings.is_file() {
        put("LARP_MNK_BINDINGS", &bindings.to_string_lossy());
    }
    let pads = controllers(&bin);
    let pad_said = if pads.is_empty() { "no controller found".to_owned() } else { format!("controller found: {}", pads.join("; ")) };
    let icons_opt = opt.lower("pc_icons");
    // The player's choice on the Key Bindings page (F10): `ButtonPrompts` in bindings.ini;
    // options.ini's `pc_icons = on/off` wins over it.
    let prompts = std::fs::read_to_string(&bindings)
        .ok()
        .and_then(|text| larp_pc_icons::bindings::read(&larp_pc_icons::bindings::without_bad_lines(&text).0).ok())
        .and_then(|b| b.setting("ButtonPrompts").map(|v| v.trim().to_ascii_lowercase()))
        .unwrap_or_default();
    let want_icons = match icons_opt.as_str() {
        "off" => false,
        "on" => true,
        _ => match prompts.as_str() {
            "keyboard" => true,
            "controller" => false,
            _ => pads.is_empty(),
        },
    };
    let chosen = match (icons_opt.as_str(), prompts.as_str()) {
        ("on" | "off", _) => Some("options.ini".to_owned()),
        (_, p @ ("keyboard" | "controller")) => Some(format!("F10, Key Bindings, On-screen buttons: {p}")),
        _ => None,
    };
    let icons = if want_icons {
        let out = cache.join("pc-icons");
        let mut cmd = Command::new(&exe);
        cmd.arg("pc-icons").arg("--game-dir").arg(&game_dir).arg("--out").arg(&out).arg("--bindings").arg(&bindings);
        cmd.creation_flags(NO_WINDOW).env("LARP_CACHE_DIR", &cache);
        match cmd.output() {
            Ok(o) if o.status.success() => {
                for l in String::from_utf8_lossy(&o.stdout).lines() {
                    say.line(l);
                }
                put("LARP_PC_ICONS", &out.to_string_lossy());
                put("LARP_MNK_BINDINGS", &out.join("bindings.ini").to_string_lossy());
                match &chosen {
                    Some(c) => format!("on ({c}; {pad_said})"),
                    None => format!("on ({pad_said})"),
                }
            }
            Ok(o) => {
                say.line(&String::from_utf8_lossy(&o.stderr));
                format!("off: the icons were not made (exit {:?})", o.status.code())
            }
            Err(e) => format!("off: {e}"),
        }
    } else if let Some(c) = &chosen {
        format!("off ({c}), the game's own Xbox buttons")
    } else {
        format!(
            "off: {pad_said}, the game's own Xbox buttons (F10, Key Bindings, On-screen buttons: keyboard shows the keys from the next start)"
        )
    };
    say.line(&format!("PC key icons: {icons}"));
    for l in ini_switches(&opt, &mut env) {
        say.line(&l);
    }
    say.line(&format!(
        "switches: {}",
        env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
    ));
    // The game's command line.
    let mut game_args: Vec<std::ffi::OsString> = vec!["run".into(), title.clone().into(), "--execute".into()];
    if series_s {
        game_args.extend(["--console".into(), "series-s".into()]);
    }
    let budget = opt.lower("stream_budget");
    if budget != "default" && budget.parse::<u64>().is_ok_and(|b| b > 0) {
        game_args.extend(["--stream-budget".into(), budget.into()]);
    }
    game_args.push("--".into());
    if !args.intro {
        game_args.push("-skipToIIS".into());
    }
    if std::env::var("LARP_LAUNCH_DRY").is_ok_and(|v| v.trim() == "1") {
        say.line(&format!(
            "dry run (LARP_LAUNCH_DRY=1): the game is not started; it would be: {} {} (in {}, the switches above)",
            program.display(),
            game_args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" "),
            root.display()
        ));
        return Ok(0);
    }

    // 7. Windows' GPU events beside the game's log, in files of this run's own: a watcher of a run
    // just closed goes on 8 s after its game, and with one name for all runs wrote into the next
    // run's file (a tester's 12-07 logs: three "done" lines, samples twice, its own run's lost).
    // The file is added to play.log at the end and removed; the old names go.
    let run = std::process::id();
    let watch_log = logs.join(format!("gpu-events-{run}.log"));
    let watch_stop = logs.join(format!("gpu-watch-{run}.stop"));
    for old in ["gpu-events.log", "gpu-watch.stop"] {
        let _ = std::fs::remove_file(logs.join(old));
    }
    let _ = std::fs::remove_file(&watch_log);
    let _ = std::fs::remove_file(&watch_stop);
    let watch_script = bin.join("gpu-watch.ps1");
    let watching = opt.lower("gpu_watch") != "off" && watch_script.is_file() && {
        Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
            .arg(&watch_script)
            .arg("-Log")
            .arg(&watch_log)
            .arg("-Stop")
            .arg(&watch_stop)
            .arg("-Since")
            .arg(utc_now())
            .creation_flags(NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    };

    // 8. The game.
    let log = logs.join("play.log");
    if log.is_file() {
        let _ = std::fs::rename(&log, logs.join("play-prev.log"));
    }
    let mut out = File::create(&log).with_context(|| format!("creating {}", log.display()))?;
    // The PC scan and the launcher's choices first, where the game's lines follow.
    for l in scan_lines.iter().chain(&suggested).chain(&auto.lines) {
        let _ = writeln!(out, "{l}");
    }
    let err = out.try_clone()?;
    let mut game = Command::new(&program);
    game.args(&game_args);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with("LARP_") {
            game.env_remove(&k);
        }
    }
    game.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    game.current_dir(&root).stdin(Stdio::null()).stdout(out).stderr(err).creation_flags(NO_WINDOW);
    say.line(&format!("log: {}", log.display()));
    let started = Instant::now();
    let status = game.spawn().and_then(|mut c| c.wait());
    let code = status.as_ref().ok().and_then(|s| s.code());
    let played = started.elapsed();
    // Its own words, before the launcher's lines go after them.
    let said = if code.is_some_and(|c| c != 0) { error_in_log(&log) } else { None };

    let mut tail = OpenOptions::new().append(true).open(&log).ok();
    let mut add = |s: &str| {
        if let Some(f) = &mut tail {
            let _ = writeln!(f, "{s}");
        }
    };
    add(&format!(
        "---- launcher: Xbox Series {}; card {}; auto settings {}; game program {}; NVIDIA driver profile: {nv}; PC key icons: {icons}; played {:.0} s; exit {code:?} ----",
        if series_s { "S" } else { "X" },
        card.as_ref().map_or("not known".to_owned(), |(n, mb)| format!("{n} {mb} MB")),
        auto_settings.as_deref().unwrap_or("none"),
        program.display(),
        played.as_secs_f64()
    ));
    if watching {
        let _ = File::create(&watch_stop);
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until
            && !std::fs::read_to_string(&watch_log).is_ok_and(|t| t.contains("gpu-watch: done"))
        {
            std::thread::sleep(Duration::from_millis(500));
        }
        match std::fs::read_to_string(&watch_log) {
            Ok(t) => {
                add("---- gpu watch (bin\\gpu-watch.ps1): Windows events and GPU samples during the run ----");
                add(t.trim_end());
            }
            Err(_) => add("---- gpu watch: no lines (it did not start) ----"),
        }
        let _ = std::fs::remove_file(&watch_stop);
        let _ = std::fs::remove_file(&watch_log);
    }
    // The play in one line, last in the log and in the launcher's: what a tester pastes.
    let summary = std::fs::read(&log)
        .ok()
        .and_then(|bytes| crate::summary::of_log(&String::from_utf8_lossy(&bytes)).line(&crate::summary::build_stamp()));
    if let Some(summary) = &summary {
        add(&format!("---- {summary} ----"));
        say.line(summary);
    }
    // The session in the play history (history.rs), whatever its end: a crash is one too.
    let (history_line, session) = crate::history::record_session_rec(&log, &logs, &exe);
    say.line(&history_line);
    // and in the play time the launcher's Play page shows (sessions.rs)
    if crate::sessions::record_log(&log) {
        say.line("play time: the session is in the ledger");
    }
    // The run's end in the launcher's log before anything waits on the player.
    say.line(&format!("exit {code:?} after {:.0} s", played.as_secs_f64()));
    if let Some(said) = &said {
        say.line(&format!("the game said: {said}"));
    }
    // The small questionnaire (survey.rs): only where dialogs are allowed, the player has not turned
    // it off (options.ini `survey`, or LARP_SURVEY=0), the game was really played (five minutes:
    // a game closed during its start brings no window up after it), and it never blocks: Esc or
    // closing the window is a skip.
    if let Some(r) = session.filter(|_| {
        status.is_ok()
            && played >= SURVEY_AFTER
            && dialogs()
            && launcher::enabled()
            && opt.lower("survey") != "off"
            && std::env::var("LARP_SURVEY").map_or(true, |v| v.trim() != "0")
    }) {
        let crashed = !matches!(r.end, crate::history::End::Exit);
        match launcher::ask_survey(&scan, &root, &data, &logs, &game_dir, crashed) {
            Some(answers) => {
                let stored = crate::history::history_path().is_some_and(|p| crate::history::set_survey(&p, &r.session_id(), &answers));
                say.line(&format!("questionnaire: answered ({}); {}", launcher::survey_line(&answers), if stored { "kept in the history" } else { "not kept (the history line was not found)" }));
            }
            None => say.line("questionnaire: skipped"),
        }
    }
    match (status, code) {
        (Err(e), _) => {
            message(APP, &format!("The game did not start: {e}\n\nLog: {}", log.display()), true);
            Ok(1)
        }
        (Ok(_), Some(0)) => Ok(0),
        (Ok(_), c) => {
            let what = match c.map(|c| c as u32) {
                Some(0x887A_0005) | Some(0x887A_0006) => "The graphics card stopped answering (device removed).".to_owned(),
                _ if played < Duration::from_secs(60) => "The game did not start.".to_owned(),
                Some(c) => format!("The game ended with an error (code 0x{c:08X})."),
                None => "The game ended with an error.".to_owned(),
            };
            let said = said.map(|s| format!("\n\nIt said:\n{s}")).unwrap_or_default();
            message(APP, &format!("{what}{said}\n\nIts log is {}: send it with your report.", log.display()), true);
            Ok(c.filter(|&c| c != 0).unwrap_or(1))
        }
    }
}

/// How long a session runs before the questionnaire is offered after it.
const SURVEY_AFTER: Duration = Duration::from_secs(300);

#[cfg(test)]
mod saves_tests {
    use super::*;

    fn slot(data: &Path, name: &str) {
        let v = data.join(TITLE_ID).join("saves").join("0009000000000001").join("cfg").join(name).join("v3");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join("0"), b"save").unwrap();
        std::fs::write(v.join("manifest"), b"m").unwrap();
    }

    #[test]
    fn a_new_folder_gets_the_earlier_saves_and_keeps_its_own() {
        let base = std::env::temp_dir().join(format!("larp-carry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Extract All: Downloads/larp-port-one-t16/larp-port, then .../larp-port-one-t17/larp-port.
        let old = base.join("larp-port-one-t16").join("larp-port");
        let new = base.join("larp-port-one-t17").join("larp-port");
        let game = base.join("game");
        let local = base.join("local");
        slot(&old.join("data"), "SARC0003~1");
        // The new folder: the title's profile only, no slot.
        let player = new.join("data").join(TITLE_ID).join("saves").join("0009000000000001").join("cfg").join("Player~1");
        std::fs::create_dir_all(&player).unwrap();
        std::fs::write(player.join("0"), b"p").unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let mut say = Say::new(false);
        carry_saves(&new, &new.join("data"), &game, Some(local.clone()), &mut say);
        let here = new.join("data").join(TITLE_ID).join("saves");
        assert_eq!(save_slots(&here).0, 1, "{:?}", say.early);
        let kept = std::fs::read_dir(new.join("data").join(TITLE_ID)).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("saves-before-carry-")).count();
        assert_eq!(kept, 1);
        let record = std::fs::read_to_string(local.join(APP_DIR).join("installs.txt")).unwrap();
        assert!(record.contains("larp-port-one-t17"));
        // A second start: slots here now, nothing copied again.
        slot(&old.join("data"), "SARC0004~1");
        carry_saves(&new, &new.join("data"), &game, Some(local.clone()), &mut say);
        assert_eq!(save_slots(&here).0, 1);
        // The old folder is untouched.
        assert_eq!(save_slots(&old.join("data").join(TITLE_ID).join("saves")).0, 2);
        // Data in AppData (build 18 on): the newest earlier saves, with the layer's settings.
        std::fs::write(old.join("data").join(TITLE_ID).join("settings.ini"), b"x").unwrap();
        let appdata = local.join(APP_DIR).join("data");
        carry_saves(&new, &appdata, &game, Some(local.clone()), &mut say);
        assert_eq!(save_slots(&appdata.join(TITLE_ID).join("saves")).0, 2, "{:?}", say.early);
        assert!(appdata.join(TITLE_ID).join("settings.ini").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod run_copy_tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("larp-runcopy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn the_game_runs_from_a_copy_made_only_when_the_bytes_differ() {
        let base = folder("copy");
        let pkg = base.join("mangrove-build33").join("mangrove");
        let game = base.join("game");
        std::fs::create_dir_all(pkg.join("D3D12")).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let exe = pkg.join("mangrove.exe");
        std::fs::write(&exe, b"build 33").unwrap();
        std::fs::write(pkg.join("D3D12").join("D3D12Core.dll"), b"core 620").unwrap();
        std::fs::write(pkg.join("D3D12").join("d3d12SDKLayers.dll"), b"layers 620").unwrap();
        let run = game.join(RUN_FOLDER);

        // First start: everything copied, the program under its own name.
        let (program, said) = run_copy(&exe, &pkg, &run).unwrap();
        assert_eq!(program, run.join(RUN_EXE));
        assert_eq!(std::fs::read(&program).unwrap(), b"build 33");
        assert_eq!(std::fs::read(run.join("D3D12").join("D3D12Core.dll")).unwrap(), b"core 620");
        assert!(said.contains(RUN_EXE) && said.contains(r"D3D12\D3D12Core.dll"), "{said}");
        // Next start, same build: nothing copied.
        let (_, said) = run_copy(&exe, &pkg, &run).unwrap();
        assert_eq!(said, "the copy holds this program's bytes already");
        // A new build unpacked into another folder: only what differs, at the same path.
        let pkg34 = base.join("mangrove-build34").join("mangrove");
        std::fs::create_dir_all(pkg34.join("D3D12")).unwrap();
        let exe34 = pkg34.join("mangrove.exe");
        std::fs::write(&exe34, b"build 34").unwrap();
        std::fs::write(pkg34.join("D3D12").join("D3D12Core.dll"), b"core 620").unwrap();
        let (program34, said) = run_copy(&exe34, &pkg34, &run).unwrap();
        assert_eq!(program34, program);
        assert_eq!(said, format!("copied: {RUN_EXE}"));
        assert_eq!(std::fs::read(&program).unwrap(), b"build 34");
        // The runtime file the new package no longer has is gone; no part file is left.
        assert!(!run.join("D3D12").join("d3d12SDKLayers.dll").exists());
        assert!(std::fs::read_dir(&run).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".part")));
        // Started from the run folder itself: nothing to copy.
        let (same, said) = run_copy(&program, &run, &run).unwrap();
        assert_eq!(same, program);
        assert_eq!(said, "the copy holds this program's bytes already");
        // No D3D12 folder in the package: no copy (the game then runs as the package's program).
        std::fs::remove_dir_all(pkg34.join("D3D12")).unwrap();
        assert!(run_copy(&exe34, &pkg34, &run).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_running_copy_is_not_replaced_and_leaves_no_part_file() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let base = folder("held");
        let from = base.join("mangrove.exe");
        let to = base.join(RUN_EXE);
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        // As a running program's file: open without FILE_SHARE_DELETE (read sharing only).
        let held = OpenOptions::new().read(true).share_mode(1).open(&to).unwrap();
        assert!(copy_if_differs(&from, &to).is_err());
        assert_eq!(std::fs::read(&to).unwrap(), b"old");
        assert!(!base.join(format!("{RUN_EXE}.part")).exists());
        drop(held);
        assert!(copy_if_differs(&from, &to).unwrap());
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        assert!(!copy_if_differs(&from, &to).unwrap());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn same_bytes_compares_every_chunk() {
        let base = folder("same");
        let (a, b) = (base.join("a"), base.join("b"));
        let mut big = vec![7u8; (1 << 20) + 4097];
        std::fs::write(&a, &big).unwrap();
        std::fs::write(&b, &big).unwrap();
        assert!(same_bytes(&a, &b));
        *big.last_mut().unwrap() = 8;
        std::fs::write(&b, &big).unwrap();
        assert!(!same_bytes(&a, &b), "a difference past the first chunk");
        big.pop();
        std::fs::write(&b, &big).unwrap();
        assert!(!same_bytes(&a, &b), "another length");
        assert!(!same_bytes(&a, &base.join("missing")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_profile_is_written_on_nvidia_cards_or_with_the_switch_at_1() {
        use crate::pcscan::{AMD, Gpu, NVIDIA};
        let card = |vendor, own_mb, integrated| Gpu { name: "card".into(), vendor, own_mb, integrated, ..Gpu::default() };
        let (n5080, n3080, n4060, amd, igpu) = (
            card(NVIDIA, 16_303, false),
            card(NVIDIA, 10_240, false),
            card(NVIDIA, 7_948, false),
            card(AMD, 16_368, false),
            card(NVIDIA, 16_384, true),
        );
        let w = |env, switches, c: Option<&Gpu>| profile_wanted(env, switches, c).0;
        // Auto (unset or "auto"): every NVIDIA card of its own, whatever its memory.
        assert!(w(None, "", Some(&n5080)), "build 34: the 5080 gets the 1 GiB shader heap");
        assert!(w(Some("auto"), "", Some(&n5080)));
        assert!(w(None, "", Some(&n3080)), "10 GB too (Smooth Motion off in the profile)");
        assert!(w(None, "", Some(&n4060)), "8 GB too");
        assert!(!w(None, "", Some(&amd)));
        assert!(!w(None, "", Some(&igpu)));
        assert!(!w(None, "", None));
        // The switch wins over the card either way.
        assert!(!w(Some("0"), "", Some(&n5080)));
        assert!(!w(Some("on"), "", Some(&n5080)));
        assert!(!w(Some("0"), "", Some(&n4060)));
        assert!(w(Some(" 1 "), "LARP_FRAME_RATE=60", None));
        // options.ini's switches are the game's last word, so they decide here too.
        assert!(w(None, "LARP_STALL_MS=70, LARP_NV_PROFILE=1", Some(&amd)));
        assert!(!w(Some("1"), "LARP_NV_PROFILE=0", Some(&n5080)));
        assert!(w(None, "LARP_NV_PROFILE=0,LARP_NV_PROFILE=1", None), "the last one counts");
        assert!(profile_wanted(None, "", Some(&n5080)).1.contains("16303 MB"));
        assert_eq!(switch_value("LARP_A=1, LARP_NV_PROFILE = 1 ,junk", "LARP_NV_PROFILE").as_deref(), Some("1"));
        assert_eq!(switch_value("", "LARP_NV_PROFILE"), None);
    }

    #[test]
    fn the_package_shaders_are_found_as_the_layer_would_beside_the_program() {
        let base = folder("shaders");
        let pkg = base.join("dl").join("mangrove");
        std::fs::create_dir_all(&pkg).unwrap();
        assert_eq!(package_shaders(&pkg), None);
        std::fs::create_dir_all(pkg.join("bin").join("shader-replace")).unwrap();
        assert_eq!(package_shaders(&pkg), Some(pkg.join("bin").join("shader-replace")));
        std::fs::create_dir_all(pkg.join("shader-replace")).unwrap();
        assert_eq!(package_shaders(&pkg), Some(pkg.join("shader-replace")));
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod carry_cache_tests {
    use super::*;

    fn cache_with_pipelines(folder: &Path, marker: &str) {
        let p = folder.join("cache").join("pipelines");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("names-x.bin"), marker).unwrap();
    }

    #[test]
    fn a_new_folder_takes_the_newest_earlier_cache_by_a_rename() {
        let base = std::env::temp_dir().join(format!("larp-carrycache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (b31, b32, b33) = (base.join("b31").join("mangrove"), base.join("b32").join("mangrove"), base.join("b33").join("mangrove"));
        let local = base.join("local");
        cache_with_pipelines(&b31, "31");
        std::thread::sleep(Duration::from_millis(50));
        cache_with_pipelines(&b32, "32");
        std::fs::create_dir_all(local.join(APP_DIR)).unwrap();
        let record = format!("{}\r\n{}\r\n{}\r\n", b31.display(), b32.display(), b33.display());
        std::fs::write(local.join(APP_DIR).join("installs.txt"), record).unwrap();
        let cache = b33.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let mut say = Say::new(false);
        carry_cache(&cache, &b33, Some(&local), &mut say);
        assert_eq!(std::fs::read_to_string(cache.join("pipelines").join("names-x.bin")).unwrap(), "32", "{:?}", say.early);
        assert!(!b32.join("cache").exists(), "renamed, not copied");
        assert!(b31.join("cache").join("pipelines").is_dir(), "the older one stays");
        assert!(say.early.iter().any(|l| l.starts_with("cache: carried from")), "{:?}", say.early);
        // A cache with anything in it is never replaced.
        carry_cache(&cache, &b33, Some(&local), &mut say);
        assert_eq!(std::fs::read_to_string(cache.join("pipelines").join("names-x.bin")).unwrap(), "32");
        assert!(b31.join("cache").join("pipelines").is_dir());
        // Nothing earlier: an empty cache stays, said.
        let b34 = base.join("b34").join("mangrove");
        let empty = b34.join("cache");
        std::fs::create_dir_all(&empty).unwrap();
        carry_cache(&empty, &b34, Some(&base.join("nobody")), &mut say);
        assert!(empty.is_dir() && std::fs::read_dir(&empty).unwrap().next().is_none());
        assert_eq!(say.early.last().map(String::as_str), Some("cache: new (no earlier build's cache to carry)"));
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// The game folder the window shot shows (the package's, or a folder beside it).
pub fn shot_game_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let root = if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin")) { dir.parent().map(Path::to_path_buf).unwrap_or(dir) } else { dir };
    find_game_folder(&root).unwrap_or(root)
}

#[cfg(test)]
mod removal_tests {
    use super::last_removal;

    #[test]
    fn newest_removal_of_crashes_log() {
        let dir = std::env::temp_dir().join(format!("larp-removal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(last_removal(&dir), None);
        std::fs::write(
            dir.join("crashes.log"),
            "unix time 100, process 1\nlarp: host GPU failure: host GPU device removed after 1 submissions\n\n\
             unix time 300, process 2\nlarp: panicked at something else\n\n\
             unix time 200, process 3\nlarp: host GPU failure: a placed buffer's creation on a removed device: x\n",
        )
        .unwrap();
        assert_eq!(last_removal(&dir), Some(200));
        std::fs::remove_dir_all(&dir).ok();
    }
}
