//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    fn host(&self) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        // Anisotropic point with one tap reads one texel: a point sampler. As an anisotropic one the host
        // smooths it (skuza-oss/vodka 951d032, from larp-more-better).
        let one_tap = self.mag == 2 && self.min == 2 && self.anisotropy <= 1 && one_tap_point();
        let aniso = !one_tap && (self.mag >= 2 || self.min >= 2);
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            // with a point mip filter: MIN_MAG_ANISOTROPIC_MIP_POINT where the device takes it
            host_filter(0x55 ^ u32::from(self.mip == 1))
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.address[2] as i32),
            MipLODBias: self.bias,
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: self.min_lod,
            // Without a mip filter the console samples mip 0 only.
            MaxLOD: if self.mip == 0 {
                self.min_lod
            } else {
                self.max_lod
            },
        }
    }
}

/// The host's level bias for the console description's two, its LOD bias
/// (word 11) and its secondary LOD bias (word 12): their sum, within what
/// the host takes. `LARP_SAMPLER_SECOND_BIAS=0` leaves the second out, as
/// before.
///
/// The console's sampler has both: `LOD_BIAS` (signed 5.8) and
/// `LOD_BIAS_SEC` (signed 1.4), each added to the computed level. The second
/// holds no more than -2 to 1.9375, so a larger one stops there as the
/// hardware's field does. A word that is no number is no bias.
///
/// The second is where the title puts the bias of its upscaler (`log2` of
/// the render size over the output's: -1.58 at two thirds, -2 at half).
/// Left out, every texture is sampled as the render size would sample it,
/// one or two levels coarser than the title asks, and the upscaler has less
/// to work with. Ported from larp-frontier 6d88d32 (by way of larp-xmem
/// 255065e and a fork of the GitHub larp project, 6c72989).
fn level_bias(first: f32, second: f32) -> f32 {
    /// `LOD_BIAS_SEC`'s range: six bits, four of them fraction; its low end
    /// is the console's, whose render sizes never go under half. The
    /// layer's (a third: -2.58) are taken as the title asks, to -4.
    const SECOND: (f32, f32) = (-4.0, 31.0 / 16.0);
    let number = |v: f32| if v.is_finite() { v } else { 0.0 };
    let second = if second_bias_on() { number(second).clamp(SECOND.0, SECOND.1) } else { 0.0 };
    (number(first) + second).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
}

/// The title's upscaler bias after the layer's correction: `fix` levels added to
/// a negative second bias, never past 0. The title's bias is the AMD formula,
/// `log2(render / output) - 1` (-2 at half, -1.585 at two thirds), one level
/// sharper than the render size's own (`log2(render / output)`, -1 at half).
/// It is what the console samples with: the title writes it into the sampler's
/// `LOD_BIAS_SEC` for its own FidelityFX upscaler, and the hardware adds it. So
/// no correction is the default on every card (12-15); `fix` = 1 gives the
/// render size's own bias, a level softer than the console's picture, and saves
/// no card memory (the texture streamer's levels follow the render or output
/// size, [`crate::dlss`]'s `set_stream_scale`, not the samplers' bias). A second
/// bias of 0 (no upscaler bias asked) is left alone.
fn corrected_second(second: f32, fix: f32) -> f32 {
    if second < 0.0 && fix.is_finite() && fix != 0.0 { (second + fix).min(0.0) } else { second }
}

/// `LARP_MIP_SECOND_FIX`: the levels [`corrected_second`] adds (0, none, unset:
/// the console's bias, the launcher's default on every card since 12-15; `1`,
/// given to cards under 11.5 GB until then, is now only a player's choice),
/// while DLSS upscales: under FSR and the title's own upscaler the title's bias
/// always stays.
fn second_fix_now() -> f32 {
    match crate::dlss::upscaler() {
        crate::dlss::DLSS | crate::dlss::DLSS_RR => second_fix(),
        _ => 0.0,
    }
}

fn second_fix() -> f32 {
    static FIX: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *FIX.get_or_init(|| {
        let v = std::env::var("LARP_MIP_SECOND_FIX").ok().and_then(|t| t.trim().parse::<f32>().ok());
        let fix = v.filter(|v| v.is_finite()).map_or(0.0, |v| v.clamp(0.0, 2.0));
        tracing::info!(
            fix,
            "samplers: under DLSS the title's upscaler texture bias gets {fix} levels added (LARP_MIP_SECOND_FIX; 0, \
             the default, is the bias the console samples with)"
        );
        fix
    })
}

/// `LARP_SAMPLER_SECOND_BIAS`: on unless `0`.
fn second_bias_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SAMPLER_SECOND_BIAS").map_or(true, |v| v.trim() != "0"))
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    let mut bias = level_bias(f(11), corrected_second(f(12), second_fix_now()));
    let mipped = words[3] == 2 && (words[2] == 1 || words[2] == 3);
    if mipped {
        probe(f(11), f(12));
        let extra = upscale_bias();
        if extra != 0.0 && f(12) == 0.0 {
            bias = (bias + extra).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
        }
    }
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias,
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host()
}


/// The last step for every sampler the title makes in a heap (both forms, the
/// host's description and the console's): notes each kind of filter and
/// anisotropy the title asks for once, and raises anisotropy with
/// `LARP_ANISO=<2-16>`: an anisotropic sampler of 2 or more samples gets at
/// least that many, and with `LARP_ANISO_TRILINEAR=1` a plain mipmapped trilinear one
/// (no comparison, more than one level) is made anisotropic with that many.
/// What a PC driver's "force 16x" does, for heap samplers only: the samplers
/// a shader declares itself are part of its pipeline and are left as the
/// title has them (changing them would make every pipeline again).
pub(crate) fn finish(mut d: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    // A description in the host's own terms may ask for anisotropy with a point mip filter.
    d.Filter = D3D12_FILTER(host_filter(d.Filter.0 as u32) as i32);
    let f = d.Filter.0 as u32;
    let reduction = (f >> 7) & 3;
    let aniso = f & 0x40 != 0;
    probe_kind(f, if aniso { d.MaxAnisotropy } else { 0 });
    let n = aniso_floor();
    if n > 1 {
        if aniso && d.MaxAnisotropy >= 2 {
            // 1 is left: the title's anisotropic samplers held to one sample (vis2 12-12 saw
            // 1, 2, 4, 8 and 16) may be atlas or page reads where a wider footprint bleeds.
            d.MaxAnisotropy = d.MaxAnisotropy.max(n);
        } else if aniso_trilinear() && f & 0x7f == 0x15 && reduction == 0 && d.MaxLOD > d.MinLOD {
            d.Filter = D3D12_FILTER(0x55);
            d.MaxAnisotropy = n;
        }
    }
    d
}

/// Whether the device takes `MIN_MAG_ANISOTROPIC_MIP_POINT` (D3D12_OPTIONS19
/// `AnisoFilterWithPointMipSupported`): set once, right after the device is made
/// ([`probe_point_mip`]). Unset (tests, a device not probed): no.
static POINT_MIP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Asks the device whether it takes anisotropy with a point mip filter, and says once
/// which filter the console's anisotropic samplers with a point mip filter get in this run.
pub(crate) fn probe_point_mip(device: &ID3D12Device) {
    let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    // SAFETY: a live device and an out struct of the size given.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS19, (&raw mut o).cast(), size_of_val(&o) as u32)
    };
    let on = asked.is_ok() && o.AnisoFilterWithPointMipSupported.as_bool();
    if POINT_MIP.set(on).is_ok() {
        if on {
            tracing::info!(
                "samplers: anisotropic with a point mip filter as MIN_MAG_ANISOTROPIC_MIP_POINT, as the console \
                 (the device takes it)"
            );
        } else {
            tracing::info!(
                options19 = asked.is_ok(),
                "samplers: anisotropic with a point mip filter as ANISOTROPIC, linear between mips (the device \
                 does not take MIN_MAG_ANISOTROPIC_MIP_POINT)"
            );
        }
    }
}

/// `filter` as the device takes it: `MIN_MAG_ANISOTROPIC_MIP_POINT` (0x54, with any
/// comparison or reduction bits) stays where the device takes it and becomes
/// `ANISOTROPIC` (0x55, linear mip) elsewhere; every other filter is left.
pub(crate) fn host_filter(filter: u32) -> u32 {
    point_mip_filter(filter, POINT_MIP.get().copied().unwrap_or(false))
}

fn point_mip_filter(filter: u32, supported: bool) -> u32 {
    if filter & 0x7f == 0x54 && !supported { filter | 1 } else { filter }
}

/// `LARP_ANISO_ONE_TAP=1` (off): an anisotropic point sampler of one tap stays a point sampler.
fn one_tap_point() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_ANISO_ONE_TAP").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_ANISO`: 2 to 16 (0 or unset: the title's own).
fn aniso_floor() -> u32 {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("LARP_ANISO").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0).min(16);
        if n > 1 {
            tracing::info!(
                at_least = n,
                trilinear_too = aniso_trilinear(),
                "samplers: anisotropic filtering raised (LARP_ANISO, LARP_ANISO_TRILINEAR)"
            );
        }
        n
    })
}

/// `LARP_ANISO_TRILINEAR=1`.
fn aniso_trilinear() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_ANISO_TRILINEAR").is_ok_and(|v| v.trim() == "1"))
}

/// Each (filter, anisotropy) the title's heap samplers ask for, noted once
/// (the first 32 kinds), with how many samplers were made by then.
fn probe_kind(filter: u32, anisotropy: u32) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static MADE: AtomicU64 = AtomicU64::new(0);
    static SEEN: std::sync::Mutex<Vec<(u32, u32)>> = std::sync::Mutex::new(Vec::new());
    let made = MADE.fetch_add(1, Relaxed) + 1;
    let Ok(mut seen) = SEEN.lock() else { return };
    if seen.len() < 32 && !seen.contains(&(filter, anisotropy)) {
        seen.push((filter, anisotropy));
        tracing::info!(
            filter = format_args!("{filter:#x}"),
            anisotropy,
            samplers_made = made,
            "samplers: a kind of heap sampler the title asks for (filter 0x55 anisotropic, 0x15 trilinear, \
             0x14 bilinear; +0x80 comparison)"
        );
    }
}

/// The upscaler's bias the layer adds (`LARP_MIP_BIAS`), as f32 bits:
/// `auto` takes `log2` of the render width over the output's at the
/// title's frame reset ([`upscaled`]); a number is taken as it is; unset or
/// `0` none. Added only to mipmapped bilinear or anisotropic samplers the
/// title gave no secondary (upscaler) bias of its own.
static UPSCALE_BIAS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn mode() -> Option<Option<f32>> {
    static MODE: std::sync::OnceLock<Option<Option<f32>>> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_MIP_BIAS").ok().as_deref().map(str::trim) {
        Some(t) if t.eq_ignore_ascii_case("auto") => Some(None),
        Some(t) => t.parse::<f32>().ok().filter(|v| v.is_finite() && *v != 0.0).map(Some),
        None => None,
    })
}

/// The title's render and output widths at its frame reset.
pub fn upscaled(render: i32, output: i32) {
    let bias = match mode() {
        Some(Some(v)) => v,
        Some(None) if render > 0 && output > 0 && render < output => (render as f32 / output as f32).log2(),
        _ => 0.0,
    };
    let was = UPSCALE_BIAS.swap(bias.to_bits(), std::sync::atomic::Ordering::Relaxed);
    if was != bias.to_bits() {
        tracing::info!(render, output, bias, "samplers: the layer's upscaler mip bias (LARP_MIP_BIAS)");
    }
}

fn upscale_bias() -> f32 {
    f32::from_bits(UPSCALE_BIAS.load(std::sync::atomic::Ordering::Relaxed))
}

/// Says (info) each new pair of the title's biases on mipmapped samplers,
/// with how many such samplers were made, for telling whether its upscaler
/// bias reaches them.
fn probe(first: f32, second: f32) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    static MADE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    MADE[usize::from(second != 0.0)].fetch_add(1, Relaxed);
    let pair = u64::from(first.to_bits()) << 32 | u64::from(second.to_bits());
    if LAST.swap(pair, Relaxed) != pair {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 40 {
            tracing::info!(
                first,
                second,
                without = MADE[0].load(Relaxed),
                with = MADE[1].load(Relaxed),
                "samplers: a mipmapped sampler with the title's biases (second: its upscaler's)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{console, corrected_second, level_bias};

    #[test]
    fn finish_leaves_samplers_alone_without_the_switch() {
        use windows::Win32::Graphics::Direct3D12::{D3D12_FILTER, D3D12_SAMPLER_DESC};
        let d = D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(0x55), MaxAnisotropy: 4, MaxLOD: 15.0, ..Default::default() };
        let out = super::finish(d);
        assert_eq!((out.Filter.0, out.MaxAnisotropy), (0x55, 4));
        let t = D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(0x15), MaxAnisotropy: 1, MaxLOD: 15.0, ..Default::default() };
        assert_eq!(super::finish(t).Filter.0, 0x15);
    }

    #[test]
    fn anisotropy_with_a_point_mip_filter_only_where_the_device_takes_it() {
        use super::point_mip_filter;
        // MIN_MAG_ANISOTROPIC_MIP_POINT, its comparison, minimum and maximum forms
        for f in [0x54, 0xd4, 0x154, 0x1d4] {
            assert_eq!(point_mip_filter(f, true), f);
            assert_eq!(point_mip_filter(f, false), f | 1);
        }
        // anything else is left
        for f in [0x55, 0xd5, 0x15, 0x14, 0x0, 0x94] {
            assert_eq!(point_mip_filter(f, false), f);
        }
        // A console description, anisotropic bilinear with a point mip filter: ANISOTROPIC as
        // before on a device not probed, and what the device takes on one that was (a test
        // of the process that draws through a title list makes the device and probes it).
        let mut words = [0u32; 27];
        (words[1], words[2], words[3], words[13]) = (3, 3, 1, 8);
        let takes = super::POINT_MIP.get().copied().unwrap_or(false);
        assert_eq!(console(&words).Filter.0, if takes { 0x54 } else { 0x55 });
    }

    #[test]
    fn the_second_bias_fix_moves_the_amd_formula_to_the_render_sizes_own() {
        assert_eq!(corrected_second(-2.0, 1.0), -1.0);
        assert!((corrected_second(-1.585, 1.0) + 0.585).abs() < 1e-6);
        // Never past 0, and an unasked (0) or positive bias is left.
        assert_eq!(corrected_second(-0.4, 1.0), 0.0);
        assert_eq!(corrected_second(0.0, 1.0), 0.0);
        assert_eq!(corrected_second(1.5, 1.0), 1.5);
        // No fix, no change; a non-number fix is none.
        assert_eq!(corrected_second(-2.0, 0.0), -2.0);
        assert_eq!(corrected_second(-2.0, f32::NAN), -2.0);
    }

    /// A console description with these two bias words and nothing else.
    fn described(first: f32, second: f32) -> [u32; 27] {
        let mut words = [0u32; 27];
        words[11] = first.to_bits();
        words[12] = second.to_bits();
        words
    }

    #[test]
    fn the_secondary_bias_reaches_the_host_sampler() {
        // As the title writes its upscaler's bias: the second word alone.
        assert_eq!(console(&described(0.0, -2.0)).MipLODBias, -2.0);
        assert_eq!(console(&described(0.0, -1.585)).MipLODBias, -1.585);
        assert_eq!(console(&described(0.0, 0.0)).MipLODBias, 0.0);
        // The first alone, as before, and the two together.
        assert_eq!(console(&described(0.5, 0.0)).MipLODBias, 0.5);
        assert_eq!(console(&described(0.5, -1.5)).MipLODBias, -1.0);
    }

    #[test]
    fn a_bias_stays_within_what_the_hardware_and_the_host_take() {
        assert_eq!(level_bias(0.0, -2.585), -2.585);
        assert_eq!(level_bias(0.0, -5.0), -4.0);
        assert_eq!(level_bias(0.0, 3.0), 1.9375);
        assert_eq!(level_bias(-15.0, -2.0), -16.0);
        assert_eq!(level_bias(15.0, 1.0), 15.99);
        assert_eq!(level_bias(f32::NAN, -2.0), -2.0);
        assert_eq!(level_bias(0.5, f32::INFINITY), 0.5);
    }
}
