#include "root.hlsli"

groupshared uint4 wide[128];
groupshared uint spaced[256];

[RootSignature(ROOT)]
[numthreads(128, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint group_id = group.x + 3 * (group.y + 2 * group.z);
    uint row = group_id * 128 + lane;
    uint4 input = uint4(words[4 * row], words[4 * row + 1], words[4 * row + 2], words[4 * row + 3]);
    wide[lane] = input;
    spaced[lane] = input.y ^ 0x12579bdf;
    spaced[lane + 128] = input.w ^ 0x8ace0246;
    GroupMemoryBarrierWithGroupSync();

    uint from = (lane + 65 + (group_id & 7)) & 127;
    uint2 lower = wide[from].xy;
    uint2 upper = wide[(from + 19) & 127].zw;
    uint a = spaced[from];
    uint b = spaced[from + 128];
    out0[6 * row + 0] = lower.x;
    out0[6 * row + 1] = lower.y;
    out0[6 * row + 2] = upper.x;
    out0[6 * row + 3] = upper.y;
    out0[6 * row + 4] = a;
    out0[6 * row + 5] = b;
}
