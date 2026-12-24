//! Indoor light without ray tracing (`LARP_INDOOR_LIGHT`, the menu's "Indoor
//! light"; off unless asked).
//!
//! Where the title's rays find nothing (ray tracing off, or a card without it:
//! `crate::rt::builds_none`), the program that resolves the diffuse light of
//! its screen probes leaves the sky's light outdoors and nothing indoors: rooms
//! are black where no lamp or sun reaches. Right after that program the light
//! is raised to an estimate made from the frame itself: what the visible
//! surfaces send out (the title keeps it for its own screen traces, the frame
//! before) is averaged in cells, and every point gets the mean of the cells
//! weighted by the share of its surroundings they cover, as a directional value
//! (first-order harmonics), darkened in creases. The fog of a room is lit by
//! the same probes, so it is held to the light around it. What is off screen is
//! assumed to send out what is on it, with a slow mean of the last seconds.
//!
//! Glossy floors and glass have the same fault: a reflection ray that finds
//! nothing gets the sky's light, so indoors floors turn blue and grainy and a
//! glass tank becomes a solid glowing box. While the option is on:
//! - solid surfaces: a fill of ours runs in place of the program that gives
//!   that answer. Those rays get the light around, and the screen-space march
//!   writes what it finds over it.
//! - see-through surfaces: after the program, the answer is turned to the light
//!   around, so what is behind shows. By the share of open sky on screen it
//!   stays the sky's: out of doors glass still mirrors it.
//! Water keeps the sky. `LARP_INDOOR_LIGHT_SKY=1` leaves all of it to the title.
//!
//! The method is from Darner (TrustNo1 and contributors, GPL-3.0-or-later), as
//! carried by the AURA port. Ours is cut down for slow cards: 80x45 points from
//! 32x18 cells (2 million pairs, not 33 million), depth and points loaded once
//! per 8x8 group, sky pixels skipped, 8 crease samples, one pass down each
//! column of the fog. Mirrors and particles stay the title's.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Parts of the title's light programs: none, then the three followed.
pub(crate) const NONE: u8 = 0;
/// Resolves the diffuse light.
pub(crate) const RESOLVE: u8 = 1;
/// Keeps the light visible surfaces send out.
pub(crate) const RADIANCE: u8 = 2;
/// Adds the lamps' light to what the air scatters.
pub(crate) const AIR: u8 = 3;
/// Gives a reflection ray that found nothing the sky's light ([`sky_pass`]).
pub(crate) const MISS: u8 = 4;
/// Our pass after [`MISS`] for see-through surfaces: no program of the title's.
pub(crate) const GLASS: u8 = 5;

/// Where each program writes its image (and the resolve reads the depth): root
/// parameter and place in its table, in dwords.
pub(crate) const RESOLVE_LIGHT: (u8, u32) = (1, 176);
pub(crate) const RESOLVE_DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE_LIGHT: (u8, u32) = (1, 16);
pub(crate) const AIR_LIGHT: (u8, u32) = (1, 32);
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);

/// The programs' names as length and polynomial hash: nothing of the title's,
/// its program names included, is kept in our source.
const NAMES: [(u8, usize, u64); 3] = [
    (RESOLVE, 31, 0xF917_60D0_9E1B_E54D),
    (RADIANCE, 27, 0xBA1F_7BE3_9D9E_F11E),
    (AIR, 41, 0x679A_F7A2_C0C9_AF57),
];
/// [`MISS`]'s name, the same way; eight hex digits and `_` follow it.
const MISS_NAME: (usize, u64) = (11, 0x3342_8CD1_26A0_2D00);
const BASE: u64 = 0x0000_0100_0000_01B3;

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |h, &b| h.wrapping_mul(BASE).wrapping_add(u64::from(b)))
}

/// Whether `bytes` hold a text of `len` bytes hashing to `want` with `then`
/// true of what follows it.
fn holds(bytes: &[u8], len: usize, want: u64, then: impl Fn(&[u8]) -> bool) -> bool {
    if bytes.len() < len {
        return false;
    }
    let top = (1..len).fold(1u64, |p, _| p.wrapping_mul(BASE));
    let mut h = hash(&bytes[..len]);
    if h == want && then(&bytes[len..]) {
        return true;
    }
    for i in len..bytes.len() {
        h = h
            .wrapping_sub(u64::from(bytes[i - len]).wrapping_mul(top))
            .wrapping_mul(BASE)
            .wrapping_add(u64::from(bytes[i]));
        if h == want && then(&bytes[i + 1..]) {
            return true;
        }
    }
    false
}

/// A variant's hash: eight hex digits and `_`.
fn variant(rest: &[u8]) -> bool {
    rest.get(..9).is_some_and(|w| w[..8].iter().all(u8::is_ascii_hexdigit) && w[8] == b'_')
}

/// The part a compute program's container plays here ([`NONE`]: none).
pub(crate) fn role_of(container: &[u8]) -> u8 {
    match NAMES.iter().find(|(_, len, want)| holds(container, *len, *want, |_| true)) {
        Some((role, ..)) => *role,
        None if holds(container, MISS_NAME.0, MISS_NAME.1, variant) => MISS,
        None => NONE,
    }
}

/// What we do at a dispatch of the [`MISS`] program, whose first root constant
/// `layer` says whose rays they are (0 solid surfaces, 1 see-through ones, then
/// water): [`MISS`], our fill in its place; [`GLASS`], our pass after it;
/// [`NONE`], nothing.
pub(crate) fn sky_pass(layer: Option<u32>) -> u8 {
    static KEPT: OnceLock<bool> = OnceLock::new();
    let kept = *KEPT.get_or_init(|| std::env::var("LARP_INDOOR_LIGHT_SKY").is_ok_and(|v| v.trim() == "1"));
    match layer {
        _ if kept => NONE,
        Some(0) => MISS,
        Some(1) => GLASS,
        _ => NONE,
    }
}

/// The share of the estimate, as `f32` bits; 0: off.
static SHARE: AtomicU32 = AtomicU32::new(0);

/// The option's value (`None`, 0 or anything not finite: off).
pub fn ask(value: Option<f64>) {
    let share = value.filter(|v| v.is_finite() && *v > 0.0).map_or(0.0, |v| v.min(2.0) as f32);
    if SHARE.swap(share.to_bits(), Relaxed) != share.to_bits() && share > 0.0 {
        tracing::info!(share, "indoor light: on (it runs only where the title's rays find nothing)");
    }
}

fn share() -> f32 {
    f32::from_bits(SHARE.load(Relaxed))
}

/// Whether dispatches are to be followed now: asked for, and no ray of the
/// title's finds anything.
pub(crate) fn active() -> bool {
    share() > 0.0 && crate::rt::builds_none()
}

/// How it stands, for the menu.
pub fn status() -> String {
    if share() == 0.0 {
        String::new()
    } else if !crate::rt::builds_none() {
        "does nothing while ray tracing runs".to_owned()
    } else if PASSES.load(Relaxed) == 0 {
        "waiting for the game's lighting".to_owned()
    } else {
        "running".to_owned()
    }
}

/// Passes recorded, per part, for the log.
static PASSES: AtomicU64 = AtomicU64::new(0);
static BY_ROLE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0, flags=DESCRIPTORS_VOLATILE)), UAV(u1), UAV(u2)"
// Fine cells the light is kept in, and the 2x2 blocks of them the points gather.
#define CX 64
#define CY 36
#define SX 32
#define SY 18
#define SUPERS (SX * SY)
// cells: the fine cells' light; at MEAN the slow mean (a > 0 once kept); from
// SUP on, two a block: where it is (xyz, area) and its light.
#define MEAN (CX * CY)
#define SUP (CX * CY + 1)
#define PX 80
#define PY 45
// points: four a point (red, green, blue as mean and direction; its depth), then
// READY (x: a gather has run; y: the share of open sky on screen, smoothed).
#define READY (PX * PY * 4)

cbuffer Set : register(b0) {
    uint width; uint height; float level; float follow;
    float strength; float radius; float air; float most;
};
static const float NEAR = 0.1;
static const float TAN_Y = 0.45;
static const float LEAST_LIGHT = 0.03;
static const float MEAN_SHARE = 0.2;
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

Texture2D<float> depth : register(t0);
RWStructuredBuffer<float4> cells : register(u1);
RWStructuredBuffer<float4> points : register(u2);

// The depth at a texel as metres away (the depth is reversed: 0 is the sky).
float view_z(int2 p) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(width, height) - 1), 0));
    return min(NEAR / max(d, 1e-7), 1000.0);
}
// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 position(int2 p, float z) {
    float2 size = float2(width, height);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * TAN_Y * size.x / size.y * z, -ndc.y * TAN_Y * z, z);
}
float3 finite(float3 c) {
    return any(isnan(c)) || any(isinf(c)) ? float3(0, 0, 0) : max(c, 0.0);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = finite(radiance[p]);
        // Lamps and glints count, but not for everything.
        sum += c / max(1.0, dot(c, LUMA) / 20.0);
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}

groupshared float3 part[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void mean(uint gi : SV_GroupIndex) {
    float3 sum = 0;
    for (uint i = gi; i < CX * CY; i += 64) sum += cells[i].rgb;
    part[gi] = sum;
    GroupMemoryBarrierWithGroupSync();
    if (gi != 0) return;
    float3 all = 0;
    for (uint k = 0; k < 64; k++) all += part[k];
    float4 was = cells[MEAN];
    float3 now = all / (CX * CY);
    cells[MEAN] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 6, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 where = 0, light = 0;
    float area = 0;
    for (uint k = 0; k < 4; k++) {
        uint2 c = at.xy * 2 + uint2(k & 1, k >> 1);
        int2 p = int2((float2(c) + 0.5) * size / float2(CX, CY));
        float z = view_z(p);
        where += position(p, z);
        area += z * z;
        light += cells[c.y * CX + c.x].rgb;
    }
    uint i = SUP + (at.y * SX + at.x) * 2;
    cells[i] = float4(where, area) * 0.25;
    cells[i + 1] = float4(light * 0.25, 1.0);
}
#endif

#ifdef GATHER
groupshared float4 block_at[SUPERS];
groupshared float3 block_light[SUPERS];
[RootSignature(RS)]
[numthreads(8, 5, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    for (uint j = gi; j < SUPERS; j += 40) {
        block_at[j] = cells[SUP + j * 2];
        block_light[j] = cells[SUP + j * 2 + 1].rgb;
    }
    GroupMemoryBarrierWithGroupSync();
    if (cells[MEAN].a == 0.0) return;
    float2 size = float2(width, height);
    int2 q = int2((float2(at.xy) + 0.5) * size / float2(PX, PY));
    float z = view_z(q);
    float3 p = position(q, z);
    float r2 = 0.25 + 0.0025 * z * z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    [loop] for (uint i = 0; i < SUPERS; i++) {
        float4 c = block_at[i];
        float3 L = block_light[i];
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d * rsqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    float inv = 1.0 / max(whole, 1e-6);
    light *= inv;
    toward *= inv;
    uint at0 = (at.y * PX + at.x) * 4;
    points[at0] = float4(red * inv - light.r * toward, light.r);
    points[at0 + 1] = float4(green * inv - light.g * toward, light.g);
    points[at0 + 2] = float4(blue * inv - light.b * toward, light.b);
    points[at0 + 3] = float4(z, 0, 0, 0);
    if (at0 != 0) return;
    // How much of the screen is open sky (a block whose mean area is that of
    // points over 500 m), by one thread, smoothed over frames.
    float sky = 0;
    [loop] for (uint j = 0; j < SUPERS; j++) sky += block_at[j].w > 250000.0 ? 1.0 : 0.0;
    sky /= SUPERS;
    float4 was = points[READY];
    points[READY] = float4(1, was.x > 0.0 ? lerp(was.y, sky, 0.1) : sky, 0, 0);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
// The group's depths with a border of one, and the 4x4 points around it.
groupshared float tile_z[100];
groupshared float4 near_points[64];
groupshared float4 room;

float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID, uint gi : SV_GroupIndex, uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID) {
    float2 size = float2(width, height);
    float2 grid = float2(PX, PY);
    int2 corner = int2(group.xy) * 8;
    for (uint i = gi; i < 100; i += 64) {
        tile_z[i] = view_z(corner + int2(i % 10, i / 10) - 1);
    }
    // The first point any pixel of the group can ask for.
    int2 base = int2(floor((float2(corner) + 0.5) / size * grid - 0.75));
    if (gi < 16) {
        int2 q = clamp(base + int2(gi & 3, gi >> 2), int2(0, 0), int2(PX, PY) - 1);
        uint a = (q.y * PX + q.x) * 4;
        for (uint k = 0; k < 4; k++) near_points[gi * 4 + k] = points[a + k];
    }
    if (gi == 63) {
        float4 m = cells[MEAN];
        // Keep the title's light until a keep and a gather have run.
        room = float4(m.rgb, m.a > 0.0 && points[READY].x > 0.0 ? 1.0 : 0.0);
    }
    GroupMemoryBarrierWithGroupSync();
    if (room.a == 0.0 || at.x >= width || at.y >= height) return;

    int2 p = int2(at.xy);
    int t = (local.y + 1) * 10 + local.x + 1;
    float z = tile_z[t];
    // The sky keeps what the title gave it.
    if (z >= 999.0) return;
    float3 c = position(p, z);
    float3 l = position(p + int2(-1, 0), tile_z[t - 1]), r = position(p + int2(1, 0), tile_z[t + 1]);
    float3 u = position(p + int2(0, -1), tile_z[t - 10]), d = position(p + int2(0, 1), tile_z[t + 10]);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;

    // How open it is.
    float open = 1.0;
    float reach = min(radius * size.y / (2.0 * TAN_Y * z), 96.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && reach >= 1.5 && z < 100.0) {
        float sum = 0.0;
        // A spiral of 8 by the golden angle, turned per pixel.
        float2 turn;
        sincos(noise * 6.2831853, turn.y, turn.x);
        static const float2 spiral[8] = {
            float2(0.2500, 0.0000), float2(-0.3192, 0.2924), float2(0.0489, -0.5569), float2(0.4018, 0.5240),
            float2(-0.7381, -0.1305), float2(0.6988, -0.4446), float2(-0.2337, 0.8692), float2(-0.4461, -0.8589),
        };
        [unroll] for (int i = 0; i < 8; i++) {
            float2 s = spiral[i];
            int2 o = p + int2(round(float2(s.x * turn.x - s.y * turn.y, s.x * turn.y + s.y * turn.x) * reach));
            float3 v = position(o, view_z(o)) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * z - 0.005;
            sum += max(over, 0.0) * rsqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 0.25 * sum);
    }

    // Between the four points around, those at its own depth first; which four
    // is dithered a little.
    float2 g = (float2(p) + 0.5) / size * grid - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float total = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        int2 rel = clamp(q - base, int2(0, 0), int2(3, 3));
        uint s = (rel.y * 4 + rel.x) * 4;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(near_points[s + 3].x - z) / z);
        sr += w * near_points[s];
        sg += w * near_points[s + 1];
        sb += w * near_points[s + 2];
        total += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / total;
    float3 found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / total;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, room.rgb, MEAN_SHARE) * level * open;
    found = finite(max(found, LEAST_LIGHT * open));

    float3 was = finite(unpack(light[p]));
    // Blocks of other memory the probes held: magenta, violet, deep blue.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    // What the program left counts as far as it can be true.
    float cap = max(dot(found, LUMA) * most, 1e-6);
    was *= min(1.0, cap / max(dot(was, LUMA), 1e-6));
    light[p] = pack(max(was, found));
}
#endif

#ifdef FILL
RWTexture2D<float3> missed : register(u0);
// The reflection rays that found nothing get the light around, not the sky's.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void fill(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float4 m = cells[MEAN];
    missed[at.xy] = m.a > 0.0 ? m.rgb * level : 0.0;
}
#endif

#ifdef GLASS
RWTexture2D<float3> mirrored : register(u0);
// What see-through surfaces mirror where no ray found anything: the light around
// indoors, the title's sky out of doors, a blend between by the sky on screen.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void glass(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float4 m = cells[MEAN];
    float out_of_doors = points[READY].x > 0.0 ? saturate((points[READY].y - 0.04) / 0.12) : 0.0;
    if (m.a == 0.0 || out_of_doors >= 1.0) return;
    float3 around = m.rgb * level;
    if (out_of_doors > 0.0) around = lerp(around, finite(mirrored[at.xy]), out_of_doors);
    mirrored[at.xy] = around;
}
#endif

#ifdef FOG
RWTexture3D<float3> scattered : register(u0);
// No more than the light around: of the room near the eye, towards the light
// of the surface seen in that direction far off.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void fog(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    float4 mean_now = cells[MEAN];
    if (at.x >= w || at.y >= h || mean_now.a == 0.0) return;
    float around = dot(mean_now.rgb, LUMA);
    float there = around;
    if (points[READY].x > 0.0) {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint a = (q.y * PX + q.x) * 4;
        there = dot(float3(points[a].w, points[a + 1].w, points[a + 2].w), LUMA);
    }
    [loop] for (uint z = 0; z < d; z++) {
        float cap = air * lerp(around, there, float(z) / float(d));
        float3 c = scattered[uint3(at.xy, z)];
        float has = dot(c, LUMA);
        if (has > cap) scattered[uint3(at.xy, z)] = c * (cap / has);
    }
}
#endif
"#;

/// The passes' root constants (`Set` of [`SOURCE`]).
#[repr(C)]
#[derive(Clone, Copy)]
struct Set {
    width: u32,
    height: u32,
    level: f32,
    follow: f32,
    strength: f32,
    radius: f32,
    air: f32,
    most: f32,
}

const CELL_BYTES: u64 = (64 * 36 + 1 + 32 * 18 * 2) * 16;
const POINT_BYTES: u64 = (80 * 45 * 4 + 1) * 16;
/// Views in our heap: groups of one shader view and one unordered view, taken
/// in turn (three dispatches a frame are followed).
const GROUPS: u32 = 128;

struct Passes {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    fog: ID3D12PipelineState,
    fill: ID3D12PipelineState,
    glass: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Passes {}
// SAFETY: as above.
unsafe impl Sync for Passes {}

/// The eight programs' code, compiled.
fn programs() -> windows::core::Result<[Vec<u8>; 8]> {
    let one = |part: &str, entry| crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"));
    Ok([
        one("KEEP", s!("keep"))?,
        one("KEEP", s!("mean"))?,
        one("PLACE", s!("place"))?,
        one("GATHER", s!("gather"))?,
        one("RAISE", s!("raise"))?,
        one("FOG", s!("fog"))?,
        one("FILL", s!("fill"))?,
        one("GLASS", s!("glass"))?,
    ])
}

fn make() -> windows::core::Result<Passes> {
    let host = host().ok_or_else(windows::core::Error::empty)?;
    let device = &host.device;
    let code = programs()?;
    // SAFETY: the root signature is inside the programs; plain creations.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code[0])?;
        let pipeline = |code: &Vec<u8>| -> windows::core::Result<ID3D12PipelineState> {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        };
        let buffer = |bytes| host.uav_buffer(crate::hostmem::Pool::Bind, bytes).ok_or_else(windows::core::Error::empty);
        let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: GROUPS * 2,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        Ok(Passes {
            keep: pipeline(&code[0])?,
            mean: pipeline(&code[1])?,
            place: pipeline(&code[2])?,
            gather: pipeline(&code[3])?,
            raise: pipeline(&code[4])?,
            fog: pipeline(&code[5])?,
            fill: pipeline(&code[6])?,
            glass: pipeline(&code[7])?,
            cells: buffer(CELL_BYTES)?,
            points: buffer(POINT_BYTES)?,
            cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
            gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
            step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
            views,
            next: AtomicU32::new(0),
            root,
        })
    }
}

fn passes() -> Option<&'static Passes> {
    static MADE: OnceLock<Option<Passes>> = OnceLock::new();
    MADE.get_or_init(|| make().inspect_err(|e| tracing::warn!(error = %e, "indoor light: not available")).ok())
        .as_ref()
}

/// What a followed program left to read and write.
pub(crate) struct Views<'a> {
    /// The image it wrote.
    pub(crate) image: &'a ID3D12Resource,
    /// The scene's depth and the format a shader reads it in ([`RESOLVE`] only).
    pub(crate) depth: Option<(&'a ID3D12Resource, u32)>,
}

/// After the title's program of `role`, on `list`. True if passes were
/// recorded: the list's heaps, compute root signature and pipeline are then
/// ours, and the caller sets the title's again.
pub(crate) fn after(list: &HostList, role: u8, views: &Views) -> bool {
    let level = share();
    if level == 0.0 {
        return false;
    }
    // SAFETY: live resources.
    let image = unsafe { views.image.GetDesc() };
    let volume = image.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let format = match role {
        RESOLVE => DXGI_FORMAT_R32_UINT,
        _ => DXGI_FORMAT_R11G11B10_FLOAT,
    };
    let fits = volume == (role == AIR)
        && (image.Format == format || (role == RESOLVE && image.Format == DXGI_FORMAT_R32_TYPELESS));
    if !fits {
        said("another image than expected");
        return false;
    }
    let size = [image.Width as u32, image.Height];
    let depth = match (role, views.depth) {
        (RESOLVE, Some((depth, format))) => {
            // SAFETY: a live resource.
            let d = unsafe { depth.GetDesc() };
            if d.Width != image.Width || d.Height != image.Height {
                said("the depth is another size than the light");
                return false;
            }
            Some((depth, format))
        }
        (RESOLVE, None) => return false,
        _ => None,
    };
    let Some(passes) = passes() else { return false };
    let Some(host) = host() else { return false };
    let device = &host.device;

    // This dispatch's two views.
    let group = passes.next.fetch_add(1, Relaxed) % GROUPS;
    let at = (group * 2 * passes.step) as usize;
    let srv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: passes.cpu + at };
    let uav = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: passes.cpu + at + passes.step as usize };
    let table = |i: u64| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: passes.gpu + (at as u64) + i * u64::from(passes.step) };
    // SAFETY: slots of our heap; live resources (or a null view where a pass reads no depth).
    unsafe {
        let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT(depth.map_or(DXGI_FORMAT_R32_FLOAT.0, |(_, f)| f as i32)),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
            },
        };
        device.CreateShaderResourceView(depth.map(|(d, _)| d), Some(&srv_desc), srv);
        let mut uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };
        if volume {
            uav_desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
            uav_desc.Anonymous = D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: u32::MAX },
            };
        }
        device.CreateUnorderedAccessView(views.image, None::<&ID3D12Resource>, Some(&uav_desc), uav);
    }

    let set = Set {
        width: size[0],
        height: size[1],
        level,
        follow: 0.04,
        strength: 1.0,
        radius: 0.6,
        air: 1.0,
        // Software ray tracing leaves the sky's light on figures alone: nothing
        // above the estimate is taken from the title there.
        most: if larp_shader::emit::sites::soft_rt() { 1.0 } else { 4.0 },
    };
    list.keep(views.image);
    if let Some((d, _)) = depth {
        list.keep(d);
    }
    crate::cardzones::own(
        list,
        match role {
            RESOLVE => "layer: indoor light (light)",
            RADIANCE => "layer: indoor light (kept)",
            AIR => "layer: indoor light (fog)",
            GLASS => "layer: indoor light (glass)",
            _ => "layer: indoor light (reflections)",
        },
    );
    let l = &list.list;
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; our heap, root signature, pipelines and buffers
    // live as long as the process; the title's program has just used these
    // textures this way, so they are in the states the views need.
    unsafe {
        l.ResourceBarrier(std::slice::from_ref(&barrier));
        l.SetDescriptorHeaps(&[Some(passes.views.clone())]);
        l.SetComputeRootSignature(&passes.root);
        l.SetComputeRoot32BitConstants(0, 8, std::ptr::from_ref(&set).cast(), 0);
        l.SetComputeRootDescriptorTable(1, table(0));
        l.SetComputeRootDescriptorTable(2, table(1));
        l.SetComputeRootUnorderedAccessView(3, passes.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, passes.points.GetGPUVirtualAddress());
        let run = |pipeline: &ID3D12PipelineState, x: u32, y: u32| {
            l.SetPipelineState(pipeline);
            l.Dispatch(x, y, 1);
            l.ResourceBarrier(std::slice::from_ref(&barrier));
        };
        match role {
            RADIANCE => {
                run(&passes.keep, 8, 9);
                run(&passes.mean, 1, 1);
            }
            RESOLVE => {
                run(&passes.place, 4, 3);
                run(&passes.gather, 10, 9);
                crate::cardzones::own(list, "layer: indoor light (raise)");
                run(&passes.raise, size[0].div_ceil(8), size[1].div_ceil(8));
            }
            AIR => run(&passes.fog, size[0].div_ceil(8), size[1].div_ceil(8)),
            GLASS => run(&passes.glass, size[0].div_ceil(8), size[1].div_ceil(8)),
            _ => run(&passes.fill, size[0].div_ceil(8), size[1].div_ceil(8)),
        }
    }
    note(role, size);
    true
}

/// Says why a dispatch was left alone, once for each reason.
pub(crate) fn said(why: &'static str) {
    static SAID: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&why) {
        said.push(why);
        tracing::info!("indoor light: a lighting program left as it was: {why} (said once)");
    }
}

/// Counts a recorded pass; a line at the first of each part and every ten
/// seconds, so that a run shows it ran and how often a frame.
fn note(role: u8, size: [u32; 2]) {
    PASSES.fetch_add(1, Relaxed);
    let role_at = usize::from(role.min(5));
    static SEEN: [std::sync::Once; 6] = [const { std::sync::Once::new() }; 6];
    SEEN[role_at].call_once(|| {
        let part = ["", "light", "kept light", "fog", "missed reflections", "glass"][role_at];
        tracing::info!(part, width = size[0], height = size[1], "indoor light: its pass runs");
    });
    BY_ROLE[role_at].fetch_add(1, Relaxed);
    static LAST: std::sync::Mutex<Option<(std::time::Instant, u64)>> = std::sync::Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let now = std::time::Instant::now();
    let frame = crate::frame::current();
    match *last {
        None => *last = Some((now, frame)),
        Some((then, at)) if now.duration_since(then).as_secs() >= 10 => {
            *last = Some((now, frame));
            tracing::info!(
                frames = frame.saturating_sub(at),
                light = BY_ROLE[1].swap(0, Relaxed),
                kept = BY_ROLE[2].swap(0, Relaxed),
                fog = BY_ROLE[3].swap(0, Relaxed),
                reflections = BY_ROLE[4].swap(0, Relaxed),
                glass = BY_ROLE[5].swap(0, Relaxed),
                "indoor light: passes in the last 10 s"
            );
        }
        _ => {}
    }
}

/// Whether `resource` is a 2D depth texture of `size`.
pub(crate) fn depth_like(resource: &ID3D12Resource, size: (u64, u32)) -> bool {
    // SAFETY: a live resource.
    let d = unsafe { resource.GetDesc() };
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && (d.Width, d.Height) == size
        && matches!(
            d.Format,
            DXGI_FORMAT_R32_TYPELESS
                | DXGI_FORMAT_D32_FLOAT
                | DXGI_FORMAT_R32G8X24_TYPELESS
                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                | DXGI_FORMAT_R24G8_TYPELESS
                | DXGI_FORMAT_D24_UNORM_S8_UINT
        )
}

/// The size of a texture.
pub(crate) fn size_of(resource: &ID3D12Resource) -> (u64, u32) {
    // SAFETY: a live resource.
    let d = unsafe { resource.GetDesc() };
    (d.Width, d.Height)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every program compiles: one that did not would take the whole feature
    /// away at the first frame.
    #[test]
    fn the_programs_compile() {
        let code = programs().expect("compiles");
        assert!(code.iter().all(|c| !c.is_empty()));
    }

    #[test]
    fn a_name_is_found_where_it_is_and_nowhere_else() {
        let name = b"ExampleProgram";
        let want = hash(name);
        let any = |_: &[u8]| true;
        assert!(holds(b"..\0xx_ExampleProgram_0a1b\0..", name.len(), want, any));
        assert!(holds(name, name.len(), want, any));
        assert!(!holds(b"..ExampleProgrem..", name.len(), want, any));
        assert!(!holds(b"Exa", name.len(), want, any));
        // Only where a variant's hash follows, at whichever place that is.
        assert!(holds(b"ExampleProgram_x ExampleProgram0a1b2c3d_", name.len(), want, variant));
        assert!(!holds(b"ExampleProgram_0a1b2c3d", name.len(), want, variant));
        assert_eq!(role_of(b"no program of the title's"), NONE);
    }

    #[test]
    fn water_keeps_the_sky() {
        assert_eq!(sky_pass(Some(0)), MISS);
        assert_eq!(sky_pass(Some(1)), GLASS);
        assert_eq!(sky_pass(Some(2)), NONE);
        assert_eq!(sky_pass(None), NONE);
    }

    #[test]
    fn the_option_is_off_until_a_positive_value_is_given() {
        ask(None);
        assert_eq!(share(), 0.0);
        ask(Some(0.8));
        assert!((share() - 0.8).abs() < 1e-6);
        ask(Some(f64::NAN));
        assert_eq!(share(), 0.0);
    }

    /// The buffers hold what the programs address.
    #[test]
    fn the_buffers_fit_the_grids() {
        assert_eq!(CELL_BYTES / 16, 64 * 36 + 1 + 32 * 18 * 2);
        assert_eq!(POINT_BYTES / 16, 80 * 45 * 4 + 1);
        assert_eq!(std::mem::size_of::<Set>(), 32);
    }
}
