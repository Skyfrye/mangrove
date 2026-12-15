// flags: -enable-16bit-types
// half-precision math and float/half conversions
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
static const uint sp[8] = { 0x00000000u, 0x80000000u, 0x7f800000u, 0xff800000u, 0x7fc00000u, 0x3f800000u, 0xbfc00000u, 0x00000001u };
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x & 63;
    float fa = asfloat(sp[i & 7]), fb = asfloat(sp[(i >> 3) & 7]);
    half a = (half)fa, b = (half)fb;
    half h[8];
    h[0] = a + b;
    h[1] = a * b;
    h[2] = a * b + a;
    h[3] = min(a, b);
    h[4] = max(a, b);
    h[5] = (half)(fa * 3.3f);
    h[6] = abs(a) - b;
    h[7] = a / (b + (half)2.0);
    uint r[9];
    for (uint k = 0; k < 8; k++)
        r[k] = asuint16(h[k]);
    r[8] = asuint((float)h[2] + (float)h[5]);
    for (uint j = 0; j < 9; j++)
        out0.Store((id.x * 9 + j) * 4, r[j]);
}
