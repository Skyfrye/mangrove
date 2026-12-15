// group-shared memory, barriers, a tree reduction and a neighbour exchange
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
groupshared uint lds[64];
groupshared float ldsf[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 gt : SV_GroupThreadID, uint3 gid : SV_GroupID) {
    uint t = gt.x;
    lds[t] = in0.Load(id.x * 4) & 0xffffu;
    ldsf[t] = (float)(t * 3u + 1u) * 0.125f;
    GroupMemoryBarrierWithGroupSync();
    uint nb = lds[(t + 1) & 63] + lds[(t + 63) & 63];
    float nf = ldsf[(t + 5) & 63];
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 32; s > 0; s >>= 1) {
        if (t < s) lds[t] += lds[t + s];
        GroupMemoryBarrierWithGroupSync();
    }
    out0.Store(id.x * 12, nb);
    out0.Store(id.x * 12 + 4, asuint(nf));
    out0.Store(id.x * 12 + 8, lds[0] + gid.x);
}
