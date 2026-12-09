//! PC keyboard and mouse icons in place of the title's Xbox controller icons, made from the
//! player's own copy of the game, and the keys that go with them.
//!
//! The icons' design is [neverresetbr/iconicpink-blue](https://github.com/neverresetbr/iconicpink-blue)
//! (commit `2cee0d19`), whose tools are Python: `preparar.py` and `rpf9_garimpo.py` (find the
//! icon movie and the interface fonts in `data.rpf`), `fonte_jogo.py` (text as outlines),
//! `teclas_pc.py` (the 38 drawings), `gfx_build.py` (the drawings into the movie), `rpf_patch.py`
//! (the new movie where the old one was), `controle_pc.py`, `ttpf.py`, `detile.py` and
//! `ttpf_patch.py` (the keyboard and mouse picture of the controls screen). This crate is
//! AnyXbox's Rust port of them (`anyxboxx-pc-icons`, AnyXbox 390ccdb3), taken over as it is, so
//! each key's drawing comes out byte for byte as the source project's approved one
//! ([`keys::APPROVED`], checked at every [`generate`]). The keys are placed on the title's Default
//! control scheme ([`bindings::LAYOUT`], [`keys::SLOTS`]: Space jumps on A, Ctrl crouches on B,
//! Shift runs on the left stick), not on the pad layout the approved set drew, so the movie and
//! the controls picture are no longer AnyXbox's files byte for byte.
//!
//! Nothing of the game is in this crate, and the game's files are only read. What [`generate`]
//! makes (derived from the game's font and movies) goes to a folder of the player's own (larp's
//! cache), never to a repository: the replacement bytes of one stream of `data.rpf` and a whole
//! `platform.ttpf`. `larp run` with `LARP_PC_ICONS=<that folder>` has the title read them in
//! place of its own (`larp-hle`'s `file_overlay`: no patched copy of the 460 MB archive is made,
//! the game folder is not changed). [`bindings`] makes the mouse and keyboard bindings whose keys
//! are the ones the icons show.

pub mod bindings;
pub mod controls;
pub mod font;
pub mod gfx;
pub mod keys;
pub mod pyfmt;
pub mod rpf;
pub mod ttpf;

use std::io::Write;
use std::path::{Path, PathBuf};

/// The movie of the controller icons in `data.rpf`, found by an exported name.
pub const ICONS_TAG: &[u8] = b"platform_xbsx.input_icons.Main_Button_30";
/// The interface font library: the smallest movie holding both typefaces (the Western one).
pub const FONT_TAGS: [&[u8]; 2] = [b"gta_art_deco_bold", b"gta_art_deco_condensed_bold"];
/// The archive the icons' stream is in, relative to the game folder.
pub const DATA_RPF: &str = "data.rpf";
/// The controls screen's pack, relative to the game folder.
pub const PLATFORM_TTPF: &str = "data/ttdb/ui/platform.ttpf";
/// Bumped when what [`generate`] writes changes, so older folders are made again.
/// v3: updates RDS5 trailing-padding counts in `platform.ttpf` so DirectStorage does not truncate
/// the recompressed zlib stream.
pub const VERSION: u32 = 3;

/// The file names [`generate`] writes in its folder.
pub const OVERLAY_FILE: &str = "data.rpf.overlay";
pub const TTPF_FILE: &str = "platform.ttpf";
pub const MANIFEST_FILE: &str = "manifest.txt";
/// The bindings with the icons' keys ([`bindings`]), beside the icons.
pub const BINDINGS_FILE: &str = "bindings.ini";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("data.rpf: {0}")]
    Rpf(String),
    #[error(transparent)]
    Gfx(#[from] gfx::GfxError),
    #[error(transparent)]
    Ttpf(#[from] ttpf::TtpfError),
    #[error("controls picture: {0}")]
    Picture(String),
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |e| Error::Io(path.to_path_buf(), e)
}

/// The icon movie and the font library found in `data.rpf`, and where the movie's stream is.
pub struct Found {
    pub icons_offset: usize,
    /// The compressed size of the icon movie's stream (the room the new one must fit in).
    pub icons_used: usize,
    /// The second byte of the stream's zlib header (its compression level).
    pub icons_level: u8,
    pub icons: Vec<u8>,
    pub fonts: Vec<u8>,
}

/// Finds the icon movie and the interface fonts (`preparar.py`).
pub fn find(m: &[u8]) -> Result<Found, Error> {
    let mut icons: Option<(usize, Vec<u8>)> = None;
    let mut fonts: Option<(usize, usize, Vec<u8>)> = None;
    rpf::carve(m, |f| {
        if !rpf::is_gfx(&f.data) {
            return true;
        }
        let Some(raw) = rpf::raw_swf(&f.data) else {
            return true;
        };
        if icons.is_none() && rpf::contains(&raw, ICONS_TAG) {
            icons = Some((f.offset, f.data.clone()));
        }
        if FONT_TAGS.iter().all(|t| rpf::contains(&raw, t)) {
            let better = fonts
                .as_ref()
                .is_none_or(|(len, off, _)| (raw.len(), f.offset) < (*len, *off));
            if better {
                fonts = Some((raw.len(), f.offset, f.data));
            }
        }
        true
    });
    let (icons_offset, icons) =
        icons.ok_or_else(|| Error::Rpf("the controller icons were not found".into()))?;
    let (_, _, fonts) =
        fonts.ok_or_else(|| Error::Rpf("the interface fonts were not found".into()))?;
    let (old, used) = rpf::inflate_at(m, icons_offset, rpf::LIMIT)
        .ok_or_else(|| Error::Rpf("the icons' stream does not inflate".into()))?;
    if old != icons {
        return Err(Error::Rpf("the icons span more than one stream".into()));
    }
    Ok(Found {
        icons_offset,
        icons_used: used,
        icons_level: m[icons_offset + 1],
        icons,
        fonts,
    })
}

/// The replacement bytes of the icons' stream (`rpf_patch.py`): the new movie compressed, then
/// zeros to the old stream's size, so the archive's index stays right.
pub fn overlay_bytes(found: &Found, new_movie: &[u8]) -> Result<Vec<u8>, Error> {
    let level = match found.icons_level {
        0x01 => 1,
        0x5E => 4,
        0x9C => 6,
        _ => 9,
    };
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
    z.write_all(new_movie)
        .map_err(|e| Error::Rpf(e.to_string()))?;
    let mut comp = z.finish().map_err(|e| Error::Rpf(e.to_string()))?;
    if comp.len() > found.icons_used {
        return Err(Error::Rpf(format!(
            "the new icons do not fit: {} bytes compressed, room for {}",
            comp.len(),
            found.icons_used
        )));
    }
    comp.resize(found.icons_used, 0);
    Ok(comp)
}

/// What [`generate`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub dir: PathBuf,
    /// The copy of the game the icons were made from ([`copy_key`]).
    pub source: String,
    /// Where in `data.rpf` the overlay goes.
    pub overlay_offset: u64,
    pub overlay: PathBuf,
    /// The controls screen's pack, when the game folder has one.
    pub ttpf: Option<PathBuf>,
    /// Drawings that hash as the approved drawing of what they show (38 when the game's fonts are
    /// the expected ones and the keys larp's).
    pub approved: usize,
    /// The keys the icons show (a folder made before the line: larp's).
    pub layout: bindings::Layout,
    /// [`Shown::key`] of what the icons and the controls picture show.
    pub keys: String,
}

/// What the icons show: the key on each button's icon and the keys the controls picture marks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub layout: bindings::Layout,
    /// The picture's labels of the keys bound anywhere ([`controls::used_labels`]).
    pub used: Vec<&'static str>,
}

impl Shown {
    /// larp's: [`bindings::LAYOUT`] and the defaults' keys.
    pub fn stock() -> Shown {
        Shown {
            layout: bindings::Layout::stock(),
            used: controls::USED.to_vec(),
        }
    }

    /// What a player's bindings file `text` asks the icons to show (a former stock file: the
    /// defaults; `None`: larp's).
    pub fn of(text: Option<&str>) -> Shown {
        let upgraded = text.and_then(bindings::upgrade_stock);
        let base = upgraded.as_deref().or(text).unwrap_or(bindings::DEFAULTS);
        Shown {
            layout: bindings::Layout::of(Some(base)),
            used: controls::used_labels(base),
        }
    }

    /// A short key of what is shown, for a folder's manifest: the same for the same keys.
    pub fn key(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut used: Vec<&str> = self.used.clone();
        used.sort_unstable();
        used.dedup();
        let text = format!("{}|{}", self.layout.signature(), used.join("\u{1f}"));
        Sha256::digest(text.as_bytes())[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

impl Made {
    /// `LARP_FILE_OVERLAY`'s form of the overlay: `data.rpf@<offset>=<file>`.
    pub fn overlay_spec(&self) -> String {
        format!(
            "{DATA_RPF}@{:#x}={}",
            self.overlay_offset,
            self.overlay.display()
        )
    }

    /// `LARP_FILE_REPLACE`'s form of the pack, when there is one: `<relative path>=<file>`.
    pub fn replace_spec(&self) -> Option<String> {
        self.ttpf
            .as_ref()
            .map(|p| format!("{PLATFORM_TTPF}={}", p.display()))
    }

    /// Whether the icons were made from the game in `game_dir` as it is now (its `data.rpf`
    /// and pack the same size and age).
    pub fn is_of(&self, game_dir: &Path) -> bool {
        copy_key(game_dir).is_some_and(|k| k == self.source)
    }

    /// Whether the icons show what `shown` asks for.
    pub fn shows(&self, shown: &Shown) -> bool {
        self.keys == shown.key()
    }

    /// Reads a folder [`generate`] finished (its manifest is written last).
    pub fn read(dir: &Path) -> Option<Made> {
        let text = std::fs::read_to_string(dir.join(MANIFEST_FILE)).ok()?;
        let field = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('=').map(str::trim))
        };
        if field("version")?.parse::<u32>().ok()? != VERSION {
            return None;
        }
        let offset = field("overlay_offset")?;
        let overlay_offset = u64::from_str_radix(offset.trim_start_matches("0x"), 16).ok()?;
        let overlay = dir.join(OVERLAY_FILE);
        let ttpf = (field("platform_ttpf")? == "yes").then(|| dir.join(TTPF_FILE));
        if !overlay.is_file() || ttpf.as_ref().is_some_and(|t| !t.is_file()) {
            return None;
        }
        Some(Made {
            dir: dir.to_path_buf(),
            source: field("source").unwrap_or_default().to_string(),
            overlay_offset,
            overlay,
            ttpf,
            approved: field("approved")?.parse().ok()?,
            layout: field("layout")
                .and_then(bindings::Layout::parse)
                .unwrap_or_else(bindings::Layout::stock),
            keys: field("keys").map_or_else(|| Shown::stock().key(), str::to_string),
        })
    }
}

/// The key of one copy of the game: the size and write time of `data.rpf` and of the pack.
pub fn copy_key(game_dir: &Path) -> Option<String> {
    let stamp = |p: &Path| -> Option<(u64, u64)> {
        let meta = std::fs::metadata(p).ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some((meta.len(), mtime))
    };
    let (rs, rt) = stamp(&game_dir.join(DATA_RPF))?;
    let ttpf = stamp(&game_dir.join(PLATFORM_TTPF))
        .map_or("none".to_string(), |(s, t)| format!("{s}-{t}"));
    Some(format!("v{VERSION}-{rs}-{rt}-{ttpf}"))
}

/// The icons in `dir` when they were made from the game in `game_dir` as it is now (larp's keys).
pub fn current(dir: &Path, game_dir: &Path) -> Option<Made> {
    current_for(dir, game_dir, &Shown::stock())
}

/// The icons in `dir` when they were made from the game in `game_dir` as it is now and show
/// `shown`.
pub fn current_for(dir: &Path, game_dir: &Path, shown: &Shown) -> Option<Made> {
    Made::read(dir).filter(|m| m.is_of(game_dir) && m.shows(shown))
}

/// The two interface typefaces of the font library, as the drawings take them.
fn load_fonts(found: &Found) -> Result<std::collections::HashMap<String, font::Font>, Error> {
    let fonts = font::load(&found.fonts)
        .ok_or_else(|| Error::Rpf("the font library does not read".into()))?;
    for family in [keys::FAMILY_KEY, keys::FAMILY_WIDE] {
        if !fonts.contains_key(family) {
            return Err(Error::Rpf(format!("no {family}")));
        }
    }
    Ok(fonts)
}

/// Makes the icons from the game in `game_dir` (only read) into `dir`, larp's keys. `say` hears
/// each step.
pub fn generate(game_dir: &Path, dir: &Path, say: impl FnMut(&str)) -> Result<Made, Error> {
    generate_for(game_dir, dir, &Shown::stock(), say)
}

/// [`generate`] showing `shown`: the player's keys on the icons and the controls picture.
pub fn generate_for(game_dir: &Path, dir: &Path, shown: &Shown, mut say: impl FnMut(&str)) -> Result<Made, Error> {
    let rpf_path = game_dir.join(DATA_RPF);
    say("reading data.rpf (read only)");
    let m = std::fs::read(&rpf_path).map_err(io(&rpf_path))?;
    let found = find(&m)?;
    drop(m);
    say(&format!(
        "controller icons at {:#x}, interface fonts found",
        found.icons_offset
    ));
    let fonts = load_fonts(&found)?;
    let (key, wide) = (&fonts[keys::FAMILY_KEY], &fonts[keys::FAMILY_WIDE]);
    let drawings = keys::designs_for(keys::Fonts { key, wide }, &shown.layout);
    let approved = keys::approved_count_in(&drawings, &shown.layout);
    say(&format!(
        "{} drawings, {approved} as the approved set{}",
        drawings.len(),
        if shown.layout.is_stock() { "" } else { " (the player's own keys: those the set never drew have no approved one)" }
    ));
    let movie = gfx::build(&found.icons, &drawings, true)?;
    let overlay = overlay_bytes(&found, &movie)?;
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let manifest = dir.join(MANIFEST_FILE);
    let _ = std::fs::remove_file(&manifest);
    let overlay_path = dir.join(OVERLAY_FILE);
    std::fs::write(&overlay_path, &overlay).map_err(io(&overlay_path))?;
    let ttpf_src = game_dir.join(PLATFORM_TTPF);
    let ttpf = if ttpf_src.is_file() {
        say("drawing the keyboard and mouse for the controls screen");
        let original = std::fs::read(&ttpf_src).map_err(io(&ttpf_src))?;
        let (w, h) = ttpf::texture_size(&original, 0)?;
        if (w, h) != (controls::W as usize, controls::H as usize) {
            return Err(Error::Picture(format!(
                "the controls picture is {w}x{h}, not 1024x512"
            )));
        }
        let rgba =
            controls::raster(&controls::svg_for(&keys::Fonts { key, wide }, &shown.used)).map_err(Error::Picture)?;
        let patched = ttpf::patch(&original, &rgba, w, h, 0)?;
        let out = dir.join(TTPF_FILE);
        std::fs::write(&out, patched).map_err(io(&out))?;
        Some(out)
    } else {
        let _ = std::fs::remove_file(dir.join(TTPF_FILE));
        None
    };
    let source = copy_key(game_dir).unwrap_or_default();
    let keys_key = shown.key();
    let text = format!(
        "version={VERSION}\nsource={source}\noverlay_offset={:#x}\noverlay_len={}\napproved={approved}\nplatform_ttpf={}\nlayout={}\nkeys={keys_key}\n",
        found.icons_offset,
        overlay.len(),
        if ttpf.is_some() { "yes" } else { "no" },
        shown.layout.signature()
    );
    std::fs::write(&manifest, text).map_err(io(&manifest))?;
    say("done");
    Ok(Made {
        dir: dir.to_path_buf(),
        source,
        overlay_offset: found.icons_offset as u64,
        overlay: overlay_path,
        ttpf,
        approved,
        layout: shown.layout.clone(),
        keys: keys_key,
    })
}

/// Writes every step's output into `out` for checks against the Python tools and AnyXbox's
/// crate: `svg/botao_NN.svg`, `input_icons.gfx` (the movie as `gfx_build.py` makes it) and
/// `input_icons_full.gfx` (`--tamanho-original`), `data.rpf.overlay`, `controls.svg` and
/// `controls.png`. They hold the game's letter shapes: keep them on your PC. `say` hears each
/// result.
pub fn dump(game_dir: &Path, out: &Path, mut say: impl FnMut(&str)) -> Result<(), Error> {
    let rpf_path = game_dir.join(DATA_RPF);
    let m = std::fs::read(&rpf_path).map_err(io(&rpf_path))?;
    let found = find(&m)?;
    drop(m);
    say(&format!(
        "icons at {:#x}, stream {} bytes",
        found.icons_offset, found.icons_used
    ));
    let fonts = load_fonts(&found)?;
    let f = keys::Fonts {
        key: &fonts[keys::FAMILY_KEY],
        wide: &fonts[keys::FAMILY_WIDE],
    };
    let drawings = keys::designs(keys::Fonts {
        key: f.key,
        wide: f.wide,
    });
    say(&format!(
        "approved: {}/{}",
        keys::approved_count(&drawings),
        drawings.len()
    ));
    let write = |path: PathBuf, bytes: &[u8]| std::fs::write(&path, bytes).map_err(io(&path));
    let svg_dir = out.join("svg");
    std::fs::create_dir_all(&svg_dir).map_err(io(&svg_dir))?;
    for (n, s) in &drawings {
        write(svg_dir.join(format!("botao_{n:02}.svg")), s.as_bytes())?;
    }
    write(
        out.join("input_icons.gfx"),
        &gfx::build(&found.icons, &drawings, false)?,
    )?;
    let full = gfx::build(&found.icons, &drawings, true)?;
    write(out.join("input_icons_full.gfx"), &full)?;
    let overlay = overlay_bytes(&found, &full)?;
    let compressed = overlay.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    say(&format!(
        "overlay {} bytes ({} compressed)",
        overlay.len(),
        compressed
    ));
    write(out.join(OVERLAY_FILE), &overlay)?;
    let svg = controls::svg(&f);
    write(out.join("controls.svg"), svg.as_bytes())?;
    let rgba = controls::raster(&svg).map_err(Error::Picture)?;
    write(
        out.join("controls.png"),
        &png(controls::W, controls::H, &rgba),
    )?;
    Ok(())
}

/// A plain RGBA PNG (no filters).
fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend((body.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(body);
        out.extend(kind);
        out.extend(body);
        out.extend(crc.sum().to_be_bytes());
    }
    let mut raw = Vec::with_capacity(rgba.len() + h as usize);
    for row in rgba.chunks(w as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    let _ = z.write_all(&raw);
    let idat = z.finish().unwrap_or_default();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_reads_back_and_a_missing_file_voids_it() {
        let dir = std::env::temp_dir().join(format!("larp-pc-icons-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(OVERLAY_FILE), [0u8; 4]).unwrap();
        std::fs::write(
            dir.join(MANIFEST_FILE),
            format!(
                "version={VERSION}\nsource=v1-10-20-none\noverlay_offset=0x1234000\napproved=38\nplatform_ttpf=no\n"
            ),
        )
        .unwrap();
        let made = Made::read(&dir).unwrap();
        assert_eq!(made.overlay_offset, 0x123_4000);
        assert_eq!(made.source, "v1-10-20-none");
        assert!(made.overlay_spec().starts_with("data.rpf@0x1234000="));
        assert_eq!(made.replace_spec(), None);
        // A manifest from before the keys line: larp's keys.
        assert!(made.layout.is_stock() && made.shows(&Shown::stock()));
        // Made from another copy: a folder with no game is not one.
        assert!(!made.is_of(&dir));
        assert_eq!(current(&dir, &dir), None);
        std::fs::write(
            dir.join(MANIFEST_FILE),
            format!("version={VERSION}\noverlay_offset=0x10\napproved=38\nplatform_ttpf=yes\n"),
        )
        .unwrap();
        assert_eq!(Made::read(&dir), None, "the pack is missing");
        std::fs::write(
            dir.join(MANIFEST_FILE),
            "version=0\noverlay_offset=0x10\napproved=38\nplatform_ttpf=no\n",
        )
        .unwrap();
        assert_eq!(Made::read(&dir), None, "an older version is made again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_of_the_game_is_known_by_its_files() {
        let game = std::env::temp_dir().join(format!("larp-pc-icons-game-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        assert_eq!(copy_key(&game), None, "no data.rpf");
        std::fs::write(game.join(DATA_RPF), [0u8; 10]).unwrap();
        let key = copy_key(&game).unwrap();
        assert!(key.starts_with(&format!("v{VERSION}-10-")) && key.ends_with("-none"), "{key}");
        let made = Made {
            dir: game.clone(),
            source: key,
            overlay_offset: 0,
            overlay: game.join(OVERLAY_FILE),
            ttpf: None,
            approved: 38,
            layout: bindings::Layout::stock(),
            keys: Shown::stock().key(),
        };
        assert!(made.is_of(&game));
        assert!(made.shows(&Shown::stock()) && made.shows(&Shown::of(None)));
        assert!(!made.shows(&Shown::of(Some("A = E\n"))), "a player's own key on A");
        std::fs::write(game.join(DATA_RPF), [0u8; 11]).unwrap();
        assert!(!made.is_of(&game), "data.rpf changed");
        let _ = std::fs::remove_dir_all(&game);
    }

    /// The icons made from the player's game against a folder AnyXbox's `anyxboxx-pc-icons` made
    /// from the same copy: the 38 drawings hash as the approved drawings of the keys they show and
    /// the movie goes where AnyXbox's went (the files differ: the keys sit on the title's Default
    /// scheme now). Run by hand with `LARP_PC_ICONS_CHECK=<game folder>;<AnyXbox's icons folder>`;
    /// what it makes goes to the temporary folder and is deleted.
    #[test]
    #[ignore = "needs the game's files and AnyXbox's icons made from them"]
    fn the_icons_are_the_approved_drawings() {
        let spec = std::env::var("LARP_PC_ICONS_CHECK").expect("LARP_PC_ICONS_CHECK");
        let (game, theirs) = spec.split_once(';').expect("<game folder>;<AnyXbox's folder>");
        let (game, theirs) = (Path::new(game), Path::new(theirs));
        let out = std::env::temp_dir().join(format!("larp-pc-icons-check-{}", std::process::id()));
        let made = generate(game, &out, |s| eprintln!("{s}")).unwrap();
        let len = |dir: &Path| std::fs::metadata(dir.join(OVERLAY_FILE)).map(|m| m.len()).ok();
        let lens = (len(&out), len(theirs));
        let _ = std::fs::remove_dir_all(&out);
        assert_eq!(made.approved, keys::APPROVED.len());
        assert_eq!(lens.0, lens.1, "the overlay is the old stream's size");
        let theirs = Made::read(theirs).unwrap();
        assert_eq!(
            (made.overlay_offset, made.approved),
            (theirs.overlay_offset, theirs.approved)
        );
    }

    /// A player's own keys drawn from the player's game: the wheel, the middle and side buttons,
    /// long names, the number pad, a d-pad and a left stick on other keys. Every drawing reads (no
    /// NaN), the movie fits the old stream, the controls picture draws. With
    /// `LARP_PC_ICONS_PREVIEW=<file.png>` the 38 drawings go there as one sheet to look at (it
    /// holds the game's letter shapes: keep it on your PC). Run by hand with
    /// `LARP_PC_ICONS_CHECK=<game folder>[;...]`.
    #[test]
    #[ignore = "needs the game's files"]
    fn a_players_own_keys_are_drawn() {
        use resvg::{tiny_skia, usvg};
        let spec = std::env::var("LARP_PC_ICONS_CHECK").expect("LARP_PC_ICONS_CHECK");
        let game = Path::new(spec.split(';').next().unwrap());
        let m = std::fs::read(game.join(DATA_RPF)).unwrap();
        let found = find(&m).unwrap();
        drop(m);
        let fonts = load_fonts(&found).unwrap();
        let (key, wide) = (&fonts[keys::FAMILY_KEY], &fonts[keys::FAMILY_WIDE]);
        let text = [
            "A = E", "B = Backspace", "X = Mouse3", "Y = WheelUp", "LB = PageDown", "RB = Num8", "LT = Mouse4",
            "RT = Enter", "Menu = Minus", "View = M", "RS = WheelDown", "Sprint = CapsLock", "DpadUp = I",
            "DpadDown = K", "DpadLeft = J", "DpadRight = L", "MoveUp = Up", "MoveDown = Down", "MoveLeft = Left",
            "MoveRight = Right",
        ]
        .join("\n");
        let shown = Shown::of(Some(&text));
        assert_eq!(shown.layout.key("LB"), Some("PageDown"));
        let drawings = keys::designs_for(keys::Fonts { key, wide }, &shown.layout);
        assert_eq!(drawings.len(), keys::BUTTONS.len());
        for (n, s) in &drawings {
            assert!(!s.contains("NaN") && !s.contains("inf"), "Main_Button_{n}: {s}");
        }
        let movie = gfx::build(&found.icons, &drawings, true).unwrap();
        overlay_bytes(&found, &movie).unwrap();
        controls::raster(&controls::svg_for(&keys::Fonts { key, wide }, &shown.used)).unwrap();
        if let Some(path) = std::env::var_os("LARP_PC_ICONS_PREVIEW") {
            let (cell, cols) = (128u32, 8u32);
            let rows = (drawings.len() as u32).div_ceil(cols);
            let mut sheet = tiny_skia::Pixmap::new(cell * cols, cell * rows).unwrap();
            sheet.fill(tiny_skia::Color::from_rgba8(70, 90, 120, 255));
            for (i, (_, s)) in drawings.iter().enumerate() {
                let tree = usvg::Tree::from_str(s, &usvg::Options::default()).unwrap();
                let k = cell as f32 / tree.size().width();
                let (x, y) = ((i as u32 % cols) * cell, (i as u32 / cols) * cell);
                let t = tiny_skia::Transform::from_row(k, 0.0, 0.0, k, x as f32, y as f32);
                resvg::render(&tree, t, &mut sheet.as_mut());
            }
            let mut rgba = Vec::new();
            for p in sheet.pixels() {
                let c = p.demultiply();
                rgba.extend([c.red(), c.green(), c.blue(), c.alpha()]);
            }
            std::fs::write(&path, png(cell * cols, cell * rows, &rgba)).unwrap();
        }
    }

    /// Generates the real `platform.ttpf` from the player's game for stock and custom keys and
    /// checks that the title's RDS5 `source_size = ((next.lo - cur.lo) << 8) - (cur.hi >> 20)`
    /// slices the exact zlib stream without truncation. Run by hand with
    /// `LARP_PC_ICONS_CHECK=<game folder>`.
    #[test]
    #[ignore = "needs the game's files"]
    fn the_real_platform_ttpf_inflates_by_the_titles_rds5_size() {
        let spec = std::env::var("LARP_PC_ICONS_CHECK").expect("LARP_PC_ICONS_CHECK");
        let game = Path::new(spec.split(';').next().unwrap());
        let out = std::env::temp_dir().join(format!("larp-pc-icons-ttpf-check-{}", std::process::id()));
        for (label, shown) in [
            ("stock", Shown::stock()),
            ("custom", Shown::of(Some("A = E\nB = Backspace\nX = Mouse3\n"))),
        ] {
            let _ = std::fs::remove_dir_all(&out);
            let made = generate_for(game, &out, &shown, |_| {}).unwrap();
            let patched = std::fs::read(made.ttpf.expect("platform.ttpf")).unwrap();
            let u32_at = |p: usize| u32::from_le_bytes(patched[p..p + 4].try_into().unwrap());
            let (lo0, hi0) = (u32_at(0x18), u32_at(0x1c));
            let (lo1, hi1) = (u32_at(0x20), u32_at(0x24));
            assert_eq!(hi0 >> 20, hi1 >> 20, "{label}: sentinel pad mismatch");
            let off = ((lo0 & 0x3F_FFFF) as usize) * 256;
            let pad = (hi0 >> 20) as usize;
            let source_size = (((lo1.wrapping_sub(lo0)) << 8) as usize) - pad;
            let mut dec = flate2::read::ZlibDecoder::new(&patched[off..off + source_size]);
            let mut raw = Vec::new();
            std::io::Read::read_to_end(&mut dec, &mut raw).unwrap();
            assert_eq!(raw.len(), 1024 * 512, "{label}: uncompressed texture size");
            assert_eq!(dec.total_in() as usize, source_size, "{label}: exact zlib bytes");
            eprintln!(
                "{label}: file={} B, off={off:#x}, source_size={source_size} B, pad={pad} B -> inflated {} B cleanly",
                patched.len(),
                raw.len()
            );
        }
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn the_overlay_is_the_old_streams_size() {
        let found = Found {
            icons_offset: 0,
            icons_used: 400,
            icons_level: 0xDA,
            icons: Vec::new(),
            fonts: Vec::new(),
        };
        let bytes = overlay_bytes(&found, &[7u8; 2000]).unwrap();
        assert_eq!(bytes.len(), 400);
        let (back, _) = rpf::inflate_at(&bytes, 0, bytes.len()).unwrap();
        assert_eq!(back, vec![7u8; 2000]);
        let small = Found {
            icons_used: 5,
            ..found
        };
        assert!(overlay_bytes(&small, &[7u8; 2000]).is_err());
    }
}
