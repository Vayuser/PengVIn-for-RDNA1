#include "root.hlsli"
#define STRICT 0

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint w = words[i];
    uint v = words[i + 256];
    float a = reals[i];
    float b = reals[i + 512];
    half lo = asfloat16((uint16_t)w);
    half hi = asfloat16((uint16_t)(w >> 16));
    half other = asfloat16((uint16_t)(v >> 16));
    out0[16 * i + 0] = asuint(mad((float)lo, a, b));
    out0[16 * i + 1] = asuint(mad(-(float)hi, a, b));
    out0[16 * i + 2] = asuint(saturate(mad((float)hi, a, (float)other)));
    out0[16 * i + 3] = asuint(saturate(mad(-(float)lo, a, b)));
    half mixed = (half)mad(a, b, (float)lo);
    half negated = (half)mad(-a, b, (float)hi);
    out0[16 * i + 4] = (uint)asuint16(mixed) | (uint)asuint16(negated) << 16;
    half clamped = (half)saturate(mad(a, (float)hi, b));
    half upper = (half)saturate(mad((float)other, a, -b));
    out0[16 * i + 5] = (uint)asuint16(clamped) | (uint)asuint16(upper) << 16;
    out0[16 * i + 6] = asuint(f16tof32(w >> 16)) ^ asuint(f16tof32(v));
    out0[16 * i + 7] = (w & 0xff) | ((v >> 16) & 0xff) << 8 | ((w >> 8) & 0xff) << 16 | (v >> 24) << 24;
    out0[16 * i + 8] = ((w >> 16) & 0xff) != 0 ? (v & 0xffff) : (w >> 16);
    out0[16 * i + 9] = isnan(f16tof32(w >> 16)) ? 1 : (isinf(f16tof32(v)) ? 2 : 3);
    out0[16 * i + 10] = ((w >> 8) & 0xff) << ((v >> 24) & 31);
    out0[16 * i + 11] = ((w >> 16) & 0xffff) + (v & 0xffff);
    out0[16 * i + 12] = asuint((float)(int)(int16_t)(w >> 16)) ^ asuint((float)(v >> 24));
    out0[16 * i + 13] = min(w >> 16, v & 0xffff) ^ (((w >> 24) & 0xff) * (v & 0xff));
    out0[16 * i + 14] = ((w >> 16) ^ (v & 0xffff)) & ((v >> 8) & 0xff ? 0xffff : 0xff);
    out0[16 * i + 15] = asuint16((half)(lo + other)) | (uint)(isnan(hi) ? 1 : 0) << 16 | (uint)(((w >> 16) & 0xffff) == (v >> 16) ? 2 : 0) << 16;
    half vlo = asfloat16((uint16_t)v);
    half vhi = asfloat16((uint16_t)(v >> 16));
    out1[8 * i + 0] = asuint(mad(-(float)lo, a, b));
    out1[8 * i + 1] = asuint(mad((float)hi, a, b));
    half2 p0 = half2((half)mad(-a, b, (float)lo), (half)mad(-a, (float)hi, b));
    out1[8 * i + 2] = asuint16(p0.x) | (uint)asuint16(p0.y) << 16;
    half2 p1 = half2((half)saturate(mad(a, b, (float)vlo)), (half)saturate(mad(a, (float)vhi, b)));
    out1[8 * i + 3] = asuint16(p1.x) | (uint)asuint16(p1.y) << 16;
    half2 p2 = half2((half)mad(a, (float)lo, b), (half)mad(b, (float)vhi, a));
    out1[8 * i + 4] = asuint16(p2.x) | (uint)asuint16(p2.y) << 16;
    out1[8 * i + 5] = asuint((float)hi * a) ^ asuint((float)vhi + b);
    half pick = (w & 0x10000) ? hi : vhi;
    half pick2 = (v & 0x100) ? vlo : hi;
    out1[8 * i + 6] = asuint16(pick) | (uint)asuint16(pick2) << 16;
    out1[8 * i + 7] = (isnan((float)hi) ? 1u : 0u) | (isinf((float)vhi) ? 2u : 0u) | (isfinite((float)hi * a) ? 4u : 0u);
}
