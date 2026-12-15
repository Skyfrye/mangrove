// clamps and median-of-three on triples of special values
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
static const uint sp[8] = { 0x00000000u, 0x80000000u, 0x7f800000u, 0xff800000u, 0x7fc00000u, 0x3f800000u, 0xbfc00000u, 0x00000001u };
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    float a = asfloat(sp[i & 7]);
    float b = asfloat(sp[(i >> 3) & 7]);
    float c = asfloat(sp[(i >> 6) & 7]);
    float r[6];
    r[0] = clamp(a, b, c);
    r[1] = max(min(a, b), min(max(a, b), c));
    r[2] = min(max(a, b), c);
    r[3] = max(min(a, c), b);
    r[4] = saturate(a * b + c);
    r[5] = lerp(a, b, c);
    for (uint k = 0; k < 6; k++)
        out0.Store((i * 6 + k) * 4, asuint(r[k]));
}
