// flags: -enable-16bit-types
// expect-zero
// Known answer for float -> half narrowing: round-to-nearest-even computed here in integer
// arithmetic, checked against `f32tof16` and the `(half)` cast. Every output dword must be 0;
// when not: bit 0 = f32tof16 disagrees, bit 1 = the cast disagrees, bits 4-7 the input's class
// (1 = rounds to infinity, 2 = half denormal range, 4 = exact tie), bits 8-15 = 128 + (the
// half's magnitude as converted - the right one), saturated to +-100: its sign is the
// direction the hardware rounds the other way (negative = toward zero).
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);

uint rne_half(uint bits) {
    uint sign = (bits >> 16) & 0x8000u;
    uint a = bits & 0x7fffffffu;
    // half denormals (and zero)
    uint e = a >> 23;
    uint mant = e == 0u ? 0u : ((a & 0x7fffffu) | 0x800000u);
    uint s = min(126u - min(e, 126u), 31u);
    uint sh1 = max(s, 1u) - 1u;
    uint q = mant >> s;
    uint h = (mant >> sh1) & 1u;
    uint rest = (mant & ((1u << sh1) - 1u)) != 0u ? 1u : 0u;
    uint den = q + (h & (rest | (q & 1u)));
    // normal halves
    uint rebased = a - 0x38000000u;
    uint normal = (rebased + 0xfffu + ((rebased >> 13) & 1u)) >> 13;
    uint r = a >= 0x477ff000u ? 0x7c00u : (a < 0x38800000u ? den : normal);   // rounds to infinity
    return sign | r;
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint m = id.x;
    uint hb = (m * 977u) & 0x7bffu;
    hb = (m & 3u) == 1u ? (m & 0x3ffu) : hb;
    hb = (m & 7u) == 2u ? (0x7bffu - (m & 15u)) : hb;
    uint sign = (m & 1u) << 31;
    uint x[6];
    x[0] = sign | (hb << 13) | 0x1000u;                  // tie
    x[1] = sign | (hb << 13) | 0x0fffu;
    x[2] = sign | (hb << 13) | 0x1001u;
    x[3] = sign | (hb << 13) | 0x3000u;                  // odd tie neighbour
    x[4] = sign | ((m * 0x9e3779b1u) & 0x3fffffffu);     // any finite float of either sign
    x[5] = sign | (((m * 0x85ebca6bu) >> 3) & 0x007fffffu | ((m & 31u) + 94u) << 23); // exponents 94..125: the denormal edge
    // (no inputs are NaN or infinity by construction; straight-line code: no branches)
    [unroll] for (uint k = 0; k < 6; k++) {
        float f = asfloat(x[k]);
        uint want = rne_half(x[k]);
        uint got1 = f32tof16(f), got2 = asuint16((half)f);
        uint bad = (got1 != want ? 1u : 0u) | (got2 != want ? 2u : 0u);
        uint a = x[k] & 0x7fffffffu;
        uint cls = (a >= 0x477ff000u) ? 1u : (a < 0x38800000u ? 2u : 0u);
        cls |= ((x[k] & 0x1fffu) == 0x1000u) ? 4u : 0u;
        int d = (int)((((bad & 2u) != 0u) ? got2 : got1) & 0x7fffu) - (int)(want & 0x7fffu);
        uint more = (cls << 4) | ((uint)(clamp(d, -100, 100) + 128) << 8);
        bad = bad != 0u ? (bad | more) : 0u;
        out0.Store((id.x * 6 + k) * 4, bad);
    }
}
