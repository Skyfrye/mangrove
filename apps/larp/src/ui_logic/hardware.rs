// Ported from Ignition's Hardware.cs, (c) 2026 zro, MIT License
//! Hardware.cs: the PC's graphics cards, which of the layer's features this PC can run, and which
//! card Windows runs the game on. The cards come from `pcscan.rs` (the same scan the launcher and
//! `autoset.rs` use); the per-setting recommendation is `larp_settings::detect`.
//!
//! Not ported: the per-app sound output (Hardware.cs sets it through the undocumented audio
//! policy interface of Windows' mixer). Mangrove starts one program and the choice is Windows'
//! own (Settings, System, Sound, Volume mixer); a page can open it with `open_sound_settings`.

use std::path::Path;

use crate::pcscan::{AMD, INTEL, NVIDIA, Scan};

/// A graphics card (Hardware.cs `Card`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub name: String,
    /// The card's own memory in bytes (0 when not known).
    pub memory: u64,
    pub nvidia: bool,
    pub amd: bool,
    pub intel: bool,
    pub rtx: bool,
    /// 20, 30, 40, 50 for an RTX card, else 0.
    pub rtx_series: u32,
    /// Built into the processor: Windows' power saving card.
    pub integrated: bool,
}

impl Card {
    /// "NVIDIA GeForce RTX 5080, 16 GB".
    pub fn shown(&self) -> String {
        if self.memory == 0 {
            return self.name.clone();
        }
        let gb = self.memory as f64 / 1_073_741_824.0;
        let size = if self.memory < 4 << 30 { format!("{gb:.1}") } else { format!("{}", gb.round() as u64) };
        format!("{}, {size} GB", self.name)
    }
}

fn card_of(g: &crate::pcscan::Gpu) -> Card {
    let series = g.rtx_series().unwrap_or(0);
    Card {
        name: g.name.clone(),
        memory: g.own_mb << 20,
        nvidia: g.vendor == NVIDIA,
        amd: g.vendor == AMD,
        intel: g.vendor == INTEL,
        rtx: g.vendor == NVIDIA && series != 0,
        rtx_series: series,
        integrated: g.integrated,
    }
}

/// The PC's cards from a scan (the card the game runs on first, then the others).
pub fn cards(scan: &Scan) -> Vec<Card> {
    scan.card.iter().chain(scan.others.iter()).map(card_of).collect()
}

/// The card larp runs on: the first NVIDIA one, else the first AMD one, else any (`Tools.MainGpu`).
pub fn main_card(cards: &[Card]) -> Option<&Card> {
    cards.iter().find(|c| c.nvidia).or_else(|| cards.iter().find(|c| c.amd)).or_else(|| cards.first())
}

/// One thing the layer can do, and whether this PC can (Hardware.cs `Feature`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feature {
    pub name: &'static str,
    pub yes: bool,
    pub answer: String,
}

/// What the layer can do on `card` with the libraries in `bin` (the package's bin folder).
pub fn larp_features(card: Option<&Card>, bin: &Path) -> Vec<Feature> {
    let has = |rel: &str| bin.join(rel).is_file();
    let (dlss, dlssg) = (has("dlss\\nvngx_dlss.dll"), has("dlss\\nvngx_dlssg.dll"));
    let fsr = has("fsr\\amd_fidelityfx_loader_dx12.dll");
    let streamline = bin.join("streamline").is_dir();
    let rtx = card.is_some_and(|c| c.rtx);
    let series = card.map_or(0, |c| c.rtx_series);
    let mut f = Vec::new();
    let mut add = |name: &'static str, yes: bool, answer: &str| f.push(Feature { name, yes, answer: answer.to_owned() });
    // The card has it but NVIDIA's files are downloaded apart from the package: not "unsupported".
    const NOT_DOWNLOADED: &str = "the card has it; NVIDIA's DLSS files aren't downloaded yet (Best settings for this PC, DOWNLOAD)";
    add("DLSS upscaling", rtx && dlss, if !rtx { "needs an NVIDIA RTX card" } else if !dlss { NOT_DOWNLOADED } else { "yes" });
    add("DLSS Ray Reconstruction", rtx && dlss, if !rtx { "needs an NVIDIA RTX card" } else if !dlss { NOT_DOWNLOADED } else { "yes" });
    add("FSR upscaling", fsr, if fsr { "yes" } else { "FSR's files aren't in bin\\fsr" });
    add(
        "DLSS frame generation",
        series >= 40 && dlssg && streamline,
        if series < 40 { "needs an NVIDIA RTX 40 or 50 card" } else if !dlssg { "nvngx_dlssg.dll isn't in bin\\dlss" } else if !streamline { "NVIDIA Streamline isn't in bin\\streamline" } else if series >= 50 { "yes, 2x to 4x" } else { "yes, 2x" },
    );
    add("FSR frame generation", fsr, if fsr { "yes" } else { "FSR's files aren't in bin\\fsr" });
    f
}

/// Why an upscaler or frame generator value can or cannot run here (the feature's answer).
pub fn larp_why<'a>(features: &'a [Feature], key: &str, value: &str) -> Option<&'a str> {
    let name = match (key, value) {
        ("upscaler", "dlss") => "DLSS upscaling",
        ("upscaler", "dlss rr") => "DLSS Ray Reconstruction",
        ("upscaler", "fsr") => "FSR upscaling",
        ("frame_generator", "dlss") => "DLSS frame generation",
        ("frame_generator", "fsr") => "FSR frame generation",
        _ => return None,
    };
    features.iter().find(|f| f.name == name).map(|f| f.answer.as_str())
}

/// Whether an upscaler or frame generator value (`dlss`, `fsr`, `dlss rr`) can run here; None for
/// a value it does not know (Hardware.cs `LarpCan`).
pub fn larp_can(features: &[Feature], key: &str, value: &str) -> Option<bool> {
    let name = match (key, value) {
        ("upscaler", "dlss") => "DLSS upscaling",
        ("upscaler", "dlss rr") => "DLSS Ray Reconstruction",
        ("upscaler", "fsr") => "FSR upscaling",
        ("frame_generator", "dlss") => "DLSS frame generation",
        ("frame_generator", "fsr") => "FSR frame generation",
        _ => return None,
    };
    features.iter().find(|x| x.name == name).map(|x| x.yes)
}

// ------------------------------------------------------------------ which card the game runs on

const GPU_KEY: &str = "Software\\Microsoft\\DirectX\\UserGpuPreferences";

/// The text of a `GpuPreference` value with the preference set to `pref` (0 takes it out) and its
/// other parts kept (AutoHDR and the like); None when nothing is left.
pub fn preference_text(old: &str, pref: u8) -> Option<String> {
    let mut parts: Vec<String> = old.split(';').filter(|p| !p.is_empty() && !p.to_ascii_lowercase().starts_with("gpupreference=")).map(str::to_owned).collect();
    if pref != 0 {
        parts.push(format!("GpuPreference={pref}"));
    }
    (!parts.is_empty()).then(|| parts.join(";") + ";")
}

/// The preference in a value's text: 0 Windows decides, 1 power saving, 2 high performance.
pub fn preference_in(text: &str) -> u8 {
    text.split(';').find_map(|p| p.strip_prefix("GpuPreference=").or_else(|| p.strip_prefix("gpupreference="))).and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

#[cfg(windows)]
pub(super) mod reg {
    use windows_sys::Win32::System::Registry::*;

    use super::super::wide0;

    pub fn get(key: &str, name: &str) -> Option<String> {
        get_in(HKEY_CURRENT_USER, key, name)
    }

    /// A text value of HKEY_LOCAL_MACHINE (read only).
    pub fn get_machine(key: &str, name: &str) -> Option<String> {
        get_in(HKEY_LOCAL_MACHINE, key, name)
    }

    fn get_in(root: HKEY, key: &str, name: &str) -> Option<String> {
        let (k, n) = (wide0(key), wide0(name));
        // SAFETY: terminated strings; the buffer is as long as it is told; the key is closed.
        unsafe {
            let mut h: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(root, k.as_ptr(), 0, KEY_READ, &mut h) != 0 {
                return None;
            }
            let mut buf = vec![0u16; 2048];
            let mut len = (buf.len() * 2) as u32;
            let mut kind = 0u32;
            let rc = RegQueryValueExW(h, n.as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr().cast(), &mut len);
            RegCloseKey(h);
            if rc != 0 || kind != REG_SZ {
                return None;
            }
            let chars = (len as usize / 2).min(buf.len());
            Some(String::from_utf16_lossy(&buf[..chars]).trim_end_matches('\0').to_owned())
        }
    }

    pub fn set(key: &str, name: &str, value: Option<&str>) -> Result<(), String> {
        let (k, n) = (wide0(key), wide0(name));
        // SAFETY: as in `get`.
        unsafe {
            let mut h: HKEY = std::ptr::null_mut();
            let rc = RegCreateKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, std::ptr::null(), 0, KEY_WRITE, std::ptr::null(), &mut h, std::ptr::null_mut());
            if rc != 0 {
                return Err(format!("the registry key could not be opened (error {rc})"));
            }
            let rc = match value {
                Some(v) => {
                    let w = wide0(v);
                    RegSetValueExW(h, n.as_ptr(), 0, REG_SZ, w.as_ptr().cast(), (w.len() * 2) as u32)
                }
                None => {
                    let r = RegDeleteValueW(h, n.as_ptr());
                    if r == 2 { 0 } else { r } // not there: nothing to take out
                }
            };
            RegCloseKey(h);
            if rc == 0 { Ok(()) } else { Err(format!("the registry value could not be written (error {rc})")) }
        }
    }
}

/// Windows' graphics preference for an exe: 0 let Windows decide, 1 power saving, 2 high
/// performance (Settings, System, Display, Graphics).
pub fn gpu_preference(exe: &Path) -> u8 {
    reg::get(GPU_KEY, &exe.to_string_lossy()).map_or(0, |v| preference_in(&v))
}

/// Sets Windows' graphics preference for an exe, keeping the value's other parts; 0 takes the
/// preference out. HKEY_CURRENT_USER only: no administrator rights.
pub fn set_gpu_preference(exe: &Path, pref: u8) -> Result<(), String> {
    if pref > 2 {
        return Err("the preference is 0, 1 or 2".to_owned());
    }
    let name = exe.to_string_lossy();
    let old = reg::get(GPU_KEY, &name).unwrap_or_default();
    reg::set(GPU_KEY, &name, preference_text(&old, pref).as_deref())
}

/// Opens Windows' sound settings (the per-app output is chosen there).
pub fn open_sound_settings() {
    crate::play::launcher::sys::open_text("ms-settings:apps-volume");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preference_keeps_the_other_parts() {
        assert_eq!(preference_text("AutoHDREnable=2097;GpuPreference=1;", 2).as_deref(), Some("AutoHDREnable=2097;GpuPreference=2;"));
        assert_eq!(preference_text("GpuPreference=1;", 0), None);
        assert_eq!(preference_text("", 1).as_deref(), Some("GpuPreference=1;"));
        assert_eq!(preference_in("AutoHDREnable=1;GpuPreference=2;"), 2);
        assert_eq!(preference_in("nothing"), 0);
    }

    #[test]
    fn features_follow_the_card_and_the_files() {
        let card = Card { name: "RTX 5080".into(), memory: 16 << 30, nvidia: true, amd: false, intel: false, rtx: true, rtx_series: 50, integrated: false };
        let none = std::env::temp_dir().join("mangrove-no-such-bin");
        let f = larp_features(Some(&card), &none);
        assert_eq!(larp_can(&f, "upscaler", "dlss"), Some(false));
        assert_eq!(larp_can(&f, "upscaler", "nope"), None);
        assert_eq!(card.shown(), "RTX 5080, 16 GB");
        assert!(larp_features(None, &none).iter().all(|x| !x.yes));
    }
}
