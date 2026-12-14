#include "root.hlsli"
#define BACKEND ACO

groupshared uint2 pairs[128];
groupshared uint2 far[320];
groupshared uint4 quads[64];
groupshared uint tallies[16];
groupshared int ranks[16];

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint lane : SV_GroupIndex)
{
    uint i = id.x;
    uint a = words[i];
    uint b = words[i + 256];
    if (lane < 16)
    {
        tallies[lane] = constants[lane].x;
        ranks[lane] = (int)constants[lane].y;
    }
    pairs[(lane * 5) & 63] = uint2(a, b);
    pairs[64 + ((lane * 5) & 63)] = uint2(b, a);
    quads[(lane * 7) & 63].xyz = uint3(a, b, a ^ b);
    far[lane] = uint2(a ^ 0x5a5a5a5a, b);
    far[lane + 256] = uint2(b + lane, a);
    GroupMemoryBarrierWithGroupSync();

    uint before;
    InterlockedAdd(tallies[a & 15], b >> 8, before);
    uint taken;
    InterlockedAdd(tallies[b & 15], -(int)(a >> 12), taken);
    uint swapped;
    InterlockedCompareExchange(tallies[(a >> 4) & 15], b, a, swapped);
    InterlockedAnd(tallies[(b >> 4) & 15], a | 0x0f0f0f0f);
    InterlockedMax(ranks[a & 15], (int)b);
    GroupMemoryBarrierWithGroupSync();

    uint2 p = pairs[(lane + 3) & 127];
    uint3 q = quads[(lane * 9) & 63].xyz;
    out0[12 * i + 0] = p.x;
    out0[12 * i + 1] = p.y;
    out0[12 * i + 2] = q.x;
    out0[12 * i + 3] = q.y;
    out0[12 * i + 4] = q.z;
    out0[12 * i + 5] = before;
    out0[12 * i + 6] = taken;
    out0[12 * i + 7] = swapped;
    out0[12 * i + 8] = tallies[lane & 15];
    out0[12 * i + 9] = (uint)ranks[lane & 15];
    out0[12 * i + 10] = pairs[(lane * 9) & 127].y ^ quads[(lane + 11) & 63].y;
    out0[12 * i + 11] = pairs[64 + lane].x;
    uint2 near = far[(lane + 5) & 63];
    uint2 away = far[256 + ((lane * 3) & 63)];
    out1[2 * i + 0] = near.x ^ away.y;
    out1[2 * i + 1] = near.y - away.x;
}
