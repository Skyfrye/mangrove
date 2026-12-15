// Ported from Ignition's Extras.cs, (c) 2026 zro, MIT License
//! Extras.cs (`Tools`): the small services the pages share, without the pictures: the bug report
//! text, the shader cache's folders and size, the save backups, play time text, release notes as
//! plain text, whether a folder is on a spinning disk, the desktop shortcuts and the icon file.
//!
//! Not ported: the graphics-card list and the driver-age warning (the scan is `pcscan.rs`; it has
//! no driver date, and the rules in `autoset.rs` say what an old driver costs), and the in-memory
//! bitmap icon builder (an icon file is written from a PNG as it is).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::pcscan::Scan;
use crate::play::launcher::zip::Writer;

use super::Package;

pub const PLAY_ARG: &str = "--play";
/// Mangrove started again by itself: `--reopen=x,y,width,height,maximized`.
pub const REOPEN_ARG: &str = "--reopen";

// ------------------------------------------------------------------ text

/// `1.5 GB`, `20 MB`, `3 KB`, `nothing`.
pub fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
    } else if bytes >= 1 << 20 {
        format!("{} MB", (bytes as f64 / (1u64 << 20) as f64).round() as u64)
    } else if bytes > 0 {
        format!("{} KB", (bytes / 1024).max(1))
    } else {
        "nothing".to_owned()
    }
}

/// `2 h 5 min`, `7 min`.
pub fn duration(t: Duration) -> String {
    let mins = t.as_secs_f64() / 60.0;
    if t.as_secs() >= 3600 { format!("{} h {} min", t.as_secs() / 3600, (t.as_secs() / 60) % 60) } else { format!("{} min", (mins.round() as u64).max(1)) }
}

/// A release's notes as plain text for a prompt: markdown marks taken out, at most `max_lines`
/// lines and about `max_chars` characters; None when there is nothing.
pub fn plain_notes(body: &str, max_lines: usize, max_chars: usize) -> Option<String> {
    fn strip_links(l: &str) -> String {
        // ![alt](url) is dropped, [text](url) keeps its text.
        let mut out = String::new();
        let c: Vec<char> = l.chars().collect();
        let mut i = 0;
        while i < c.len() {
            let image = c[i] == '!' && c.get(i + 1) == Some(&'[');
            if c[i] == '[' || image {
                let open = if image { i + 1 } else { i };
                if let Some(close) = c[open + 1..].iter().position(|&x| x == ']').map(|p| open + 1 + p) && c.get(close + 1) == Some(&'(')
                    && let Some(end) = c[close + 2..].iter().position(|&x| x == ')').map(|p| close + 2 + p)
                {
                    if !image {
                        out.extend(&c[open + 1..close]);
                    }
                    i = end + 1;
                    continue;
                }
            }
            out.push(c[i]);
            i += 1;
        }
        out
    }
    let mut lines = Vec::new();
    for raw in body.replace('\r', "").split('\n') {
        let l = raw.trim();
        if l.is_empty() || l.starts_with("<!--") {
            continue;
        }
        let mut l = strip_links(l);
        l = l.trim_start_matches('#').trim_start().to_owned();
        if let Some(r) = l.strip_prefix(['-', '*', '+']).filter(|r| r.starts_with(char::is_whitespace)) {
            l = format!("\u{b7}  {}", r.trim_start());
        }
        let l = l.replace("**", "").replace("__", "").replace('`', "").trim_end().to_owned();
        if !l.is_empty() {
            lines.push(l);
        }
    }
    if lines.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut n = 0;
    for l in &lines {
        if n == max_lines || out.chars().count() + l.chars().count() > max_chars {
            out.push('\u{2026}');
            break;
        }
        out.push_str(l);
        out.push('\n');
        n += 1;
    }
    Some(out.trim_end().to_owned())
}

// ------------------------------------------------------------------ disks and folders

pub fn folder_size(dir: &Path) -> u64 {
    walkdir::WalkDir::new(dir).into_iter().flatten().filter(|e| e.file_type().is_file()).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()
}

/// Whether the drive a folder is on is a spinning hard disk (it has a seek penalty), as Windows
/// reports it; None when it cannot tell (a network drive, an old driver).
pub fn on_hard_disk(path: &Path) -> Option<bool> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let full = std::fs::canonicalize(path).ok()?;
    let text = full.to_string_lossy().trim_start_matches(r"\\?\").to_owned();
    let b = text.as_bytes();
    if b.len() < 2 || b[1] != b':' {
        return None;
    }
    let dev = super::wide0(&format!("\\\\.\\{}", &text[..2]));
    // SAFETY: a query-only handle on the volume, closed; the buffers are as long as they are told.
    unsafe {
        let h = CreateFileW(dev.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        // STORAGE_PROPERTY_QUERY { StorageDeviceSeekPenaltyProperty (7), PropertyStandardQuery (0) }
        let mut query = [0u8; 12];
        query[..4].copy_from_slice(&7u32.to_le_bytes());
        let mut answer = [0u8; 12]; // DEVICE_SEEK_PENALTY_DESCRIPTOR { Version, Size, IncursSeekPenalty }
        let mut got = 0u32;
        let ok = DeviceIoControl(h, 0x2D1400, query.as_ptr().cast(), 12, answer.as_mut_ptr().cast(), 12, &mut got, std::ptr::null_mut());
        CloseHandle(h);
        (ok != 0 && got >= 9).then_some(answer[8] != 0)
    }
}

// ------------------------------------------------------------------ the shader cache

/// Every folder the shaders and pipelines may be kept in: `cache\` of the package, the folder
/// `LARP_CACHE_DIR` names, and a `cache\` in the game's folder.
pub fn cache_dirs(pkg: &Package) -> Vec<PathBuf> {
    let mut dirs = vec![pkg.cache_dir()];
    let mut add = |d: PathBuf| {
        if d.is_dir() && !dirs.iter().any(|x| crate::builds::same_path(x, &d)) {
            dirs.push(d);
        }
    };
    if let Ok(d) = std::env::var("LARP_CACHE_DIR") && !d.trim().is_empty() {
        add(PathBuf::from(d.trim()));
    }
    if let Some(g) = &pkg.game_dir {
        add(g.join("cache"));
    }
    dirs
}

pub fn cache_size(pkg: &Package) -> u64 {
    cache_dirs(pkg).iter().map(|d| folder_size(d)).sum()
}

/// Empties every shader cache folder, read-only files included (they are made again as the game
/// runs); how many files could not go (in use by another program).
pub fn clear_cache(pkg: &Package) -> usize {
    let mut left = 0;
    for dir in cache_dirs(pkg) {
        for e in walkdir::WalkDir::new(&dir).contents_first(true).into_iter().flatten() {
            let p = e.path();
            if e.file_type().is_file() {
                if let Ok(m) = std::fs::metadata(p) {
                    let mut perm = m.permissions();
                    perm.set_readonly(false);
                    let _ = std::fs::set_permissions(p, perm);
                }
                if std::fs::remove_file(p).is_err() {
                    left += 1;
                }
            } else if e.depth() > 0 && e.file_type().is_dir() {
                let _ = std::fs::remove_dir(p);
            }
        }
    }
    left
}

// ------------------------------------------------------------------ save backups

const KEEP_BACKUPS: usize = 10;
/// Files bigger than this are never saves or settings (a crash dump, a cache): left out.
const BACKUP_FILE_LIMIT: u64 = 256 << 20;
/// The writer builds the zip in memory: a backup over this is refused.
const BACKUP_TOTAL_LIMIT: u64 = 1 << 30;

pub fn backup_dir(pkg: &Package) -> PathBuf {
    pkg.backups_dir()
}

/// Whether a file under data\ goes into a backup: not in a `temp` folder, not a crash dump, not
/// over the file limit.
pub fn in_backup(rel: &str, len: u64) -> bool {
    let parts: Vec<&str> = rel.split(['\\', '/']).collect();
    if parts.iter().rev().skip(1).any(|d| d.eq_ignore_ascii_case("temp")) {
        return false;
    }
    if rel.to_ascii_lowercase().ends_with(".dmp") {
        return false;
    }
    len <= BACKUP_FILE_LIMIT
}

/// The save backups (`saves-<time>.zip`), newest first.
pub fn backups(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut v: Vec<(PathBuf, u64)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.starts_with("saves-") && n.ends_with(".zip")
        })
        .map(|e| (e.path(), e.metadata().map_or(0, |m| m.len())))
        .collect();
    v.sort_by(|a, b| b.0.file_name().cmp(&a.0.file_name()));
    v
}

fn free_space(dir: &Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let w = super::wide0(&dir.to_string_lossy());
    let mut free = 0u64;
    // SAFETY: a terminated path and one out value.
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

/// Zips the saves and settings in data\ into `<backups>\saves-<time>.zip` and keeps the newest
/// ten (temp\, crash dumps and huge files are left out). The zip, or None when there is nothing
/// to back up. The data is read only; nothing in it changes.
pub fn backup_saves(pkg: &Package) -> Result<Option<PathBuf>, String> {
    let (data, dir) = (&pkg.data, pkg.backups_dir());
    if !data.is_dir() {
        return Ok(None);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if old.file_name().to_string_lossy().ends_with(".zip.part") {
            let _ = std::fs::remove_file(old.path());
        }
    }
    let files: Vec<(PathBuf, String, u64)> = walkdir::WalkDir::new(data)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            let rel = e.path().strip_prefix(data).ok()?.to_string_lossy().replace('\\', "/");
            let len = e.metadata().ok()?.len();
            in_backup(&rel, len).then(|| (e.path().to_owned(), rel, len))
        })
        .collect();
    if files.is_empty() {
        return Ok(None);
    }
    let total: u64 = files.iter().map(|f| f.2).sum();
    if total > BACKUP_TOTAL_LIMIT {
        return Err(format!("The data is {}: more than a backup holds here ({}).", size(total), size(BACKUP_TOTAL_LIMIT)));
    }
    if let Some(free) = free_space(&dir) && free < total + (512 << 20) {
        return Err(format!("The disk has {} free, and the backup needs about {}.", size(free), size(total)));
    }
    let mut w = Writer::new();
    for (path, rel, _) in &files {
        match std::fs::read(path) {
            Ok(b) => w.add(rel, &b),
            Err(_) if !path.exists() => {} // gone since it was listed
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    let zip = dir.join(format!("saves-{}.zip", crate::history::utc(std::time::SystemTime::now()).replace([':', 'Z'], "").replace('T', "-")));
    w.finish(&zip)?;
    for (old, _) in backups(&dir).into_iter().skip(KEEP_BACKUPS) {
        let _ = std::fs::remove_file(old);
    }
    Ok(Some(zip))
}

// ------------------------------------------------------------------ the bug report

/// What someone helping with a problem needs, sized to fit one chat message (2000 characters): the
/// versions, the card and driver, the settings, the mods and the end of play.log.
pub fn bug_report(pkg: &Package, scan: Option<&Scan>, console: &str, frame_rate: &str, budget: &str, intro: bool, last_exit: Option<i64>) -> String {
    let mut head = String::new();
    head.push_str(&format!("Mangrove {}, Windows {}\n", crate::summary::build_stamp(), windows_version()));
    let card = scan.and_then(|s| s.card.as_ref()).map_or_else(|| "unknown".to_owned(), |g| format!("{}{}", g.name, g.driver_text().map(|d| format!(", driver {d}")).unwrap_or_default()));
    head.push_str(&format!("GPU: {card}\n"));
    head.push_str(&format!("Settings: {console}, {frame_rate} fps, stream budget {budget}{}\n", if intro { ", intro" } else { "" }));
    head.push_str(&format!("Game folder: {}\n", if pkg.game_folder_ok() { "set, game_scarlett_master.exe found" } else { "not set or no game_scarlett_master.exe" }));
    if let Some(e) = last_exit {
        head.push_str(&format!("Last exit code: {e}\n"));
    }
    head.push_str(&super::mods::summary_line(pkg));
    let tail: Vec<String> = pkg
        .log_file()
        .map(|f| std::fs::read(&f).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default())
        .map(|t| {
            let all: Vec<&str> = t.lines().collect();
            all[all.len().saturating_sub(60)..].iter().map(|s| (*s).to_owned()).collect()
        })
        .unwrap_or_default();
    compose_report(&head, &tail)
}

/// The report: the head, then as many of the log's last lines as fit in 1900 characters.
pub fn compose_report(head: &str, tail: &[String]) -> String {
    const LIMIT: usize = 1900;
    let compose = |lines: &[String]| {
        let body = if tail.is_empty() { "No play.log yet.\n".to_owned() } else { format!("--- end of mangrove-logs\\play.log ---\n{}\n", lines.join("\n")) };
        format!("```\n{head}{body}```")
    };
    let mut skip = 0;
    let mut text = compose(tail);
    while text.chars().count() > LIMIT && skip < tail.len() {
        skip += 1;
        text = compose(&tail[skip..]);
    }
    if text.chars().count() > LIMIT {
        text = text.chars().take(LIMIT - 4).collect::<String>() + "\n```";
    }
    text
}

/// "10 (build 26100)", from the registry.
pub fn windows_version() -> String {
    let key = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let get = |n: &str| super::hardware::reg::get_machine(key, n);
    match (get("ProductName"), get("CurrentBuildNumber")) {
        (Some(p), Some(b)) => format!("{p} (build {b})"),
        (Some(p), None) => p,
        _ => "unknown".to_owned(),
    }
}

// ------------------------------------------------------------------ shortcuts and the icon

/// An .ico file holding one PNG (Windows Vista and later read a PNG inside an icon), from the
/// PNG's bytes; None when they are no PNG or larger than 256 pixels.
pub fn ico_from_png(png: &[u8]) -> Option<Vec<u8>> {
    if png.len() < 24 || png[..8] != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return None;
    }
    let (w, h) = (u32::from_be_bytes(png[16..20].try_into().ok()?), u32::from_be_bytes(png[20..24].try_into().ok()?));
    if w == 0 || h == 0 || w > 256 || h > 256 {
        return None;
    }
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0, 1, 0]); // ICONDIR: one image
    out.extend_from_slice(&[(w % 256) as u8, (h % 256) as u8, 0, 0, 1, 0, 32, 0]); // width, height, colours, reserved, planes, bits
    out.extend_from_slice(&(png.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(png);
    Some(out)
}

/// The desktop folder.
pub fn desktop() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the returned string is copied and freed.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Makes (or remakes) a shortcut file: `link` pointing at `target` with `args`.
pub fn create_shortcut(link: &Path, target: &Path, args: &str, icon: Option<&Path>, description: &str) -> Result<(), String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};
    // SAFETY: COM on this thread; the interfaces are released when they drop.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        l.SetPath(&HSTRING::from(target.as_os_str())).map_err(|e| e.to_string())?;
        l.SetArguments(&HSTRING::from(args)).map_err(|e| e.to_string())?;
        if let Some(d) = target.parent() {
            l.SetWorkingDirectory(&HSTRING::from(d.as_os_str())).map_err(|e| e.to_string())?;
        }
        l.SetIconLocation(&HSTRING::from(icon.unwrap_or(target).as_os_str()), 0).map_err(|e| e.to_string())?;
        l.SetDescription(&HSTRING::from(description)).map_err(|e| e.to_string())?;
        let f: IPersistFile = l.cast().map_err(|e| e.to_string())?;
        f.Save(&HSTRING::from(link.as_os_str()), true).map_err(|e| e.to_string())
    }
}

/// Makes (or remakes) "Mangrove.lnk" on the desktop, pointing at this program.
pub fn create_shortcut_on_desktop(exe: &Path) -> Result<PathBuf, String> {
    let link = desktop().ok_or("no desktop folder")?.join("Mangrove.lnk");
    create_shortcut(&link, exe, "", None, "Mangrove")?;
    Ok(link)
}

/// Makes (or remakes) "Grand Theft Auto VI.lnk" on the desktop: this program with `--play`, so the
/// game starts through it (play time, Discord), with `icon` when given.
pub fn create_game_shortcut(exe: &Path, icon: Option<&Path>) -> Result<PathBuf, String> {
    let link = desktop().ok_or("no desktop folder")?.join("Grand Theft Auto VI.lnk");
    create_shortcut(&link, exe, PLAY_ARG, icon, "Grand Theft Auto VI, started through Mangrove")?;
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn notes_lose_their_marks() {
        let md = "# Build 35\n\n<!-- hidden -->\n- **Fixes** [the thing](https://x.y/z) ![pic](a.png)\n* `code` more\nplain";
        assert_eq!(plain_notes(md, 9, 650).unwrap(), "Build 35\n\u{b7}  Fixes the thing\n\u{b7}  code more\nplain");
        assert_eq!(plain_notes("  \n", 9, 650), None);
        assert!(plain_notes("a\nb\nc\nd", 2, 650).unwrap().ends_with('\u{2026}'));
    }

    #[test]
    fn sizes_and_times_read_as_words() {
        assert_eq!(size(0), "nothing");
        assert_eq!(size(100), "1 KB");
        assert_eq!(size(5 << 20), "5 MB");
        assert_eq!(size(3 << 29), "1.5 GB");
        assert_eq!(duration(Duration::from_secs(7500)), "2 h 5 min");
        assert_eq!(duration(Duration::from_secs(10)), "1 min");
    }

    #[test]
    fn a_backup_leaves_out_temp_dumps_and_keeps_ten() {
        assert!(in_backup("7952987A/saves/a/v1/0", 10));
        assert!(!in_backup("7952987A/temp/x", 10));
        assert!(!in_backup("crash.dmp", 10));
        assert!(!in_backup("big", BACKUP_FILE_LIMIT + 1));
        let root = temp("extras-backup");
        let data = root.join("appdata").join("data");
        std::fs::create_dir_all(data.join("T").join("saves")).unwrap();
        std::fs::create_dir_all(data.join("T").join("temp")).unwrap();
        std::fs::write(data.join("T").join("saves").join("f"), b"save").unwrap();
        std::fs::write(data.join("T").join("temp").join("t"), b"temp").unwrap();
        let pkg = Package::with(&root, None, &data);
        let bdir = pkg.backups_dir();
        std::fs::create_dir_all(&bdir).unwrap();
        for i in 0..12 {
            std::fs::write(bdir.join(format!("saves-2026-01-{:02}-000000.zip", i + 1)), b"x").unwrap();
        }
        let zip = backup_saves(&pkg).unwrap().unwrap();
        let a = crate::play::launcher::zip::Archive::open(&zip).unwrap();
        let names: Vec<&str> = a.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["T/saves/f"]);
        assert_eq!(backups(&bdir).len(), KEEP_BACKUPS);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_report_fits_one_message() {
        let tail: Vec<String> = (0..60).map(|i| format!("line {i} {}", "x".repeat(60))).collect();
        let r = compose_report("head\n", &tail);
        assert!(r.chars().count() <= 1900 && r.starts_with("```\nhead") && r.ends_with("```"));
        assert!(r.contains("line 59"), "the end of the log is kept");
        assert!(compose_report("h\n", &[]).contains("No play.log yet."));
    }

    #[test]
    fn an_icon_holds_the_png() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&64u32.to_be_bytes());
        png.extend_from_slice(&64u32.to_be_bytes());
        let ico = ico_from_png(&png).unwrap();
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!((ico[6], ico[7]), (64, 64));
        assert!(ico_from_png(b"nope").is_none());
    }
}
