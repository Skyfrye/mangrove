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
//! NVIDIA's shader heap setting (`larp nvprofile`, as administrator once), the PC key icons
//! (`larp pc-icons`, unless a controller is connected at the start), the switches, then the game.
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

/// The title's executable in its folder.
const TITLE_EXE: &str = "game_scarlett_master.exe";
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
const LOG_FOLDER: &str = "mangrove-logs";

/// The program's name in its boxes and log, and its folder in `%LOCALAPPDATA%`.
const APP: &str = "Mangrove";
const APP_DIR: &str = "mangrove";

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
const OPTIONS: [(&str, &str, &str); 13] = [
    ("game_dir", "", "the game's folder, the one with game_scarlett_master.exe (found or asked for at the first start)"),
    ("console", "ask", "ask (a choice at every start), x (Xbox Series X) or s (Xbox Series S); hold Shift while starting to choose again"),
    ("frame_rate", "60", "the frame rate cap: 30, 40, 60, 90 or 120 (90 and 120 for fast cards and frame generation on a high refresh display)"),
    ("resolution", "default", "default (the game's own setting) or 3840x2160, 2560x1440, 1920x1080, 1664x936, 1280x720"),
    ("stream_budget", "default", "default (the console's own) or a number of MB, lower, for a card with less memory"),
    ("licenses", "all", "the add-ons you own: all, none, or ultimate,vcp"),
    ("pc_icons", "auto", "keyboard and mouse pictures in place of the Xbox buttons: auto (unless a controller is connected at the start), on, off"),
    ("texture_detail", "auto", "auto (one or two levels down on cards with little memory) or full"),
    ("upscalers", "ask", "DLSS, frame generation and FSR libraries while they are missing: ask (once), skip"),
    ("gpu_watch", "on", "Windows' GPU events added to the game's log (mangrove-logs\\play.log in the game's folder): on or off"),
    ("nvprofile", "ask", "NVIDIA's shader heap setting for mangrove.exe: ask (Windows' administrator prompt while it is not set) or skip"),
    ("pc_checks", "ask", "Windows settings that slow or close the game (pagefile, GPU scheduling): ask (offer the fix while one is wrong) or skip; the log has them either way"),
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
            let v = if k == "game_dir" {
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

    /// `key = value` in place of the key's line, every other line kept; at the end when missing.
    fn set(&mut self, key: &str, value: &str, say: &mut Say) {
        if let Some(slot) = self.values.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value.to_owned();
        }
        let text = std::fs::read_to_string(&self.ini).unwrap_or_default();
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let at = lines.iter().rposition(|l| {
            l.trim_start().trim_start_matches('\u{feff}').split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
        });
        match at {
            Some(i) => lines[i] = format!("{key} = {value}"),
            None => lines.push(format!("{key} = {value}")),
        }
        if let Err(e) = std::fs::write(&self.ini, lines.join("\r\n") + "\r\n") {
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
fn error_in_log(log: &Path) -> Option<String> {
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
fn controllers(bin: &Path) -> Vec<String> {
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
const TITLE_ID: &str = "7952987A";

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

fn missing_upscalers(bin: &Path) -> Vec<&'static str> {
    UPSCALERS.iter().filter(|(dir, files)| files.iter().any(|f| !bin.join(dir).join(f).is_file())).map(|(d, _)| *d).collect()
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

/// NVIDIA's shader heap setting in the driver's profile of this program (`larp nvprofile`): read
/// without rights; written as administrator, with Windows' prompt, while options.ini's
/// `nvprofile` is `ask` (a refused prompt sets it to `skip`).
fn nvprofile(exe: &Path, opt: &mut Options, say: &mut Say) -> String {
    let code = Command::new(exe)
        .arg("nvprofile")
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
        Some(2) => match run_as_admin(exe, "nvprofile") {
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

/// The checks of the PC (`pcsetup.rs`): each in the log; while options.ini's `pc_checks` is `ask`
/// and one with a fix is wrong, a dialog offers the fixes (a refusal with the box ticked sets
/// `skip`). Nothing is changed without the player's yes.
fn pc_checks(cache: &Path, opt: &mut Options, say: &mut Say) {
    use crate::pcsetup::Status;
    let checks = crate::pcsetup::checks(cache);
    for check in &checks {
        say.line(&check.line());
    }
    let wrong: Vec<_> = checks.iter().filter(|c| matches!(c.status, Status::Warn | Status::Bad)).collect();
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
pub fn run(args: Args) -> Result<()> {
    let policy = dialogs_policy();
    let _ = DIALOGS.set(policy.is_ok());
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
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
    let mut opt = Options::read(&root.join("options.ini"), &mut say);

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
    let series_s = match (args.console, named) {
        (Some(c), _) => matches!(c, crate::Console::SeriesS),
        (None, Some(s)) if !args.ask && !shift_held() => s,
        // Nobody to ask: options.ini's, else the one the card suggests (the question's default).
        (None, named) if !dialogs() => named.unwrap_or(suggest_s),
        _ => {
            const X: i32 = 1001;
            const S: i32 = 1002;
            const FOLDER: i32 = 1003;
            let card_line = match &card {
                Some((name, mb)) => format!("Your card: {name}, {:.1} GB.", *mb as f64 / 1024.0),
                None => "Your card: not known.".to_owned(),
            };
            loop {
                let links = [
                    (X, "Xbox Series X\nThe full console: the game's higher detail and resolution. For cards with 10 GB or more.".to_owned()),
                    (S, "Xbox Series S\nThe smaller console: lower detail and resolution, lighter on the card and the processor. For 8 GB cards.".to_owned()),
                    (FOLDER, format!("Another game folder\nNow: {}", game_dir.display())),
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
    };
    say.line(&format!("game: {}, as an Xbox Series {}", title.display(), if series_s { "S" } else { "X" }));
    if let Some(line) = &suggested {
        say.line(line);
    }

    // 3. The upscalers' libraries.
    let missing = missing_upscalers(&bin);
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
            let script = format!(
                "& {{ . '{0}\\libraries.ps1'; Get-UpscalerLibraries '{0}' -Yes; Start-Sleep -Seconds 3 }}",
                bin.to_string_lossy().replace('\'', "''")
            );
            // Through the shell, a console of its own: a started-by-a-double-click launcher has
            // let its console go (`FreeConsole`), and a child given its stale standard handles
            // is refused (os error 50, every tester's download on 2026-12-08).
            let done = shell_run(
                "open",
                "powershell.exe",
                &format!("-NoProfile -ExecutionPolicy Bypass -Command \"{script}\""),
                windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
            );
            say.line(&format!("upscalers' download: {done:?}; missing now: {:?}", missing_upscalers(&bin)));
        } else if never {
            opt.set("upscalers", "skip", &mut say);
        }
    }

    // 4. NVIDIA's shader heap setting.
    let nv = nvprofile(&exe, &mut opt, &mut say);
    say.line(&format!("NVIDIA shader heap setting for this program: {nv}"));

    // 4b. The PC: every check in the log; the ones with a fix are offered once a start.
    pc_checks(&cache, &mut opt, &mut say);

    // 5. The switches: only these, none taken over from where this was started.
    let mut env: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, v: &str| {
        env.retain(|(key, _)| key != k);
        env.push((k.to_owned(), v.to_owned()));
    };
    put("LARP_CACHE_DIR", &cache.to_string_lossy());
    put("LARP_DATA_DIR", &data.to_string_lossy());
    let rate = match opt.get("frame_rate") {
        r @ ("30" | "40" | "60" | "90" | "120") => r.to_owned(),
        _ => "60".to_owned(),
    };
    put("LARP_FRAME_RATE", &rate);
    let resolution = opt.lower("resolution");
    if resolution != "default" && !resolution.is_empty() {
        put("LARP_RESOLUTION", &resolution);
    }
    put("LARP_DLSS_PATH", &bin.join("dlss").to_string_lossy());
    put("LARP_FSR_PATH", &bin.join("fsr").to_string_lossy());
    put("LARP_STREAMLINE_DIR", &bin.join("streamline").to_string_lossy());
    if bin.join("SDL3.dll").is_file() {
        put("LARP_SDL_PATH", &bin.to_string_lossy());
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
    put("LARP_CRASH_LOG", &logs.join("crashes.log").to_string_lossy());
    // The rule table's choices for this PC (`autoset.rs`), each in the log; what the player set
    // wins: settings.ini (and so F10), options.ini, and the rules' switches in the environment this
    // was started with (passed on, the only ones taken from it).
    let mut player = crate::autoset::Player::default();
    if let Ok(bytes) = std::fs::read(data.join(TITLE_ID).join("settings.ini")) {
        player.read_settings(&bytes);
    }
    if opt.lower("texture_detail") == "full" {
        player.add("texture_detail", "full", "options.ini");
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
    let auto = crate::autoset::decide(&scan, series_s, &player);
    for (k, v) in &auto.switches {
        put(k, v);
    }
    let auto_settings = auto.auto_settings();
    if let Some(a) = &auto_settings {
        put("LARP_AUTO_SETTINGS", a);
    }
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
        .and_then(|text| larp_pc_icons::bindings::read(&text).ok())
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
    for s in opt.get("switches").split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match s.split_once('=') {
            Some((k, v)) if k.trim().starts_with("LARP_") => put(k.trim(), v.trim()),
            _ => say.line(&format!("options.ini switches: not LARP_NAME=value, left out: {s}")),
        }
    }
    say.line(&format!(
        "switches: {}",
        env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
    ));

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
    let mut game = Command::new(&exe);
    game.arg("run").arg(&title).arg("--execute");
    if series_s {
        game.args(["--console", "series-s"]);
    }
    let budget = opt.lower("stream_budget");
    if budget != "default" && budget.parse::<u64>().is_ok_and(|b| b > 0) {
        game.args(["--stream-budget", &budget]);
    }
    game.arg("--");
    if !args.intro {
        game.arg("-skipToIIS");
    }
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
        "---- launcher: Xbox Series {}; card {}; auto settings {}; NVIDIA shader heap setting: {nv}; PC key icons: {icons}; played {:.0} s; exit {code:?} ----",
        if series_s { "S" } else { "X" },
        card.as_ref().map_or("not known".to_owned(), |(n, mb)| format!("{n} {mb} MB")),
        auto_settings.as_deref().unwrap_or("none"),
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
    say.line(&format!("exit {code:?} after {:.0} s", played.as_secs_f64()));
    if let Some(said) = &said {
        say.line(&format!("the game said: {said}"));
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
