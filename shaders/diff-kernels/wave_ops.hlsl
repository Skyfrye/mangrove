// needs 64-lane waves: the console's. Skipped on WARP (4 lanes); the expected values are in
// known.rs (`wave_expected`), the test bed for a native wave-32 lowering.
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint v = id.x * 5u + 1u;
    out0.Store(id.x * 20, WaveActiveSum(v));
    out0.Store(id.x * 20 + 4, WaveReadLaneAt(v, (id.x * 3u) & 63u));
    out0.Store(id.x * 20 + 8, WavePrefixSum(v));
    out0.Store(id.x * 20 + 12, countbits(WaveActiveBallot((id.x & 3u) == 1u).x) + countbits(WaveActiveBallot((id.x & 3u) == 1u).y));
    out0.Store(id.x * 20 + 16, WaveActiveMax(v ^ 0x15u));
}
