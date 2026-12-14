#include "root.hlsli"
#define COMPILE -enable-16bit-types -D__XBOX_MIDPOINT_COMPUTE=1

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x + 192 * (id.y + 2 * id.z);
    uint sign = words[i] & 0x80000000u;
    uint odd = (words[i] >> 10) & 1u;
#ifdef __XBOX_MIDPOINT_COMPUTE
    // 20520 and 20536 are exact f32 values halfway between adjacent halves.
    float a = asfloat(sign | (0x46a05000u + (odd << 13)));
    float b = asfloat((words[i + 768] & 0x80000000u) | (i % 3 == 0 ? 0u : 0x33800000u));
    precise float rounded = a + b;
    out0[i] = asuint16((half)rounded);
#else
    // ±2^-24 disappears before the half rounding. The ties go to the even half.
    out0[i] = (sign >> 16) | (0x7502u + 2u * odd);
#endif
}
