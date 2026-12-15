// data-dependent loops, nested breaks, switches, early exits
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    uint x = i * 7u + 3u;
    uint steps = 0;
    while (x != 1u && steps < 200u) {   // collatz
        x = (x & 1u) ? 3u * x + 1u : x >> 1;
        steps++;
    }
    float acc = 0.0f;
    for (uint j = 0; j < (i & 15u) + 1u; j++) {
        if (j == 11u) break;
        if ((j & 3u) == 2u) continue;
        acc += (float)j * 0.25f;
    }
    uint s = 0;
    switch (i & 7u) {
    case 0: s = 10u; break;
    case 1: s = 21u;
    case 2: s += 5u; break;
    case 5: s = i * 3u; break;
    default: s = i ^ 0x55u;
    }
    uint t = 0;
    for (uint p = 0; p < 4u; p++)
        for (uint q = 0; q < 4u; q++) {
            if (p * 4u + q > (i & 15u)) break;
            t += p ^ q;
        }
    if (i == 5u) { out0.Store(i * 16, 0xffffffffu); return; }
    out0.Store(i * 16, steps);
    out0.Store(i * 16 + 4, asuint(acc));
    out0.Store(i * 16 + 8, s);
    out0.Store(i * 16 + 12, t);
}
