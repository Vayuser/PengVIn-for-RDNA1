#include "root.hlsli"
#define BACKEND ACO
#define STRICT 0

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID)
{
    uint i = id.x;
    float f = reals[i];
    float g = reals[i + 256];

    [unroll]
    for (uint k = 0; k < 8; k++)
    {
        if (asfloat(constants[k].y) > 0.0)
            out1[8 * i + k] = asuint(f * asfloat(constants[k].z) + g);
    }

    uint4 c = constants[8 + group.x];
    float t = 0;
    if (c.x & 1)
        t = f - asfloat(c.x & ~1u) * abs(asfloat(c.w));
    out0[4 * i + 0] = asuint(t);
    out0[4 * i + 1] = asuint(g * abs(asfloat(c.z)));
    out0[4 * i + 2] = (1u << (c.y + 28)) & 0x7fffffff;
    out0[4 * i + 3] = asuint(f) ^ (c.z & 0x7fffffff);
}
