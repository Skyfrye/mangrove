// Ported from Ignition's GitHub.cs, (c) 2026 zro, MIT License
//! GitHub.cs: the release list and the downloads, for one repository only, `Skyfrye/mangrove`,
//! over HTTPS only (the redirect to GitHub's file host too). `builds.rs` has the small list
//! the Builds page already used; this adds what Ignition's GitHub.cs had: the list kept for an
//! hour with its ETag (a repeat within the hour, or a 304, costs nothing), the rate-limit message,
//! the release notes, and a download with progress and a cancel that leaves no half file.
//!
//! No HTTP library is linked: the work is done by `curl.exe` from System32, as `builds.rs` does.
//! Not ported: GitHub.cs's lists of larp builds and flavours and `FindIgnition` (another
//! program's releases).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use crate::builds::{REPO, json, run_quiet, system_tool};

/// How long the cached list is used without asking GitHub.
pub const CACHE_SECONDS: u64 = 3600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub name: String,
    /// The release notes (markdown); [`crate::ui_logic::extras::plain_notes`] makes them text.
    pub body: String,
    /// `2026-12-11T01:33:05Z`.
    pub published: String,
    pub prerelease: bool,
    pub html_url: String,
    pub assets: Vec<Asset>,
}

fn release_url_prefix() -> String {
    format!("https://github.com/{REPO}/releases/download/")
}

fn plain(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

impl Release {
    /// The build number in the tag (`build34`).
    pub fn build(&self) -> Option<u32> {
        let d: String = self.tag.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
        d.parse().ok()
    }

    /// The release's zip.
    pub fn zip(&self) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
    }
}

/// Why an asset is not downloaded: its address is not a release file of the repository over
/// HTTPS, or its name or tag could name a place outside the folder it goes in. None: it is fine.
pub fn unusable(r: &Release, a: &Asset) -> Option<String> {
    let prefix = release_url_prefix();
    if !a.url.starts_with(&prefix) || a.url[prefix.len()..].contains("..") {
        return Some(format!("the file is not one of {REPO}'s release files: not downloaded"));
    }
    if !plain(&r.tag) || !plain(&a.name) {
        return Some("the release's name has characters a folder cannot take: not downloaded".to_owned());
    }
    None
}

/// The releases in GitHub's answer, newest first as it gives them (drafts left out).
pub fn parse_releases(body: &str) -> Result<Vec<Release>, String> {
    let v = json::parse(body)?;
    let list = v.as_array().ok_or_else(|| match v.get("message").and_then(json::Value::as_str) {
        Some(m) => rate_limit_text(m).unwrap_or_else(|| format!("GitHub says: {m}")),
        None => "GitHub's answer is not a list of releases".to_owned(),
    })?;
    let mut out = Vec::new();
    for r in list {
        if r.get("draft").and_then(json::Value::as_bool) == Some(true) {
            continue;
        }
        let s = |k: &str| r.get(k).and_then(json::Value::as_str).unwrap_or("").to_owned();
        let assets = r
            .get("assets")
            .and_then(json::Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|a| Asset {
                        name: a.get("name").and_then(json::Value::as_str).unwrap_or("").to_owned(),
                        size: a.get("size").and_then(json::Value::as_f64).unwrap_or(0.0) as u64,
                        url: a.get("browser_download_url").and_then(json::Value::as_str).unwrap_or("").to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.push(Release {
            tag: s("tag_name"),
            name: s("name"),
            body: s("body"),
            published: s("published_at"),
            prerelease: r.get("prerelease").and_then(json::Value::as_bool) == Some(true),
            html_url: s("html_url"),
            assets,
        });
    }
    Ok(out)
}

/// GitHub's message when the requests of this PC have run out, as a sentence; None for any other.
pub fn rate_limit_text(message: &str) -> Option<String> {
    message.to_ascii_lowercase().contains("rate limit").then(|| "GitHub has stopped answering this PC for a while (its limit on requests without a sign-in). Try again in an hour.".to_owned())
}

// ------------------------------------------------------------------ the list, kept an hour

fn cache_dir() -> PathBuf {
    super::home().join("cache")
}

fn age_seconds(path: &Path) -> Option<u64> {
    SystemTime::now().duration_since(std::fs::metadata(path).ok()?.modified().ok()?).ok().map(|d| d.as_secs())
}

/// The releases of the repository, newest first. The saved list is used when it is under an hour
/// old (unless `force`), and after that GitHub is asked with the saved ETag, so an unchanged list
/// costs a 304. When GitHub cannot be reached the saved list (of any age) is given, if there is
/// one. Needs `curl.exe`; a slow call belongs on a thread.
/// The release list as the last look at GitHub left it (the changelog, the update check), without asking
/// GitHub: the Rafa design's "What's new" card. Empty when no list was ever fetched.
pub fn cached_releases() -> Vec<Release> {
    std::fs::read_to_string(cache_dir().join("releases.json")).ok().and_then(|t| parse_releases(&t).ok()).unwrap_or_default()
}

pub fn releases(force: bool) -> Result<Vec<Release>, String> {
    releases_in(&cache_dir(), force, &fetch)
}

/// What a fetch gave: the status, the body and the ETag.
pub struct Fetched {
    pub status: u32,
    pub body: String,
    pub etag: Option<String>,
}

fn fetch(url: &str, etag: Option<&str>, dir: &Path) -> Result<Fetched, String> {
    let (head, body) = (dir.join("releases.head"), dir.join("releases.new"));
    let mut cmd = Command::new(system_tool("curl.exe"));
    cmd.args(["-sS", "-L", "--proto", "=https", "--proto-redir", "=https", "--max-time", "20", "--max-filesize", "16777216", "-H", "User-Agent: mangrove-launcher", "-H", "Accept: application/vnd.github+json"]);
    if let Some(e) = etag {
        cmd.args(["-H", &format!("If-None-Match: {e}")]);
    }
    cmd.arg("-D").arg(&head).arg("-o").arg(&body).args(["-w", "%{http_code}"]).arg(url);
    let code = run_quiet(&mut cmd)?;
    let headers = std::fs::read_to_string(&head).unwrap_or_default();
    let etag = headers.lines().rev().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("etag")).map(|(_, v)| v.trim().to_owned()));
    let text = std::fs::read_to_string(&body).unwrap_or_default();
    let _ = std::fs::remove_file(&head);
    let _ = std::fs::remove_file(&body);
    Ok(Fetched { status: code.trim().parse().unwrap_or(0), body: text, etag })
}

pub fn releases_in(dir: &Path, force: bool, get: &dyn Fn(&str, Option<&str>, &Path) -> Result<Fetched, String>) -> Result<Vec<Release>, String> {
    let (list, etag_file) = (dir.join("releases.json"), dir.join("releases.etag"));
    let saved = std::fs::read_to_string(&list).ok().and_then(|t| parse_releases(&t).ok());
    if !force && saved.is_some() && age_seconds(&list).is_some_and(|a| a < CACHE_SECONDS) {
        return Ok(saved.unwrap_or_default());
    }
    let _ = std::fs::create_dir_all(dir);
    let etag = saved.as_ref().and_then(|_| std::fs::read_to_string(&etag_file).ok()).map(|e| e.trim().to_owned()).filter(|e| !e.is_empty());
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=30");
    match get(&url, etag.as_deref(), dir) {
        Ok(f) if f.status == 304 && saved.is_some() => {
            // Unchanged: the saved list is fresh again.
            if let Ok(h) = std::fs::OpenOptions::new().write(true).open(&list) {
                let _ = h.set_modified(SystemTime::now());
            }
            Ok(saved.unwrap_or_default())
        }
        Ok(f) => match parse_releases(&f.body) {
            Ok(v) => {
                let _ = crate::play::launcher::ini::write_atomic(&list, f.body.as_bytes());
                let _ = crate::play::launcher::ini::write_atomic(&etag_file, f.etag.unwrap_or_default().as_bytes());
                Ok(v)
            }
            Err(e) => saved.ok_or(e),
        },
        Err(e) => saved.ok_or(e),
    }
}

// ------------------------------------------------------------------ the download

/// Downloads an asset to `<dir>\<name>` (through `<name>.part`, renamed when whole), calling
/// `progress(bytes so far, bytes in all)` about every 200 ms. `cancel` set ends it and removes the
/// part. HTTPS only; a transfer stalled under 1 KB/s for a minute ends.
pub fn download(r: &Release, a: &Asset, dir: &Path, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<PathBuf, String> {
    if let Some(why) = unusable(r, a) {
        return Err(why);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (done, part) = (dir.join(&a.name), dir.join(format!("{}.part", a.name)));
    curl_to_file(&a.url, &part, a.size, progress, cancel)?;
    let _ = std::fs::remove_file(&done);
    std::fs::rename(&part, &done).map_err(|e| format!("{}: {e}", done.display()))?;
    Ok(done)
}

/// Downloads `url` (HTTPS only, the redirect too) into the file `part`, calling
/// `progress(bytes so far, bytes in all)` about every 200 ms (`expected` 0: not known). `cancel`
/// set ends it and removes the part. A transfer stalled under 1 KB/s for a minute ends. When
/// `expected` is not 0 the size is checked.
pub fn curl_to_file(url: &str, part: &Path, expected: u64, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("only https addresses are downloaded".to_owned());
    }
    let _ = std::fs::remove_file(part);
    let mut child = Command::new(system_tool("curl.exe"))
        .args(["-sS", "-L", "--fail", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "30", "--speed-limit", "1024", "--speed-time", "60"])
        .args(["--max-time", "7200", "--max-filesize", "2147483648", "-H", "User-Agent: mangrove-launcher", "-o"])
        .arg(part)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags_no_window()
        .spawn()
        .map_err(|e| format!("curl.exe: {e}"))?;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(part);
            return Err("cancelled".to_owned());
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                progress(std::fs::metadata(part).map_or(0, |m| m.len()), expected);
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => {
                let _ = std::fs::remove_file(part);
                return Err(e.to_string());
            }
        }
    };
    if !status.success() {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut e, &mut err);
        }
        let _ = std::fs::remove_file(part);
        return Err(format!("the download failed: {}", err.trim()));
    }
    let got = std::fs::metadata(part).map_or(0, |m| m.len());
    if expected != 0 && got != expected {
        let _ = std::fs::remove_file(part);
        return Err(format!("the download is {got} bytes, {expected} were expected"));
    }
    progress(got, expected);
    Ok(())
}

/// The text of an https address (GitHub's raw files, reshade.me); `curl.exe`, 20 s at most.
pub fn get_text(url: &str) -> Result<String, String> {
    if !url.starts_with("https://") {
        return Err("only https addresses are read".to_owned());
    }
    run_quiet(Command::new(system_tool("curl.exe")).args(["-sS", "-L", "--fail", "--proto", "=https", "--proto-redir", "=https", "--max-time", "20", "--max-filesize", "16777216", "-H", "User-Agent: mangrove-launcher", url]))
}

/// `Command` with no console window.
trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

impl NoWindow for Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(0x0800_0000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    const BODY: &str = r#"[{"tag_name":"build34","name":"Build 34","body":"- fixes\n- more","published_at":"2026-12-11T01:33:05Z","prerelease":false,"draft":false,"html_url":"https://github.com/Skyfrye/mangrove/releases/tag/build34","assets":[{"name":"mangrove-build34.zip","size":1234,"browser_download_url":"https://github.com/Skyfrye/mangrove/releases/download/build34/mangrove-build34.zip"}]},{"tag_name":"draft","draft":true,"assets":[]}]"#;

    #[test]
    fn the_list_parses_and_drafts_are_left_out() {
        let v = parse_releases(BODY).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].build(), Some(34));
        assert_eq!(v[0].zip().unwrap().size, 1234);
        assert!(unusable(&v[0], v[0].zip().unwrap()).is_none());
        assert!(parse_releases(r#"{"message":"API rate limit exceeded for 1.2.3.4"}"#).unwrap_err().contains("stopped answering"));
    }

    #[test]
    fn urls_are_pinned_to_the_repository_over_https() {
        let v = parse_releases(BODY).unwrap();
        let r = &v[0];
        for url in [
            "http://github.com/Skyfrye/mangrove/releases/download/build34/x.zip",
            "https://github.com/Other/mangrove/releases/download/build34/x.zip",
            "https://evil.example/Skyfrye/mangrove/releases/download/build34/x.zip",
            "https://github.com/Skyfrye/mangrove/releases/download/../../x.zip",
        ] {
            let a = Asset { name: "x.zip".into(), size: 1, url: url.into() };
            assert!(unusable(r, &a).is_some(), "{url}");
        }
        let a = Asset { name: "..\\x.zip".into(), size: 1, url: format!("{}b/x.zip", release_url_prefix()) };
        assert!(unusable(r, &a).is_some());
    }

    #[test]
    fn the_list_is_kept_an_hour_and_an_etag_asks_for_a_304() {
        use std::cell::RefCell;
        let dir = temp("github-cache");
        let calls = RefCell::new(Vec::<Option<String>>::new());
        let get = |_: &str, etag: Option<&str>, _: &Path| -> Result<Fetched, String> {
            calls.borrow_mut().push(etag.map(str::to_owned));
            Ok(if etag.is_some() { Fetched { status: 304, body: String::new(), etag: None } } else { Fetched { status: 200, body: BODY.to_owned(), etag: Some("\"abc\"".to_owned()) } })
        };
        assert_eq!(releases_in(&dir, false, &get).unwrap().len(), 1);
        assert_eq!(releases_in(&dir, false, &get).unwrap().len(), 1);
        assert_eq!(calls.borrow().len(), 1, "the second call is the cache's");
        assert_eq!(releases_in(&dir, true, &get).unwrap().len(), 1);
        assert_eq!(calls.borrow().last().unwrap().as_deref(), Some("\"abc\""));
        // an unreachable GitHub gives the saved list
        let down = |_: &str, _: Option<&str>, _: &Path| -> Result<Fetched, String> { Err("offline".into()) };
        assert_eq!(releases_in(&dir, true, &down).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
