//! A settings file as its lines: settings.ini (`[picture]` and `[untested]` sections, as
//! `larp_hle::settings` writes it) and options.ini (no sections), read and written so that a change
//! replaces its one line and everything else stays: comments, blank lines, keys this program does
//! not know, the file's line ends. Also `switches`, options.ini's list of `LARP_NAME=value`.

use std::path::{Path, PathBuf};

/// `bytes` as text: UTF-16 by its byte order mark, else UTF-8.
pub fn decode(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], le: bool| {
        String::from_utf16_lossy(
            &rest.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect::<Vec<_>>(),
        )
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, true),
        [0xfe, 0xff, rest @ ..] => utf16(rest, false),
        _ => String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_owned(),
    }
}

/// The file's text for a change to it: empty when there is no file, an `Err` when there is one that cannot
/// be read (held by another program, no access), so the change does not write a file of one line over it.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    match std::fs::read(path) {
        Ok(b) => Ok(decode(&b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Writes `bytes` as `path` through a temporary file beside it that is renamed over it, so a file
/// is never left half written (a crash, a full disk). Where the rename is refused (the file held
/// open by another program without delete sharing), the file is written in place as before.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let name = path.file_name().map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(path, bytes)
        }
    }
}

/// A key's name and value in a line (`None`: a comment, a blank, a section header or no `=`). The
/// value ends at a `;` or `#` unless `whole`.
fn entry(line: &str, whole: bool) -> Option<(&str, &str)> {
    let t = line.trim().trim_start_matches('\u{feff}');
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (k, v) = t.split_once('=')?;
    let v = if whole { v } else { v.split([';', '#']).next().unwrap_or("") };
    Some((k.trim(), v.trim()))
}

fn section_of(line: &str) -> Option<&str> {
    let t = line.trim().trim_start_matches('\u{feff}');
    t.strip_prefix('[').and_then(|r| r.strip_suffix(']')).map(str::trim)
}

/// A file's lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ini {
    lines: Vec<String>,
    crlf: bool,
    pub path: Option<PathBuf>,
    /// The file is there but could not be read: `save` refuses rather than write the few lines known.
    unreadable: bool,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        Ini { lines: text.lines().map(str::to_owned).collect(), crlf: text.contains("\r\n"), path: None, unreadable: false }
    }

    /// The file; empty (and `exists` false by the caller's `path.is_file()`) when there is none.
    pub fn load(path: &Path) -> Ini {
        let read = read_text(path);
        let text = read.as_deref().unwrap_or_default().to_owned();
        let mut ini = Ini::parse(&text);
        ini.path = Some(path.to_owned());
        ini.unreadable = read.is_err();
        // A file made here has the platform's line ends.
        if text.is_empty() {
            ini.crlf = true;
        }
        ini
    }

    pub fn text(&self) -> String {
        let eol = if self.crlf { "\r\n" } else { "\n" };
        if self.lines.is_empty() { String::new() } else { self.lines.join(eol) + eol }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = self.path.as_ref().ok_or("no file")?;
        if self.unreadable {
            return Err(format!("{} could not be read, so it was not written over", path.display()));
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        write_atomic(path, self.text().as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The last value of `key` (any case), anywhere in the file. `whole`: the value runs to the
    /// end of the line (a folder's name may hold a `;`).
    pub fn get_with(&self, key: &str, whole: bool) -> Option<String> {
        self.lines.iter().rev().find_map(|l| entry(l, whole).filter(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.to_owned()))
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.get_with(key, false)
    }

    /// Every key and value, in file order.
    #[allow(dead_code)]
    pub fn entries(&self) -> Vec<(String, String)> {
        self.lines.iter().filter_map(|l| entry(l, false).map(|(k, v)| (k.to_owned(), v.to_owned()))).collect()
    }

    /// `key = value` in place of the key's last line; a key the file lacks goes at the end of
    /// `section` (made at the end of the file when missing; `None`: at the end of the file).
    pub fn set(&mut self, section: Option<&str>, key: &str, value: &str) {
        let line = format!("{key} = {value}");
        if let Some(i) = self.lines.iter().rposition(|l| entry(l, true).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key))) {
            self.lines[i] = line;
            return;
        }
        let Some(section) = section else {
            self.lines.push(line);
            return;
        };
        let Some(start) = self.lines.iter().position(|l| section_of(l).is_some_and(|s| s.eq_ignore_ascii_case(section))) else {
            if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
                self.lines.push(String::new());
            }
            self.lines.push(format!("[{section}]"));
            self.lines.push(line);
            return;
        };
        let end = self.lines[start + 1..].iter().position(|l| section_of(l).is_some()).map_or(self.lines.len(), |n| start + 1 + n);
        let after = (start + 1..end).rev().find(|&i| entry(&self.lines[i], true).is_some()).unwrap_or(start);
        self.lines.insert(after + 1, line);
    }
}

/// options.ini's `switches`: `LARP_NAME=value` separated by commas. A token that is not one is kept
/// as it was.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    tokens: Vec<String>,
}

impl Switches {
    pub fn parse(text: &str) -> Switches {
        Switches { tokens: text.split(',').map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect() }
    }

    fn split(t: &str) -> Option<(&str, &str)> {
        t.split_once('=').map(|(k, v)| (k.trim(), v.trim()))
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.tokens.iter().rev().find_map(|t| Self::split(t).filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
    }

    /// `name=value`, or the name left out when `value` is `None`.
    pub fn set(&mut self, name: &str, value: Option<&str>) {
        self.tokens.retain(|t| !Self::split(t).is_some_and(|(k, _)| k.eq_ignore_ascii_case(name)));
        if let Some(v) = value {
            self.tokens.push(format!("{name}={v}"));
        }
    }

    pub fn text(&self) -> String {
        self.tokens.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTINGS: &str = "; The layer's settings.\r\n\r\n[picture]\r\n; Frame rate. Values: default, 30.\r\nframe_rate = default ; the cap\r\nfuture_key = 7\r\n\r\n[untested]\r\n; Sun shadows.\r\ndirectional_shadow_quality = default\r\n";

    #[test]
    fn a_change_replaces_its_line_and_keeps_everything_else() {
        let mut ini = Ini::parse(SETTINGS);
        ini.set(Some("picture"), "frame_rate", "60");
        let text = ini.text();
        assert!(text.contains("\r\nframe_rate = 60\r\nfuture_key = 7\r\n"), "{text}");
        // Comments, blanks, the unknown key and the other section are as they were.
        assert!(text.starts_with("; The layer's settings.\r\n\r\n[picture]\r\n; Frame rate. Values: default, 30.\r\n"));
        assert!(text.ends_with("; Sun shadows.\r\ndirectional_shadow_quality = default\r\n"));
        assert_eq!(ini.get("future_key").as_deref(), Some("7"));
        // Nothing else moved: only the one line differs.
        let a: Vec<&str> = SETTINGS.lines().collect();
        let b = text.lines().collect::<Vec<_>>();
        assert_eq!(a.len(), b.len());
        assert_eq!(a.iter().zip(&b).filter(|(x, y)| x != y).count(), 1);
    }

    #[test]
    fn a_new_key_goes_to_the_end_of_its_section() {
        let mut ini = Ini::parse(SETTINGS);
        ini.set(Some("picture"), "upscaler", "dlss");
        let t = ini.text();
        assert!(t.contains("future_key = 7\r\nupscaler = dlss\r\n\r\n[untested]"), "{t}");
        // A missing section is made at the end, after a blank line.
        ini.set(Some("extra"), "x", "1");
        assert!(ini.text().ends_with("default\r\n\r\n[extra]\r\nx = 1\r\n"), "{}", ini.text());
        // A sectionless file takes a key at the end.
        let mut o = Ini::parse("; options\nconsole = ask\n");
        o.set(None, "light", "on");
        assert_eq!(o.text(), "; options\nconsole = ask\nlight = on\n");
    }

    #[test]
    fn values_end_at_a_comment_unless_whole() {
        let ini = Ini::parse("a = 1 ; one\ngame_dir = C:\\Games\\A;B\n; a = 9\n");
        assert_eq!(ini.get("a").as_deref(), Some("1"));
        assert_eq!(ini.get_with("game_dir", true).as_deref(), Some("C:\\Games\\A;B"));
        // A comment that mentions the key is not its line.
        let mut ini = ini;
        ini.set(None, "a", "2");
        assert_eq!(ini.text(), "a = 2\ngame_dir = C:\\Games\\A;B\n; a = 9\n");
    }

    #[test]
    fn a_file_with_utf16_and_a_bom_reads() {
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("[picture]\r\nreflex = on\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(Ini::parse(&decode(&utf16)).get("reflex").as_deref(), Some("on"));
        assert_eq!(Ini::parse(&decode(b"\xef\xbb\xbfa = 1\n")).get("a").as_deref(), Some("1"));
    }

    #[test]
    fn switches_keep_the_tokens_they_do_not_know() {
        let mut s = Switches::parse("LARP_SECTION_MB=2, odd token, LARP_FIRST_PERSON=0");
        assert_eq!(s.get("larp_first_person"), Some("0"));
        s.set("LARP_FIRST_PERSON", None);
        s.set("LARP_MONEY_MENU", Some("0"));
        assert_eq!(s.text(), "LARP_SECTION_MB=2, odd token, LARP_MONEY_MENU=0");
        assert_eq!(Switches::parse(&s.text()), s);
    }

    #[test]
    fn it_round_trips_through_a_file() {
        let dir = std::env::temp_dir().join(format!("mangrove-ini-test-{}", std::process::id()));
        let path = dir.join("settings.ini");
        let mut ini = Ini::load(&path);
        ini.set(Some("picture"), "frame_rate", "60");
        ini.save().unwrap();
        let mut again = Ini::load(&path);
        assert_eq!(again.get("frame_rate").as_deref(), Some("60"));
        again.set(Some("picture"), "frame_rate", "default");
        again.save().unwrap();
        assert_eq!(Ini::load(&path).text(), "[picture]\r\nframe_rate = default\r\n");
        let _ = std::fs::remove_dir_all(dir);
    }
}
