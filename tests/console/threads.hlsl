#include "root.hlsli"

groupshared uint seen[128];

[RootSignature(ROOT)]
[numthreads(8, 8, 2)]
void main(uint3 id : SV_DispatchThreadID, uint3 local : SV_GroupThreadID, uint lane : SV_GroupIndex, uint3 group : SV_GroupID)
{
    uint flat = id.x + 24 * (id.y + 16 * id.z);
    seen[127 - lane] = words[flat] ^ lane;
    GroupMemoryBarrierWithGroupSync();
    out0[4 * flat + 0] = id.x | id.y << 8 | id.z << 16 | 0x80000000;
    out0[4 * flat + 1] = local.x | local.y << 8 | local.z << 16 | lane << 24;
    out0[4 * flat + 2] = group.x | group.y << 8 | group.z << 16 | 0x80000000;
    out0[4 * flat + 3] = seen[lane] + WaveActiveSum(lane) + WaveGetLaneIndex();
}
