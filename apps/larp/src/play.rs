//! `larp` with no command (a double-click in Explorer), or `larp play`: the player's launcher, in the
//! program itself. One program for both consoles: it asks whether the title runs as an Xbox
//! Series X or an Xbox Series S (remembered when asked to), sets the layer up as the package's
//! scripts did, starts `larp run` on the title and waits for it.
//!
//! The package's folder is the program's own (or the one above, when the program sits in a `bin`
//! folder). In it: `options.ini` (made at the first start, every key explained), `bindings.ini`
//! (the player's keys, optional), and the folders the program fills: `cache\`, `data\` (the game's
//! saves and settings), `logs\` (`play.log` the game's log, `launcher.log` this launcher's).
//! Under `bin\`: SDL3, the upscalers' libraries (`dlss`, `fsr`, `streamline`), the replacement
//! shaders (`shader-replace`) and the scripts (`libraries.ps1` downloads the upscalers,
//! `gpu-watch.ps1` records Windows' GPU events).
//!
//! In turn: the game's folder (options.ini; else looked for on every drive; else asked for with
//! Windows' folder picker), the console (options.ini's `console = x|s`, or asked; holding Shift at
//! the start asks again), the upscalers' libraries (offered for download once while missing),
//! NVIDIA's shader heap setting (`larp nvprofile`, as administrator once), the PC key icons
//! (`larp pc-icons`, unless a controller is connected at the start), the switches, then the game.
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
/// `CREATE_NEW_CONSOLE`: a console window of its own (the download's progress).
const NEW_CONSOLE: u32 = 0x0000_0010;

/// What `larp play` takes; a double-click is `Args::default()`.
#[derive(Default)]
pub struct Args {
    /// The console, in place of options.ini's and of the question.
    pub console: Option<crate::Console>,
    /// Ask which console even when options.ini names one.
    pub ask: bool,
    /// Keep the title's intro video (`-skipToIIS` is passed otherwise).
    pub intro: bool,
}

/// The launcher's lines: into `logs\launcher.log`, and onto the console when there is one to see.
struct Say {
    file: Option<File>,
    console: bool,
}

impl Say {
    fn line(&mut self, s: &str) {
        if self.console {
            println!("{s}");
        }
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "{s}");
        }
    }
}

/// options.ini's keys, their defaults and what each says, in the file's order.
const OPTIONS: [(&str, &str, &str); 12] = [
    ("game_dir", "", "the game's folder, the one with game_scarlett_master.exe (found or asked for at the first start)"),
    ("console", "ask", "ask (a choice at every start), x (Xbox Series X) or s (Xbox Series S); hold Shift while starting to choose again"),
    ("frame_rate", "60", "the frame rate cap: 30, 40 or 60"),
    ("resolution", "default", "default (the game's own setting) or 3840x2160, 2560x1440, 1920x1080, 1664x936, 1280x720"),
    ("stream_budget", "default", "default (the console's own) or a number of MB, lower, for a card with less memory"),
    ("licenses", "all", "the add-ons you own: all, none, or ultimate,vcp"),
    ("pc_icons", "auto", "keyboard and mouse pictures in place of the Xbox buttons: auto (unless a controller is connected at the start), on, off"),
    ("texture_detail", "auto", "auto (one or two levels down on cards with little memory) or full"),
    ("upscalers", "ask", "DLSS, frame generation and FSR libraries while they are missing: ask (once), skip"),
    ("gpu_watch", "on", "Windows' GPU events added to logs\\play.log: on or off"),
    ("nvprofile", "ask", "NVIDIA's shader heap setting for larp-port.exe: ask (Windows' administrator prompt while it is not set) or skip"),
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
                "; larp-port's options, read at every start. larp-port.exe writes game_dir and console here;\n\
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

fn message(title: &str, text: &str, error: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW};
    let (t, m) = (wide(title), wide(text));
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    // SAFETY: terminated strings.
    unsafe { MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_OK | icon | MB_SETFOREGROUND) };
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

/// The card with the most memory of its own: its name and that memory in MB.
fn card() -> Option<(String, u64)> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    // SAFETY: DXGI's own calls.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut best: Option<(String, u64)> = None;
        for i in 0..8 {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let mb = desc.DedicatedVideoMemory as u64 / (1024 * 1024);
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            if best.as_ref().is_none_or(|(_, m)| mb > *m) {
                best = Some((name, mb));
            }
        }
        best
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
    let dir = match found {
        Some(d) => {
            say.line(&format!("game folder found: {}", d.display()));
            d
        }
        None => loop {
            let picked = pick_folder(&format!("The game's folder (the one with {TITLE_EXE})"))?;
            if has(&picked) {
                break picked;
            }
            message("larp-port", &format!("{} has no {TITLE_EXE}. Pick the game's folder.", picked.display()), true);
        },
    };
    opt.set("game_dir", &dir.to_string_lossy(), say);
    Some(dir)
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
    let secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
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
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .and_then(|s| s.code());
    match code {
        Some(0) => "set".into(),
        Some(3) => "not an NVIDIA card".into(),
        Some(2) if opt.lower("nvprofile") == "skip" => "not set (options.ini: nvprofile = skip)".into(),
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

/// This program with `args`, as administrator (Windows' prompt), hidden; its exit code.
fn run_as_admin(exe: &Path, args: &str) -> Result<u32, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let (verb, file, params) = (wide("runas"), wide(&exe.to_string_lossy()), wide(args));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_HIDE;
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

/// The texture levels to drop for a card of `mb` MB as this console: Series X's titles assume about
/// 13 GB for the game's graphics, Series S's about 8 GB (the package's launcher's table).
fn texture_drop(series_s: bool, mb: u64) -> u32 {
    match (series_s, mb) {
        (_, 0) => 0,
        (true, ..=6656) => 2,
        (true, ..=8704) => 1,
        (false, ..=8704) => 2,
        (false, ..=12800) => 1,
        _ => 0,
    }
}

pub fn run(args: Args) -> Result<()> {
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
    let logs = root.join("logs");
    let cache = root.join("cache");
    let data = root.join("data");
    for d in [&logs, &cache, &data] {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    let mut say = Say { file: File::create(logs.join("launcher.log")).ok(), console: !explorer };
    say.line(&format!("larp-port {} in {}", env!("CARGO_PKG_VERSION"), root.display()));
    let mut opt = Options::read(&root.join("options.ini"), &mut say);

    // 1. The game.
    let Some(game_dir) = game_folder(&mut opt, &root, &mut say) else {
        message("larp-port", &format!("No game folder: larp-port needs the folder with {TITLE_EXE}."), true);
        return Ok(());
    };
    let title = game_dir.join(TITLE_EXE);

    // 2. The console.
    let card = card();
    let card_mb = card.as_ref().map_or(0, |c| c.1);
    let named = match opt.lower("console").as_str() {
        "x" | "series-x" | "seriesx" => Some(false),
        "s" | "series-s" | "seriess" => Some(true),
        _ => None,
    };
    let series_s = match (args.console, named) {
        (Some(c), _) => matches!(c, crate::Console::SeriesS),
        (None, Some(s)) if !args.ask && !shift_held() => s,
        _ => {
            const X: i32 = 1001;
            const S: i32 = 1002;
            const FOLDER: i32 = 1003;
            let suggest_s = card_mb > 0 && card_mb <= 8704;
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
                    "larp-port",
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
                                return run(args);
                            }
                            message("larp-port", &format!("{} has no {TITLE_EXE}.", p.display()), true);
                        }
                    }
                    _ => return Ok(()),
                }
            }
        }
    };
    say.line(&format!("game: {}, as an Xbox Series {}", title.display(), if series_s { "S" } else { "X" }));

    // 3. The upscalers' libraries.
    let missing = missing_upscalers(&bin);
    if !missing.is_empty() && opt.lower("upscalers") != "skip" && bin.join("libraries.ps1").is_file() {
        const GET: i32 = 2001;
        const SKIP: i32 = 2002;
        let links = [
            (GET, "Download them now\nAbout 200 MB from NVIDIA's and AMD's own GitHub pages, each file checked. A window shows the progress.".to_owned()),
            (SKIP, "Play without them\nThe game's own upscaler; no DLSS, no frame generation.".to_owned()),
        ];
        let (got, never) = choose(
            "larp-port",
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
            let done = Command::new("powershell.exe")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
                .creation_flags(NEW_CONSOLE)
                .status();
            say.line(&format!("upscalers' download: {done:?}; missing now: {:?}", missing_upscalers(&bin)));
        } else if never {
            opt.set("upscalers", "skip", &mut say);
        }
    }

    // 4. NVIDIA's shader heap setting.
    let nv = nvprofile(&exe, &mut opt, &mut say);
    say.line(&format!("NVIDIA shader heap setting for this program: {nv}"));

    // 5. The switches: only these, none taken over from where this was started.
    let mut env: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, v: &str| {
        env.retain(|(key, _)| key != k);
        env.push((k.to_owned(), v.to_owned()));
    };
    put("LARP_CACHE_DIR", &cache.to_string_lossy());
    put("LARP_DATA_DIR", &data.to_string_lossy());
    let rate = match opt.get("frame_rate") {
        r @ ("30" | "40" | "60") => r.to_owned(),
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
    let shaders = bin.join("shader-replace");
    if shaders.is_dir() {
        put("LARP_SHADER_REPLACE", &shaders.to_string_lossy());
    }
    put("LARP_SECTION_MB", "2");
    put("LARP_D3D12_DRED", "faults");
    let detail = if opt.lower("texture_detail") == "full" { 0 } else { texture_drop(series_s, card_mb) };
    if detail > 0 {
        put("LARP_TEXTURE_DETAIL", &detail.to_string());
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
    let want_icons = match icons_opt.as_str() {
        "off" => false,
        "on" => true,
        _ => pads.is_empty(),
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
                format!("on ({pad_said})")
            }
            Ok(o) => {
                say.line(&String::from_utf8_lossy(&o.stderr));
                format!("off: the icons were not made (exit {:?})", o.status.code())
            }
            Err(e) => format!("off: {e}"),
        }
    } else if icons_opt == "off" {
        "off (options.ini)".to_owned()
    } else {
        format!("off: {pad_said}, the game's own Xbox buttons (options.ini: pc_icons = on keeps the PC icons)")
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

    // 7. Windows' GPU events beside the game's log.
    let watch_log = logs.join("gpu-events.log");
    let watch_stop = logs.join("gpu-watch.stop");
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
    let out = File::create(&log).with_context(|| format!("creating {}", log.display()))?;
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

    let mut tail = OpenOptions::new().append(true).open(&log).ok();
    let mut add = |s: &str| {
        if let Some(f) = &mut tail {
            let _ = writeln!(f, "{s}");
        }
    };
    add(&format!(
        "---- launcher: Xbox Series {}; card {}; texture detail -{detail}; NVIDIA shader heap setting: {nv}; PC key icons: {icons}; played {:.0} s; exit {code:?} ----",
        if series_s { "S" } else { "X" },
        card.as_ref().map_or("not known".to_owned(), |(n, mb)| format!("{n} {mb} MB")),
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
    }
    say.line(&format!("exit {code:?} after {:.0} s", played.as_secs_f64()));
    match (status, code) {
        (Err(e), _) => message("larp-port", &format!("The game did not start: {e}\n\nLog: {}", log.display()), true),
        (Ok(_), Some(0)) => {}
        (Ok(_), c) => {
            let what = match c.map(|c| c as u32) {
                Some(0x887A_0005) | Some(0x887A_0006) => "The graphics card stopped answering (device removed).".to_owned(),
                Some(c) => format!("The game ended with an error (code 0x{c:08X})."),
                None => "The game ended with an error.".to_owned(),
            };
            message("larp-port", &format!("{what}\n\nIts log is {}: send it with your report.", log.display()), true);
        }
    }
    Ok(())
}
