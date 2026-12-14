#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    precise float a = reals[i];
    uint w = words[i];
    out0[8 * i + 0] = isnan(a) ? 0 : asuint(step(a, reals[i + 6])) ^ asuint(sign(a));
    out0[8 * i + 1] = asuint(f16tof32(w));
    precise float4 color = float4(reals[i + 1], reals[i + 2], reals[i + 3], reals[i + 4]);
    uint4 bytes = (uint4)(saturate(color) * 255.0 + 0.5);
    out0[8 * i + 2] = bytes.x | bytes.y << 8 | bytes.z << 16 | bytes.w << 24;
    precise float4 unpacked = float4(w & 0xff, w >> 8 & 0xff, w >> 16 & 0xff, w >> 24) / 255.0;
    out0[8 * i + 3] = asuint(unpacked.x) ^ asuint(unpacked.y) ^ asuint(unpacked.z) ^ asuint(unpacked.w);
    out0[8 * i + 4] = (w << (w & 31) | w >> (32 - (w & 31) & 31)) + (w >> 3 & 0x7f) * (w >> 20 & 0xfff);
    int packed = (int)(w << 11) >> 21;
    out0[8 * i + 5] = (uint)packed + ((w >> 5) & 0x3ff);
    out0[8 * i + 6] = asuint(asfloat(w & 0x7fffffff)) ^ asuint((float)(w >> 16) * (1.0 / 65535.0));
    out0[8 * i + 7] = (uint)(int)round(a * 127.0) & 0xff;
}
