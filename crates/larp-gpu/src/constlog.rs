//! Diagnostics (`LARP_CONST_STATS=<file>`): which values the constants of the title's programs take.
//!
//! At a program's bind (one frame in `LARP_CONST_EVERY`, 8 unless set) the bytes of every constant view
//! and raw buffer view its tables name are read in title memory, the first [`MOST`] of each. A dword of a
//! program's view keeps the values seen, up to [`KEPT`]; one with a single value for a whole session is a
//! candidate for a form of the program made for that value (`LARP_SHADER_CONSTANT_OF`). The file is
//! written anew every 20 s, a row a view: program, root parameter, dword of the view in its table, kind
//! (`c` or `b`; `n`: not readable then), binds read, then `byte:value=binds/value=binds...` of every dword not always zero; one
//! that took more values ends in `+`. A `u` row names the program's user-data words: `index=slot.dword`.
//!
//! The bytes are those at the recording, not at the run; what the title writes later is not seen.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Bytes read of a view at most, and values kept of a dword.
const MOST: usize = 4096;
const KEPT: usize = 5;

struct Seen {
    binds: u64,
    /// Values of each dword with their binds, and whether there were more.
    values: Vec<(Vec<(u32, u32)>, bool)>,
}

struct Stats {
    views: HashMap<(String, u8, u32, char), Seen>,
    users: HashMap<String, String>,
    written: Instant,
}

static STATS: Mutex<Option<Stats>> = Mutex::new(None);

fn file() -> Option<&'static std::path::Path> {
    static FILE: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| std::env::var_os("LARP_CONST_STATS").filter(|v| !v.is_empty()).map(Into::into)).as_deref()
}

/// Whether this frame's binds are read.
pub(crate) fn on() -> bool {
    static EVERY: OnceLock<u64> = OnceLock::new();
    file().is_some()
        && crate::frame::current().is_multiple_of(
            *EVERY.get_or_init(|| std::env::var("LARP_CONST_EVERY").ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n > 0).unwrap_or(8)),
        )
}

/// Copies `len` bytes of title memory at `address` to `to`, if they can be read in place now.
fn copy(to: &mut Vec<u8>, address: u64, len: usize) -> bool {
    let Some(_held) = crate::watch::title_memory_reading_now(address as usize, len) else {
        return false;
    };
    if !crate::titleviews::shown(address as usize, len) {
        return false;
    }
    to.reserve(len);
    // SAFETY: `len` bytes of room were reserved; the reading holds the mapping still and every byte of it
    // is mapped. (A copy, not a slice: the title may write the bytes.)
    unsafe {
        std::ptr::copy_nonoverlapping(address as *const u8, to.as_mut_ptr().add(to.len()), len);
        to.set_len(to.len() + len);
    }
    true
}

/// A bind of the program `hash`: its user-data words (`index=slot.dword`), and its views (root parameter,
/// dword in the table, whether a constant view, address, size).
pub(crate) fn bind(hash: &str, users: impl FnOnce() -> String, views: impl Iterator<Item = (u8, u32, bool, u64, u32)>) {
    let mut guard = STATS.lock().unwrap_or_else(|e| e.into_inner());
    let stats = guard.get_or_insert_with(|| Stats { views: HashMap::new(), users: HashMap::new(), written: Instant::now() });
    if !stats.users.contains_key(hash) {
        stats.users.insert(hash.to_owned(), users());
    }
    let mut bytes = Vec::new();
    for (slot, dword, constant, address, size) in views {
        let len = (size as usize).min(MOST) & !3;
        if len == 0 || !address.is_multiple_of(4) {
            continue;
        }
        bytes.clear();
        if !copy(&mut bytes, address, len) {
            stats.views.entry((hash.to_owned(), slot, dword, 'n')).or_insert_with(|| Seen { binds: 0, values: Vec::new() }).binds += 1;
            continue;
        }
        let seen = stats
            .views
            .entry((hash.to_owned(), slot, dword, if constant { 'c' } else { 'b' }))
            .or_insert_with(|| Seen { binds: 0, values: Vec::new() });
        seen.binds += 1;
        if seen.values.len() < len / 4 {
            seen.values.resize(len / 4, (Vec::new(), false));
        }
        for (chunk, (values, more)) in bytes.chunks_exact(4).zip(&mut seen.values) {
            let v = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if let Some(k) = values.iter_mut().find(|k| k.0 == v) {
                k.1 += 1;
            } else if values.len() < KEPT {
                values.push((v, 1));
            } else {
                *more = true;
            }
        }
    }
    if stats.written.elapsed() >= Duration::from_secs(20) {
        stats.written = Instant::now();
        write(stats);
    }
}

fn write(stats: &Stats) {
    let mut out = String::new();
    for (hash, users) in &stats.users {
        let _ = writeln!(out, "u\t{hash}\t{users}");
    }
    for ((hash, slot, dword, kind), seen) in &stats.views {
        let _ = write!(out, "{kind}\t{hash}\t{slot}\t{dword}\t{}\t{}\t", seen.binds, seen.values.len() * 4);
        for (i, (values, more)) in seen.values.iter().enumerate() {
            if !*more && matches!(values[..], [(0, _)]) {
                continue;
            }
            let _ = write!(out, "{}:", i * 4);
            for (n, (v, binds)) in values.iter().enumerate() {
                let _ = write!(out, "{}{v:x}={binds}", if n == 0 { "" } else { "/" });
            }
            out.push_str(if *more { "+ " } else { " " });
        }
        out.push('\n');
    }
    if let Some(path) = file()
        && let Err(e) = std::fs::write(path, out)
    {
        tracing::warn!(%e, "LARP_CONST_STATS: not written");
    }
}
