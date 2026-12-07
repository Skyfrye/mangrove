//! The PC key icons (`larp-pc-icons`): keyboard and mouse art in place of the title's Xbox
//! button art, and keys that do what the art shows.
//!
//! `larp pc-icons` makes them once from the player's own game (only read) into a folder of the
//! cache, and beside them the mouse and keyboard bindings with the icons' keys (made from the
//! player's `bindings.ini` at every call, so a change there carries over). `larp run` with
//! `LARP_PC_ICONS=<that folder>` has the title read the icons in place of its own ([`start`]);
//! the keys follow when `LARP_MNK_BINDINGS` names the folder's `bindings.ini`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use larp_pc_icons as icons;

/// `larp pc-icons`: the icons of the game in `game_dir` (default `LARP_GAME_DIR`) in `out`
/// (default `<cache>\pc-icons`) showing the keys of `bindings` (the player's file; without one,
/// larp's defaults), made unless they are there for this copy of the game and those keys already
/// (or `force`), and `out\bindings.ini` from that file with the icons' keys kept on their buttons.
/// Prints the two variables `larp run` takes. With `dump`, also every step's output into that
/// folder, for checks.
pub fn command(
    game_dir: Option<PathBuf>,
    out: Option<PathBuf>,
    bindings: Option<PathBuf>,
    force: bool,
    dump: Option<PathBuf>,
) -> Result<()> {
    let cfg = larp_core::Config::load()?;
    let game_dir = game_dir
        .or(cfg.game_dir.clone())
        .context("no game folder: pass --game-dir or set LARP_GAME_DIR")?;
    anyhow::ensure!(
        game_dir.join(icons::DATA_RPF).is_file(),
        "no {} in {}",
        icons::DATA_RPF,
        game_dir.display()
    );
    let out = out.unwrap_or_else(|| cfg.cache_dir.join("pc-icons"));
    // The icons hold the game's letter shapes and art: never inside the source tree.
    larp_core::ensure_outside_repo(&out)?;
    if let Some(dump) = &dump {
        larp_core::ensure_outside_repo(dump)?;
        std::fs::create_dir_all(dump).with_context(|| format!("creating {}", dump.display()))?;
        icons::dump(&game_dir, dump, |s| println!("dump: {s}"))?;
        println!("dump: in {}", dump.display());
    }
    let (user, source) = match &bindings {
        Some(path) if path.is_file() => (
            Some(std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?),
            path.display().to_string(),
        ),
        Some(path) => {
            println!("pc icons: no {}; the keys from larp's defaults", path.display());
            (None, "larp's defaults".to_string())
        }
        None => (None, "larp's defaults".to_string()),
    };
    // The icons show the player's own keys: each button's first key on foot.
    let shown = icons::Shown::of(user.as_deref());
    let made = match icons::current_for(&out, &game_dir, &shown) {
        Some(made) if !force => {
            println!("pc icons: up to date in {}", out.display());
            made
        }
        _ => {
            let made = icons::generate_for(&game_dir, &out, &shown, |s| println!("pc icons: {s}"))?;
            println!("pc icons: made in {}", out.display());
            made
        }
    };
    println!(
        "pc icons: {} of {} drawings as the approved set (neverresetbr/iconicpink-blue){}",
        made.approved,
        icons::keys::APPROVED.len(),
        if made.ttpf.is_some() { ", the controls screen's picture too" } else { "" }
    );
    if !made.layout.is_stock() {
        println!("pc icons: the player's keys: {}", made.layout.signature());
    } else if made.approved != icons::keys::approvable_in(&made.layout) {
        println!("pc icons: the game's fonts are not the expected ones; the letters may look off");
    }
    // The player's own file is named in the made one (`# source:`), even before it exists: a
    // keybinding page writes there and makes this one again.
    let path = bindings.as_ref().map(|p| p.display().to_string());
    let keys = icons::bindings::with_layout_keys(user.as_deref(), &source, path.as_deref(), &made.layout);
    let file = out.join(icons::BINDINGS_FILE);
    std::fs::write(&file, &keys.text).with_context(|| format!("writing {}", file.display()))?;
    if keys.changes.is_empty() {
        println!("pc icons: keys as {source} has them (already the icons')");
    } else {
        println!("pc icons: keys from {source}, changed: {}", keys.changes.join("; "));
    }
    println!("LARP_PC_ICONS={}", out.display());
    println!("LARP_MNK_BINDINGS={}", file.display());
    Ok(())
}

/// What a file overlay of `file_overlay::start` is: a file of the package, the offset, the
/// bytes file.
type Overlay = (String, u64, PathBuf);
/// A file of the package and the host file opened in its place.
type Replacement = (String, PathBuf);

/// The overlay and replacement the icons in `dir` give for the game in `title_dir`, or why they
/// give none.
fn icon_files(dir: &Path, title_dir: &Path) -> Result<(icons::Made, Vec<Overlay>, Vec<Replacement>), &'static str> {
    let made = icons::Made::read(dir).ok_or("no finished icons there (larp pc-icons makes them)")?;
    if !made.is_of(title_dir) {
        return Err("made from another copy of the game (larp pc-icons makes them again)");
    }
    let overlays = vec![(icons::DATA_RPF.to_string(), made.overlay_offset, made.overlay.clone())];
    let replacements = made.ttpf.iter().map(|t| (icons::PLATFORM_TTPF.to_string(), t.clone())).collect();
    Ok((made, overlays, replacements))
}

/// `larp run`: the file overlays for this run, before the title opens a file. The PC key icons
/// of `LARP_PC_ICONS` when they were made from the game in `title_dir` as it is now (else off,
/// said), and `LARP_FILE_OVERLAY` and `LARP_FILE_REPLACE` (`larp_hle`'s `file_overlay`). Says
/// whether the keys of `LARP_MNK_BINDINGS` are the icons'.
pub fn start(title_dir: &Path) {
    let mut overlays = Vec::new();
    let mut replacements = Vec::new();
    if let Some(dir) = std::env::var_os("LARP_PC_ICONS").filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        match icon_files(&dir, title_dir) {
            Err(why) => {
                println!("pc icons       off: {}: {why}", dir.display());
                tracing::warn!(dir = %dir.display(), "pc icons: off, {why}");
            }
            Ok((made, o, r)) => {
                (overlays, replacements) = (o, r);
                println!(
                    "pc icons       on: {} ({} of {} drawings as approved{})",
                    dir.display(),
                    made.approved,
                    icons::keys::APPROVED.len(),
                    if made.ttpf.is_some() { ", the controls screen too" } else { "" }
                );
                let bindings = std::env::var_os("LARP_MNK_BINDINGS").filter(|v| !v.is_empty()).map(PathBuf::from);
                let (same, said) = keys_said(bindings.as_deref(), &made.layout);
                if !same {
                    tracing::warn!("pc icons: the keys are {said}");
                }
                println!("pc icons keys  {said}");
            }
        }
    }
    let (overlaid, replaced) = larp_hle::modules::file_overlay::start(overlays, replacements);
    if overlaid + replaced > 0 {
        println!("file overlays  {overlaid} file(s) overlaid, {replaced} replaced");
    }
}

/// Whether the keys the bindings file `file` (`LARP_MNK_BINDINGS`) binds are the ones the icons
/// (`layout`) show, and that said.
fn keys_said(file: Option<&Path>, layout: &icons::bindings::Layout) -> (bool, String) {
    let Some(file) = file else {
        return (false, "NOT the icons': LARP_MNK_BINDINGS is unset, so the keyboard is larp's fixed table".into());
    };
    match std::fs::read_to_string(file) {
        Err(e) => (false, format!("NOT the icons': {} does not read ({e})", file.display())),
        Ok(text) => {
            let off = icons::bindings::mismatches_with(&text, layout);
            if off.is_empty() {
                (true, format!("as the icons show ({})", file.display()))
            } else {
                (false, format!("NOT all the icons' ({}): {}", file.display(), off.join("; ")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_of_this_copy_are_taken_and_others_not() {
        let root = std::env::temp_dir().join(format!("larp-pc-icons-run-{}", std::process::id()));
        let (game, dir) = (root.join("game"), root.join("icons"));
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(game.join(icons::DATA_RPF), [0u8; 64]).unwrap();
        assert!(icon_files(&dir, &game).unwrap_err().contains("no finished icons"));
        std::fs::write(dir.join(icons::OVERLAY_FILE), [0u8; 4]).unwrap();
        let manifest = |source: &str| {
            std::fs::write(
                dir.join(icons::MANIFEST_FILE),
                format!(
                    "version={}\nsource={source}\noverlay_offset=0x40\napproved=38\nplatform_ttpf=no\n",
                    icons::VERSION
                ),
            )
            .unwrap();
        };
        manifest("v1-1-2-none");
        assert!(icon_files(&dir, &game).unwrap_err().contains("another copy"));
        manifest(&icons::copy_key(&game).unwrap());
        let (made, overlays, replacements) = icon_files(&dir, &game).unwrap();
        assert_eq!(made.approved, 38);
        assert_eq!(overlays, [("data.rpf".to_string(), 0x40, dir.join(icons::OVERLAY_FILE))]);
        assert!(replacements.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_keys_are_said_to_be_the_icons_or_not() {
        let root = std::env::temp_dir().join(format!("larp-pc-icons-keys-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let (theirs, larps) = (root.join("icons.ini"), root.join("larp.ini"));
        std::fs::write(&theirs, icons::bindings::DEFAULTS).unwrap();
        std::fs::write(&larps, "A = Enter\n").unwrap();
        let stock = icons::bindings::Layout::stock();
        assert!(keys_said(Some(&theirs), &stock).0);
        let (same, said) = keys_said(Some(&larps), &stock);
        assert!(!same && said.contains("Space is not A"), "{said}");
        // Icons made for a player whose jump is Enter: Enter on A is the icons' key.
        let enter = icons::bindings::Layout::of(Some("A = Enter"));
        assert_eq!(enter.key("A"), Some("Enter"));
        let (_, said) = keys_said(Some(&larps), &enter);
        assert!(!said.contains("is not A"), "{said}");
        assert!(!keys_said(None, &stock).0);
        assert!(!keys_said(Some(&root.join("missing.ini")), &stock).0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
