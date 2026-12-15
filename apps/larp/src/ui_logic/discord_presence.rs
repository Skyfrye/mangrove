// Ported from Ignition's DiscordPresence.cs, (c) 2026 zro, MIT License
//! DiscordPresence.cs: Discord Rich Presence, "In the launcher" or what is being played and for how
//! long, on the user's Discord profile. Spoken over Discord's local IPC pipe
//! (`\\.\pipe\discord-ipc-N`) with its JSON frames, so no library is needed. Nothing is sent anywhere
//! but to the Discord app on this PC. OFF BY DEFAULT: a page makes a [`DiscordPresence`] only while
//! its switch is on, and it needs an application id (made at discord.com/developers): Ignition's own
//! id is not reused here, so with no id nothing is sent at all ([`has_app_id`]).

use std::fs::File;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::System::Pipes::PeekNamedPipe;

/// The picture shown with the presence: an art asset of this name uploaded to the Discord
/// application (Rich Presence, Art Assets). Without one Discord shows the application's icon.
const LARGE_IMAGE: &str = "logo";
/// There is no default application id: the player gives their own.
pub const DEFAULT_APP_ID: &str = "";

/// Whether an application id looks like one (a Discord snowflake, 15 or more characters).
pub fn has_app_id(app_id: &str) -> bool {
    let t = app_id.trim();
    t.len() >= 15 && t.bytes().all(|b| b.is_ascii_digit())
}

fn cut(s: &str) -> String {
    s.chars().take(120).collect()
}

/// A JSON string literal.
pub fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The activity JSON: the details line, an optional state line, and a start time (Discord counts
/// the time since then).
pub fn activity_json(details: &str, state: Option<&str>, started: Option<SystemTime>) -> String {
    let mut s = String::from("{");
    s.push_str(&format!("\"details\":{},", json_str(&cut(details))));
    if let Some(st) = state.filter(|s| !s.is_empty()) {
        s.push_str(&format!("\"state\":{},", json_str(&cut(st))));
    }
    if let Some(t) = started {
        let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        s.push_str(&format!("\"timestamps\":{{\"start\":{secs}}},"));
    }
    s.push_str(&format!("\"assets\":{{\"large_image\":{},\"large_text\":{}}}}}", json_str(LARGE_IMAGE), json_str("Mangrove")));
    s
}

/// One IPC frame: the opcode (0 handshake, 1 frame, 2 close), the length, the JSON.
pub fn frame(op: u32, json: &str) -> Vec<u8> {
    let body = json.as_bytes();
    let mut f = Vec::with_capacity(8 + body.len());
    f.extend_from_slice(&op.to_le_bytes());
    f.extend_from_slice(&(body.len() as u32).to_le_bytes());
    f.extend_from_slice(body);
    f
}

/// The command that sets (or, with None, clears) the activity.
pub fn set_activity(pid: u32, activity: Option<&str>, nonce: &str) -> String {
    let args = match activity {
        Some(a) => format!("{{\"pid\":{pid},\"activity\":{a}}}"),
        None => format!("{{\"pid\":{pid}}}"),
    };
    format!("{{\"cmd\":\"SET_ACTIVITY\",\"args\":{args},\"nonce\":{}}}", json_str(nonce))
}

#[derive(Default)]
struct Inner {
    pipe: Option<File>,
    /// The activity JSON to show, or None to clear.
    wanted: Option<String>,
    /// The last wish tried (sent or not: a Discord that is not running is not asked again until the next wish).
    attempted: Option<Option<String>>,
    busy: bool,
    nonce: u64,
}

pub struct DiscordPresence {
    app_id: String,
    inner: Arc<Mutex<Inner>>,
}

impl DiscordPresence {
    pub fn new(app_id: &str) -> DiscordPresence {
        DiscordPresence { app_id: app_id.trim().to_owned(), inner: Arc::new(Mutex::new(Inner::default())) }
    }

    /// Shows an activity; `started` makes Discord count the time since then.
    pub fn set(&self, details: &str, state: Option<&str>, started: Option<SystemTime>) {
        self.wish(Some(activity_json(details, state, started)));
    }

    pub fn clear(&self) {
        self.wish(None);
    }

    /// Sends the current activity again at the next `set`, even when it has not changed.
    pub fn resend(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.attempted = None;
        }
    }

    fn wish(&self, w: Option<String>) {
        if !has_app_id(&self.app_id) {
            return;
        }
        {
            let Ok(mut g) = self.inner.lock() else { return };
            g.wanted = w;
            if g.busy {
                return;
            }
            g.busy = true;
        }
        let (inner, app) = (Arc::clone(&self.inner), self.app_id.clone());
        std::thread::spawn(move || worker(&inner, &app));
    }
}

impl Drop for DiscordPresence {
    /// The presence goes away with the pipe; clearing first makes it go at once.
    fn drop(&mut self) {
        let pipe = self.inner.lock().ok().and_then(|mut g| g.pipe.take());
        if pipe.is_some() {
            let mut p = pipe;
            let _ = send(&mut p, &self.app_id, None, 0);
        }
    }
}

fn worker(inner: &Mutex<Inner>, app: &str) {
    loop {
        // The wish and the pipe are taken under the lock; the slow part (the pipe's replies) is not.
        let (now, mut pipe, nonce) = {
            let Ok(mut g) = inner.lock() else { return };
            let now = g.wanted.clone();
            if g.attempted.as_ref() == Some(&now) {
                g.busy = false;
                return;
            }
            g.nonce += 1;
            (now, g.pipe.take(), g.nonce)
        };
        let _ = send(&mut pipe, app, now.as_deref(), nonce);
        let Ok(mut g) = inner.lock() else { return };
        g.pipe = pipe;
        g.attempted = Some(now);
    }
}

fn send(pipe: &mut Option<File>, app: &str, activity: Option<&str>, n: u64) -> Result<(), String> {
    let r = (|| -> Result<(), String> {
        if pipe.is_none() {
            *pipe = connect(app);
        }
        let p = pipe.as_mut().ok_or("Discord is not running")?;
        let nonce = format!("{:x}-{n}", SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        p.write_all(&frame(1, &set_activity(std::process::id(), activity, &nonce))).map_err(|e| e.to_string())?;
        read_frame(p)
    })();
    if r.is_err() {
        *pipe = None;
    }
    r
}

fn connect(app: &str) -> Option<File> {
    for i in 0..10 {
        let Ok(mut p) = std::fs::OpenOptions::new().read(true).write(true).open(format!("\\\\.\\pipe\\discord-ipc-{i}")) else { continue };
        let hello = format!("{{\"v\":1,\"client_id\":{}}}", json_str(app));
        if p.write_all(&frame(0, &hello)).is_ok() && read_frame(&mut p).is_ok() {
            return Some(p);
        }
    }
    None
}

/// Waits up to 2 s for bytes to be there to read.
fn wait_readable(p: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(2) {
        let mut avail = 0u32;
        // SAFETY: the pipe's handle, one out value.
        let ok = unsafe { PeekNamedPipe(p.as_raw_handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) };
        if ok == 0 {
            return false;
        }
        if avail > 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn read_exact_wait(p: &mut File, buf: &mut [u8]) -> Result<(), String> {
    let mut got = 0;
    while got < buf.len() {
        if !wait_readable(p) {
            return Err("no reply".to_owned());
        }
        let n = p.read(&mut buf[got..]).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("no reply".to_owned());
        }
        got += n;
    }
    Ok(())
}

/// Reads one reply frame (2 s at most); a close frame ends the connection.
fn read_frame(p: &mut File) -> Result<(), String> {
    let mut head = [0u8; 8];
    read_exact_wait(p, &mut head)?;
    let op = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if len > 1 << 20 {
        return Err("bad frame".to_owned());
    }
    let mut body = vec![0u8; len];
    read_exact_wait(p, &mut body)?;
    if op == 2 { Err("closed by Discord".to_owned()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_json_are_what_discord_reads() {
        let f = frame(1, "{\"a\":1}");
        assert_eq!(&f[..4], &1u32.to_le_bytes());
        assert_eq!(&f[4..8], &7u32.to_le_bytes());
        assert_eq!(&f[8..], b"{\"a\":1}");
        assert_eq!(json_str("a\"b\\c\n\t\u{1}"), "\"a\\\"b\\\\c\\n\\t\\u0001\"");
        let a = activity_json("Playing", Some("Series X"), Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)));
        assert!(a.starts_with("{\"details\":\"Playing\",\"state\":\"Series X\",\"timestamps\":{\"start\":1700000000},\"assets\":{"));
        assert!(!activity_json("x", None, None).contains("timestamps"));
        assert_eq!(cut(&"é".repeat(200)).chars().count(), 120);
        let c = set_activity(7, Some("{}"), "n1");
        assert_eq!(c, "{\"cmd\":\"SET_ACTIVITY\",\"args\":{\"pid\":7,\"activity\":{}},\"nonce\":\"n1\"}");
        assert_eq!(set_activity(7, None, "n"), "{\"cmd\":\"SET_ACTIVITY\",\"args\":{\"pid\":7},\"nonce\":\"n\"}");
    }

    #[test]
    fn nothing_is_sent_without_an_application_id() {
        assert!(!has_app_id("") && !has_app_id("123") && !has_app_id("12345678901234x") && has_app_id("123456789012345"));
        // With no id a wish does nothing: no thread, no pipe.
        let d = DiscordPresence::new(DEFAULT_APP_ID);
        d.set("x", None, None);
        assert!(!d.inner.lock().unwrap().busy);
    }
}
