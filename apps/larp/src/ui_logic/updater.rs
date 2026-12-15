// Ported from Ignition's Updater.cs, (c) 2026 zro, MIT License
//! Updater.cs: the update flow, for Mangrove only. Ignition replaced the launcher's own files from
//! a zip (and larp's `bin\` as a whole, with forks and patches). Mangrove never replaces itself:
//! [`check`] looks at the releases of `Skyfrye/mangrove` (over HTTPS, the list kept for an hour)
//! and offers a build newer than the one that runs, with its notes; only when the player clicks
//! does [`install`] download the zip into the library and unpack it as a build of its own beside
//! the others. Choosing it is the Builds page's (`fork_launch::choose`); the running program and
//! every other build stay as they were. Nothing is checked at start unless the page calls it.
//!
//! Not ported: package merging (update-only zips, runtime libraries, forks' BUILD.txt lines,
//! replacing `bin\`): there is one program, and each build is a folder of its own.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use super::{Package, github, setup};

/// A newer build on offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub release: github::Release,
    pub build: u32,
    /// The notes as plain text, a few lines.
    pub notes: Option<String>,
    pub size: u64,
}

/// The build number of the program that runs (0 when it has none).
pub fn running_build() -> u32 {
    crate::history::split_stamp(&crate::summary::build_stamp()).0.parse().unwrap_or(0)
}

/// The newest release newer than `current` (a prerelease only when `prereleases`), from a list.
pub fn newer_in(list: &[github::Release], current: u32, prereleases: bool) -> Option<Update> {
    list.iter()
        .filter(|r| (prereleases || !r.prerelease) && r.zip().is_some())
        .filter_map(|r| r.build().filter(|&b| b > current).map(|b| (b, r)))
        .max_by_key(|(b, _)| *b)
        .map(|(build, r)| Update { release: r.clone(), build, notes: super::extras::plain_notes(&r.body, 9, 650), size: r.zip().map_or(0, |a| a.size) })
}

/// Looks for a build newer than the running one. Asks GitHub only when the saved list is over an
/// hour old (or `force`).
pub fn check(prereleases: bool, force: bool) -> Result<Option<Update>, String> {
    Ok(newer_in(&github::releases(force)?, running_build(), prereleases))
}

/// Downloads the update's zip and unpacks it into the library as a build; the new folder. Called
/// on the player's click; the running program is not touched.
pub fn install(pkg: &Package, u: &Update, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<PathBuf, String> {
    setup::install_release(pkg, &u.release, progress, cancel)
}

/// The text of a version with missing parts as 0: `4.0` is `4.0.0` (Updater.Compare).
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |s: &str| -> Vec<u64> { s.split('.').map(|p| p.trim().parse().unwrap_or(0)).collect() };
    let (mut x, mut y) = (parts(a), parts(b));
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    x.cmp(&y)
}

/// A name with its version at the end, as zips and folders are named: `mangrove-1.2.3` is
/// (`mangrove`, `1.2.3`), `my-build` is (`my-build`, None) (Updater.NameAndVersion).
pub fn name_and_version(text: &str) -> (Option<String>, Option<String>) {
    let t = text.trim().trim_end_matches(".zip");
    let split = t.char_indices().rev().take_while(|(_, c)| c.is_ascii_digit() || *c == '.').last().map(|(i, _)| i);
    let (name, ver) = match split {
        Some(i) if t[i..].chars().any(|c| c.is_ascii_digit()) => (t[..i].trim_end_matches(['-', '_', ' ', 'v', 'V']), Some(t[i..].trim_matches('.').to_owned())),
        _ => (t, None),
    };
    let name = (!name.chars().all(|c| !c.is_alphabetic())).then(|| name.to_owned());
    (name, ver)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::github::{Asset, Release};

    fn rel(tag: &str, pre: bool, zip: bool) -> Release {
        Release {
            tag: tag.to_owned(),
            name: tag.to_owned(),
            body: "- **Fixes** [x](http://y)".to_owned(),
            published: String::new(),
            prerelease: pre,
            html_url: String::new(),
            assets: if zip { vec![Asset { name: format!("mangrove-{tag}.zip"), size: 10, url: format!("https://github.com/Skyfrye/mangrove/releases/download/{tag}/mangrove-{tag}.zip") }] } else { Vec::new() },
        }
    }

    #[test]
    fn only_a_newer_build_with_a_zip_is_offered() {
        let list = vec![rel("build40", true, true), rel("build36", false, true), rel("build35", false, true), rel("build37", false, false)];
        let u = newer_in(&list, 34, false).unwrap();
        assert_eq!(u.build, 36, "a prerelease and a release without a zip are passed over");
        assert_eq!(newer_in(&list, 34, true).unwrap().build, 40);
        assert!(newer_in(&list, 36, false).is_none());
        assert_eq!(u.notes.as_deref(), Some("\u{b7}  Fixes x"));
    }

    #[test]
    fn versions_compare_with_missing_parts_as_zero() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("4.0", "4.0.0"), Equal);
        assert_eq!(compare_versions("4.0.1", "4.0"), Greater);
        assert_eq!(compare_versions("1.9", "1.10"), Less);
        assert_eq!(name_and_version("mangrove-1.2.3.zip"), (Some("mangrove".into()), Some("1.2.3".into())));
        assert_eq!(name_and_version("my build"), (Some("my build".into()), None));
    }
}
