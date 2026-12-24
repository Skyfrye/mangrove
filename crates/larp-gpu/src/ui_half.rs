//! The title's interface targets at half size (`LARP_UI_HALF=1`, off by
//! default).
//!
//! With an output other than 4K the title presents its interface as a plane of
//! its own (`crate::planes`), 3840x2160 whatever the output: two RGBA8
//! textures, render targets with unordered access, 33 MB each. With the switch
//! on, on a card short of memory (`crate::cardmem::share_pool`) and with an
//! output of at most 1920x1080, their host copies are made 1920x1080, and the
//! viewports and scissors of the draws into them are halved (the title sets
//! them for 3840x2160). The present stretches a plane of any size over the
//! window.
//!
//! What it costs: the present's linear stretch of the 4K plane to 1080p
//! averages four texels, so the interface is supersampled there now; drawn at
//! 1080p its edges are not.
//!
//! The depth target drawn with them keeps its size: a draw's halved viewport
//! uses its top left quarter, colour and depth alike.
//!
//! The idea and the sizes are from MorizBrasco/amer
//! `crates/larp-gpu/src/ui_half.rs`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{D3D12_VIEWPORT, ID3D12Resource};
use windows::core::Interface;

use crate::object::This;

/// The size the title makes them, and the size their host copies get.
const FULL: (u64, u32) = (3840, 2160);
pub(crate) const HALF: (u64, u32) = (1920, 1080);

/// RGBA8 UNORM.
const FORMAT: u32 = 28;
/// Render target and unordered access, of the target, depth and unordered
/// flags (7).
const TARGET_UNORDERED: u32 = 5;

/// `LARP_UI_HALF=1`.
fn switched_on() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("LARP_UI_HALF").is_some_and(|v| v == "1"));
    *ON
}

/// Whether a title texture is one of the interface targets by its description.
fn is_interface(width: u64, height: u32, format: u32, flags: u32, mips: u16) -> bool {
    (width, height) == FULL && format == FORMAT && flags & 7 == TARGET_UNORDERED && mips == 1
}

/// Whether the host copy of a title texture (its host description; `at`: its
/// title address, none for a texture object of its own) is made half size.
pub(crate) fn wanted_now(
    width: u64,
    height: u32,
    format: u32,
    flags: u32,
    mips: u16,
    at: usize,
) -> bool {
    if !switched_on() || !is_interface(width, height, format, flags, mips) {
        return false;
    }
    let shares = crate::cardmem::share_pool();
    let fits = crate::output_mode::fits(HALF.0 as u32, HALF.1);
    let wanted = at == 0 && shares && fits;
    if !wanted {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                at = format_args!("{at:#x}"),
                card_short_of_memory = shares,
                output_fits_1080p = fits,
                "interface targets: LARP_UI_HALF=1, but a 3840x2160 one is made as it is (said once)"
            );
        });
    }
    wanted
}

/// The halved host textures (their addresses; 0: a free place). The title has
/// two; one is taken out when it is dropped, so a later texture at its address
/// is not taken for it.
static HALVED: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];
/// Whether any was ever halved.
static ANY: AtomicBool = AtomicBool::new(false);

/// Whether there is room to note another: asked before one is made half size.
pub(crate) fn room() -> bool {
    HALVED.iter().any(|h| h.load(Ordering::Relaxed) == 0)
}

/// `texture` was made half size.
pub(crate) fn halved(texture: &ID3D12Resource) {
    let at = texture.as_raw() as usize;
    let noted = HALVED.iter().any(|h| {
        h.compare_exchange(0, at, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    });
    ANY.store(true, Ordering::Release);
    static SAID: AtomicUsize = AtomicUsize::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::info!(
            noted,
            "interface targets: a 3840x2160 one is made 1920x1080 (LARP_UI_HALF; a card short of memory and a \
             1080p output)"
        );
    }
}

/// A host texture is dropped.
pub(crate) fn gone(texture: &ID3D12Resource) {
    if ANY.load(Ordering::Acquire) {
        let at = texture.as_raw() as usize;
        for h in &HALVED {
            let _ = h.compare_exchange(at, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }
}

/// Whether `texture` is a halved host copy.
pub(crate) fn is_halved(texture: &ID3D12Resource) -> bool {
    ANY.load(Ordering::Acquire) && {
        let at = texture.as_raw() as usize;
        HALVED.iter().any(|h| h.load(Ordering::Acquire) == at)
    }
}

/// Whether title resource `this` has a halved host copy.
fn halved_title(this: This) -> bool {
    crate::resource::host_resource(this).is_some_and(is_halved)
}

/// Whether a title's copy between `dst` and `src` must not be recorded: one of
/// them is halved and the other not, so the host's sizes differ from the
/// title's (`boxed`: it names a region, in the title's 4K coordinates, which a
/// halved source or destination does not hold either). The first few are
/// logged.
pub(crate) fn copy_refused(dst: This, src: This, boxed: bool) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let (to, from) = (halved_title(dst), halved_title(src));
    let refused = to != from || (to && boxed);
    if refused {
        said("a copy to or from a halved target was skipped", [to, from]);
    }
    refused
}

/// Something other than a draw or the present touches a halved target: the
/// first few of each kind are logged.
pub(crate) fn said(what: &'static str, [to, from]: [bool; 2]) {
    static SAID: AtomicUsize = AtomicUsize::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            halved_destination = to,
            halved_source = from,
            "interface targets: {what}"
        );
    }
}

/// A view of host texture `texture` is made for the title's shaders.
pub(crate) fn viewed(texture: &ID3D12Resource, unordered: bool) {
    if !is_halved(texture) {
        return;
    }
    static SAID: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    if !SAID[usize::from(unordered)].swap(true, Ordering::Relaxed) {
        tracing::info!(
            unordered,
            "interface targets: a halved one has a view made for the title's shaders (one reading or writing it by \
             texel would see a quarter)"
        );
    }
}

/// The depth target last bound with a halved colour target (its address).
static DEPTH_WITH: AtomicUsize = AtomicUsize::new(0);

/// The title bound its targets: `half`, the first colour one is halved;
/// `colour`, there is a colour one. What the depth target does with the halved
/// ones is logged once each.
pub(crate) fn bound(half: bool, colour: bool, depth: Option<&ID3D12Resource>) {
    let Some(depth) = depth.filter(|_| ANY.load(Ordering::Acquire)) else {
        return;
    };
    let at = depth.as_raw() as usize;
    if half {
        DEPTH_WITH.store(at, Ordering::Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            // SAFETY: a live resource.
            let d = unsafe { depth.GetDesc() };
            tracing::info!(
                width = d.Width,
                height = d.Height,
                "interface targets: a halved one is drawn with a depth target"
            );
        }
    } else if !colour && DEPTH_WITH.load(Ordering::Relaxed) == at {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "interface targets: a draw without colour into the depth target of the halved ones, with the title's \
                 4K viewport (a mask written there would be off by two)"
            );
        }
    }
}

/// A viewport of the 4K target on the half copy.
pub(crate) fn viewport(v: &D3D12_VIEWPORT) -> D3D12_VIEWPORT {
    D3D12_VIEWPORT {
        TopLeftX: v.TopLeftX * 0.5,
        TopLeftY: v.TopLeftY * 0.5,
        Width: v.Width * 0.5,
        Height: v.Height * 0.5,
        ..*v
    }
}

/// A scissor or a clear's rectangle of the 4K target on the half copy: every
/// pixel it touched is still touched (rounded out).
pub(crate) fn scissor(r: &RECT) -> RECT {
    RECT {
        left: r.left.div_euclid(2),
        top: r.top.div_euclid(2),
        right: r.right.div_euclid(2) + r.right.rem_euclid(2),
        bottom: r.bottom.div_euclid(2) + r.bottom.rem_euclid(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_interface_targets_match() {
        assert!(is_interface(3840, 2160, 28, 5, 1));
        // Depth, sRGB, no unordered access, mips, another size.
        assert!(!is_interface(3840, 2160, 19, 2, 1));
        assert!(!is_interface(3840, 2160, 29, 1, 1));
        assert!(!is_interface(3840, 2160, 28, 1, 1));
        assert!(!is_interface(3840, 2160, 28, 5, 2));
        assert!(!is_interface(1920, 1080, 28, 5, 1));
    }

    #[test]
    fn the_4k_viewport_and_scissors_land_on_the_half_copy() {
        let full = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let half = viewport(&full);
        assert_eq!(
            (
                half.TopLeftX,
                half.TopLeftY,
                half.Width,
                half.Height,
                half.MaxDepth
            ),
            (0.0, 0.0, 1920.0, 1080.0, 1.0)
        );
        // A part of the 4K target, however small, is halved too.
        let part = viewport(&D3D12_VIEWPORT {
            TopLeftX: 100.0,
            TopLeftY: 200.0,
            Width: 400.0,
            Height: 300.0,
            ..full
        });
        assert_eq!(
            (part.TopLeftX, part.TopLeftY, part.Width, part.Height),
            (50.0, 100.0, 200.0, 150.0)
        );
        let r = scissor(&RECT {
            left: 101,
            top: 7,
            right: 3001,
            bottom: 2160,
        });
        assert_eq!((r.left, r.top, r.right, r.bottom), (50, 3, 1501, 1080));
        // The largest rectangle a title may set does not wrap.
        let all = scissor(&RECT {
            left: 0,
            top: 0,
            right: i32::MAX,
            bottom: i32::MAX,
        });
        assert_eq!(all.right, i32::MAX / 2 + 1);
    }
}
