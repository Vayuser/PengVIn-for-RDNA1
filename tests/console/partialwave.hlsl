#include "root.hlsli"
#define COMPILE -D__XBOX_ENABLE_WAVE32=1

[RootSignature(ROOT)]
[numthreads(20, 1, 1)]
void main(uint lane : SV_GroupIndex, uint3 group : SV_GroupID)
{
    uint i = 20 * (group.x + 3 * (group.y + 2 * group.z)) + lane;
    float a = reals[i];
    uint w = words[i];
    out0[6 * i + 0] = asuint(WaveActiveMin(a));
    out0[6 * i + 1] = asuint(WaveActiveMax(a));
    out0[6 * i + 2] = asuint(WaveActiveMin(a * 0.5 + (float)(w & 0xff)));
    out0[6 * i + 3] = WaveActiveMin(w);
    out0[6 * i + 4] = WaveActiveMax(w >> 3);
    out0[6 * i + 5] = WaveActiveSum(w & 0xffff);
}
