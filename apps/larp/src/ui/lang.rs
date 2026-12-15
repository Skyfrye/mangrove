// Ported from Ignition's Lang.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Lang.cs`: the launcher's languages. Every string the user reads goes through `t(english)`: the English
//! text is the key and `lang/<code>.txt` holds its translation (pairs of lines with a blank line between
//! pairs, `\n` for a line break, `#` comments). A string with no translation shows in English.
//! Based on Ignition by zro (MIT).

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

pub const LANGUAGES: [(&str, &str); 9] = [
    ("en", "English"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("pt", "Português (Brasil)"),
    ("fr", "Français"),
    ("it", "Italiano"),
    ("ru", "Русский"),
    ("pl", "Polski"),
    ("tr", "Türkçe"),
];

struct State {
    code: String,
    map: HashMap<String, String>,
}

fn state() -> &'static RwLock<State> {
    static S: OnceLock<RwLock<State>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(State { code: "en".into(), map: HashMap::new() }))
}

fn text_for(code: &str) -> Option<&'static str> {
    Some(match code {
        "de" => include_str!("lang/de.txt"),
        "es" => include_str!("lang/es.txt"),
        "pt" => include_str!("lang/pt.txt"),
        "fr" => include_str!("lang/fr.txt"),
        "it" => include_str!("lang/it.txt"),
        "ru" => include_str!("lang/ru.txt"),
        "pl" => include_str!("lang/pl.txt"),
        "tr" => include_str!("lang/tr.txt"),
        _ => return None,
    })
}

/// Loads a language (launcher.ini's `language`); "auto" or nothing follows English.
pub fn load(code: &str) {
    let mut code = code.trim().to_ascii_lowercase();
    if code.is_empty() || code == "auto" || !LANGUAGES.iter().any(|(c, _)| *c == code) {
        code = "en".into();
    }
    let mut map = HashMap::new();
    if let Some(text) = text_for(&code) {
        let unescape = |s: &str| s.replace("\\n", "\n");
        let mut pair: Vec<&str> = Vec::new();
        for line in text.lines().chain(std::iter::once("")) {
            if line.trim().is_empty() {
                if pair.len() >= 2 {
                    map.insert(unescape(pair[0]), unescape(pair[1]));
                }
                pair.clear();
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            pair.push(line);
        }
    }
    let mut s = state().write().unwrap();
    s.code = code;
    s.map = map;
}

pub fn code() -> String {
    state().read().unwrap().code.clone()
}

/// The text in the chosen language.
pub fn t(english: &str) -> String {
    state().read().unwrap().map.get(english).cloned().unwrap_or_else(|| english.to_owned())
}

/// The text in the chosen language with `{0}`, `{1}` ... filled in.
pub fn f(english: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut s = t(english);
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), &a.to_string());
    }
    s
}

const KEPT: [(&str, &str); 38] = [
    ("fps", "FPS"),
    ("amd", "AMD"),
    ("nvidia", "NVIDIA"),
    ("mb", "MB"),
    ("gpu", "GPU"),
    ("ok", "OK"),
    ("pc", "PC"),
    ("id", "ID"),
    ("dlss", "DLSS"),
    ("fsr", "FSR"),
    ("readme", "README"),
    ("xbox", "Xbox"),
    ("playstation", "PlayStation"),
    ("discord", "Discord"),
    ("github", "GitHub"),
    ("larp", "larp"),
    ("mangrove", "Mangrove"),
    ("dualsense", "DualSense"),
    ("fluxer", "Fluxer"),
    ("reflex", "Reflex"),
    ("darner", "Darner"),
    ("darners", "Darners"),
    ("hdr", "HDR"),
    ("dlaa", "DLAA"),
    ("rtx", "RTX"),
    ("gb", "GB"),
    ("ev", "EV"),
    ("cpu", "CPU"),
    ("hud", "HUD"),
    ("hd", "HD"),
    ("vram", "VRAM"),
    ("nis", "NIS"),
    ("cas", "CAS"),
    ("f", "F"),
    ("reshade", "ReShade"),
    ("sweetfx", "SweetFX"),
    ("ignition", "Ignition"),
    ("gta", "GTA"),
];

/// A label written in capitals ("GAME FOLDER") in sentence case ("Game folder"); text already in mixed
/// case is left as it is (`L.Sentence`; German's noun capitals are left out of this port).
pub fn sentence(s: &str) -> String {
    let lower = s.chars().any(char::is_lowercase);
    let letters = s.chars().any(char::is_alphabetic);
    if s.is_empty() || lower || !letters {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let (mut i, mut word) = (0, 0);
    while i < chars.len() {
        if !chars[i].is_alphabetic() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && chars[j].is_alphabetic() {
            j += 1;
        }
        let w: String = chars[i..j].iter().collect();
        if let Some((_, k)) = KEPT.iter().find(|(a, _)| a.eq_ignore_ascii_case(&w)) {
            out.push_str(k);
        } else {
            let lw = w.to_lowercase();
            if word == 0 {
                let mut cs = lw.chars();
                if let Some(c0) = cs.next() {
                    out.extend(c0.to_uppercase());
                    out.push_str(cs.as_str());
                }
            } else {
                out.push_str(&lw);
            }
        }
        word += 1;
        i = j;
    }
    out
}
