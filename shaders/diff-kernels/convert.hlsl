// conversions between float and integer, in range and out of it
#define RS "SRV(t0), UAV(u0)"
ByteAddressBuffer in0 : register(t0);
RWByteAddressBuffer out0 : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x & 63;
    float v[8] = { 0.0f, -0.0f, 0.5f, -1.5f, 255.9f, 3.0e9f, -3.0e9f, 1.0e-3f };
    float f = v[i & 7] * (float)(1 + (i >> 3));
    uint r[6];
    r[0] = (uint)f;
    r[1] = (uint)(int)f;
    r[2] = asuint(float(i * 977u));
    r[3] = asuint(float((int)(i * 977u) - 30000));
    r[4] = asuint(round(f)) ^ asuint(floor(f + 0.5f));
    r[5] = asuint(f * f - f);
    for (uint k = 0; k < 6; k++)
        out0.Store((id.x * 6 + k) * 4, r[k]);
}
