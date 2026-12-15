// buffer loads of every width, stores, and commutative atomics on shared words
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    uint a = in0.Load(i * 4);
    uint2 b = in0.Load2(4096 + i * 8);
    uint3 c = in0.Load3(8192 + i * 12);
    uint4 d = in0.Load4(16384 + i * 16);
    out0.Store(32768 + i * 4, a ^ b.x ^ c.y ^ d.w);
    out0.Store2(40000 + i * 8, uint2(b.y + a, c.z * 3u));
    out0.Store3(50000 + i * 12, c + a);
    out0.Store4(60000 + i * 16, d.wzyx);
    uint o;
    out0.InterlockedAdd(100000 + (i & 7) * 4, a & 255u, o);
    out0.InterlockedOr(100064 + (i & 3) * 4, 1u << (a & 31u), o);
    out0.InterlockedXor(100128 + (i & 3) * 4, a, o);
    out0.InterlockedMin(100192 + (i & 1) * 4, a, o);
    out0.InterlockedMax(100256 + (i & 1) * 4, a, o);
    out0.InterlockedAnd(100320, a | 0xff00ff00u, o);
}
