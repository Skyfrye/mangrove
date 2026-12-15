// integer operations on a spread of values
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
uint mad24_like(uint a, uint b) { return (a & 0xffffffu) * (b & 0xffffffu) + (a >> 24); }
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint a = id.x * 2654435761u + 12345u;
    uint b = (id.x * 40503u) ^ 0xdeadbeefu;
    int sa = (int)a, sb = (int)b;
    uint d = (b | 1u);
    uint r[20];
    r[0] = a + b;
    r[1] = a - b;
    r[2] = a * b;
    r[3] = a << (b & 31);
    r[4] = a >> (b & 31);
    r[5] = (uint)(sa >> (b & 31));
    r[6] = countbits(a);
    r[7] = (uint)firstbithigh(a);
    r[8] = (uint)firstbitlow(b);
    r[9] = reversebits(a);
    r[10] = min(a, b) ^ max(a, b);
    r[11] = (uint)min(sa, sb) + (uint)max(sa, sb);
    r[12] = (uint)abs(sa);
    r[13] = a / d;
    r[14] = a % d;
    r[15] = (uint)(sa / (int)(d >> 1 | 1u));
    r[16] = (uint)(((int)(a << 8)) >> 24);
    r[17] = (a & 0xffff00u) | (b & ~0xffff00u);
    r[18] = mad24_like(a, b);
    r[19] = (uint)(sa < sb) + 2u * (uint)(a < b) + 4u * (uint)(a == b);
    for (uint k = 0; k < 20; k++)
        out0.Store((id.x * 20 + k) * 4, r[k]);
}
