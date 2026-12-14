#include "root.hlsli"

groupshared uint table[64];
groupshared float sums[16];

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint lane : SV_GroupIndex, uint3 group : SV_GroupID)
{
    uint i = id.x;
    table[63 - lane] = words[i] + group.x;
    if (lane < 16)
    {
        sums[lane] = (float)(words[i] & 0xffff);
    }
    GroupMemoryBarrierWithGroupSync();
    uint mine = table[lane] ^ table[(lane * 7 + 3) & 63];
    precise float total = sums[lane & 15] + sums[(lane + 5) & 15];
    out0[2 * i + 0] = mine;
    out0[2 * i + 1] = asuint(total);
}
