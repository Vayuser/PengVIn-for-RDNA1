#include "root.hlsli"

#ifdef LDS_CONTROL
groupshared uint sharedToken[1024];
#endif

[RootSignature(ROOT)]
[numthreads(1024, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint groupIndex = group.x + 3 * (group.y + 2 * group.z);
    uint baseWord = groupIndex * 1024;
    uint token = 0x13570000u | (baseWord + lane + 1);
    out1[baseWord + lane] = token;
#ifdef LDS_CONTROL
    sharedToken[lane] = token;
    AllMemoryBarrierWithGroupSync();
#else
    DeviceMemoryBarrierWithGroupSync();
#endif
    uint partner = lane ^ (64u << (group.x == 2 ? 3 : group.x));
    uint observed = out1[baseWord + partner];
#ifdef LDS_CONTROL
    // Put any LDS mismatch in the high bit without hiding a bad buffer value.
    observed ^= (sharedToken[partner] != (0x13570000u | (baseWord + partner + 1))) ? 0x80000000u : 0u;
#endif
    out0[baseWord + lane] = observed;
}
