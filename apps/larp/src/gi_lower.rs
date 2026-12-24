//! `LARP_GI_LOWER=1` (off unless the tester profile sets it): global illumination turned back down
//! from Ultra costs what the lower level costs.
//!
//! The title's setup of its screen probes (title+0x1EE_7BC0, run again at each change of the level)
//! sizes their buffers by the smaller of the level's own probe spacing and the smallest one set up
//! before (title+0x6B4_DC88, 32 pixels at the start; the levels have 32, 32, 32 and, Ultra, 8). One
//! visit to Ultra so leaves every lower level with buffers for 16 times the probes it places, and its
//! filters run over all of them until the game is restarted. With this the setup takes the level's own
//! spacing, as it does in a session that never had Ultra. A session that stays at one level, or only
//! goes up, is not changed.
//!
//! The place and the seven bytes are VODKA's (skuza-oss/vodka v0.9.0, GPL-3.0, crates/larp-game).

/// The image whose code this is (`crate::audiodry`'s too).
const BUILD: &str = crate::audiodry::BUILD;
/// `cmp r15d, esi; cmovae r15d, esi`: r15 the smallest spacing so far, esi the level's.
const SPACING: usize = 0x1EE_805E;
const SMALLEST: [u8; 7] = [0x41, 0x39, 0xF7, 0x44, 0x0F, 0x43, 0xFE];
/// `mov r15d, esi; nop`: the level's own.
const OWN: [u8; 7] = [0x41, 0x89, 0xF7, 0x0F, 0x1F, 0x40, 0x00];

fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    if blake3_hex != BUILD || !asked(std::env::var("LARP_GI_LOWER").ok().as_deref()) {
        return;
    }
    // SAFETY: this exact image's (its hash) code, mapped at `base`, run by no thread yet;
    // `patch_bytes` checks the bytes it replaces.
    match unsafe { larp_loader::callhook::patch_bytes(base + SPACING, &SMALLEST, &OWN) } {
        Ok(()) => tracing::info!(
            "global illumination: a level's probe buffers are sized for that level, also after Ultra (LARP_GI_LOWER=0: as the title has it)"
        ),
        Err(e) => tracing::warn!("global illumination: probe buffers stay sized for the highest level seen: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_only_when_asked() {
        assert!(asked(Some("1")) && asked(Some(" 1 ")));
        assert!(!asked(None) && !asked(Some("")) && !asked(Some("0")));
    }
}
