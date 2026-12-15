//! The launcher window's small Windows services: Explorer, file dialogs, the clipboard and a look
//! at which programs run.

use std::path::{Path, PathBuf};

fn wide0(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Opens a folder (made when missing) in Explorer.
pub fn open_folder(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    open_path(path);
}

/// Opens a file or folder with its program, or a web address with the browser.
pub fn open_path(path: &Path) {
    open_text(&path.to_string_lossy());
}

pub fn open_text(what: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (verb, file) = (wide0("open"), wide0(what));
    // SAFETY: terminated strings that live through the call; no window is the parent.
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
    }
}

/// The zip file the player picks to read.
pub fn pick_zip_to_open(title: &str) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH, FILEOPENDIALOGOPTIONS};
    use windows::core::{HSTRING, w};
    // SAFETY: COM on this thread, the dialog's own calls; the path is freed after it is copied.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(options.0 | FOS_FORCEFILESYSTEM.0)).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Zip files"), pszSpec: w!("*.zip") }]).ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Where the player wants a zip written.
pub fn pick_zip_to_save(title: &str, name: &str) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FileSaveDialog, IFileSaveDialog, SIGDN_FILESYSPATH, FILEOPENDIALOGOPTIONS};
    use windows::core::{HSTRING, w};
    // SAFETY: as in `pick_zip_to_open`.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(options.0 | FOS_FORCEFILESYSTEM.0)).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Zip files"), pszSpec: w!("*.zip") }]).ok()?;
        dialog.SetDefaultExtension(w!("zip")).ok()?;
        dialog.SetFileName(&HSTRING::from(name)).ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let n = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = n.to_string().ok();
        CoTaskMemFree(Some(n.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Puts `text` on the clipboard (Unicode text).
pub fn copy_text(hwnd: isize, text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    let data = wide0(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
    let bytes = data.len() * 2;
    // SAFETY: the clipboard is opened and closed here; the block is the system's, filled while
    // locked and handed over with `SetClipboardData` (freed here only when that fails).
    unsafe {
        if OpenClipboard(hwnd as _) == 0 {
            return false;
        }
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        let ok = if mem.is_null() {
            false
        } else {
            let p = GlobalLock(mem).cast::<u16>();
            if p.is_null() {
                GlobalFree(mem);
                false
            } else {
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                GlobalUnlock(mem);
                EmptyClipboard();
                if SetClipboardData(CF_UNICODETEXT, mem as _).is_null() {
                    GlobalFree(mem);
                    false
                } else {
                    true
                }
            }
        };
        CloseClipboard();
        ok
    }
}

/// Whether a program with this file name runs now (the game's own, so saves are not changed under it).
pub fn running(exe_name: &str) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    // SAFETY: a snapshot taken and closed here; the entry's size is set as the API asks.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap as isize == -1 || snap.is_null() {
            return false;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(exe_name) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
        found
    }
}
