// float math on every pair of 0, -0, +inf, -inf, NaN, 1, -1.5 and a denormal
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
static const uint sp[8] = { 0x00000000u, 0x80000000u, 0x7f800000u, 0xff800000u, 0x7fc00000u, 0x3f800000u, 0xbfc00000u, 0x00000001u };
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x & 63;
    float a = asfloat(sp[i & 7]);
    float b = asfloat(sp[(i >> 3) & 7]);
    float r[14];
    r[0] = a + b;
    r[1] = a * b;
    r[2] = a - b;
    r[3] = a / b;
    r[4] = min(a, b);
    r[5] = max(a, b);
    r[6] = mad(a, b, a);
    r[7] = saturate(a);
    r[8] = abs(a) + (-b);
    r[9] = sqrt(a);
    r[10] = rcp(a);
    r[11] = floor(a) + ceil(b);
    r[12] = a * b + 1.0f;
    r[13] = frac(a) - trunc(b);
    for (uint k = 0; k < 14; k++)
        out0.Store((id.x * 14 + k) * 4, asuint(r[k]));
}
