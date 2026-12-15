// flags: -enable-16bit-types
// float -> half narrowing at the rounding edges (exact ties, one bit either side, the half
// denormal range, overflow, signs) and half arithmetic on the results
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint m = id.x;
    uint hb = (m * 977u) & 0x7bffu;          // a finite positive half pattern
    if ((m & 3u) == 1u) hb = m & 0x3ffu;      // the half denormals
    if ((m & 7u) == 2u) hb = 0x7bffu - (m & 15u); // the top, where it overflows when rounded up
    uint sign = (m & 1u) << 31;
    float tie = asfloat(sign | (hb << 13) | 0x1000u);   // halfway to the next half
    float below = asfloat(sign | (hb << 13) | 0x0fffu);
    float above = asfloat(sign | (hb << 13) | 0x1001u);
    float tiny = asfloat(sign | (m * 0x1234u & 0x007fffffu));  // an f32 denormal or near it
    uint r[10];
    r[0] = f32tof16(tie);
    r[1] = f32tof16(below);
    r[2] = f32tof16(above);
    r[3] = asuint16((half)tie);
    r[4] = asuint16((half)below);
    r[5] = asuint16((half)above);
    r[6] = asuint16((half)tiny);
    half a = (half)above, b = (half)below;
    r[7] = asuint16(a * b);
    r[8] = asuint16(a + b);
    r[9] = asuint((float)(a * b + a));
    for (uint k = 0; k < 10; k++)
        out0.Store((id.x * 10 + k) * 4, r[k]);
}
