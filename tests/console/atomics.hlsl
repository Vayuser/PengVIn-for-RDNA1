#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint i = 64 * (group.x + 3 * (group.y + 2 * group.z)) + lane;
    uint a = words[i];
    uint old;
    InterlockedAdd(out1[0], a & 0xff, old);
    InterlockedAdd(out1[1 + (a & 7)], 1);
    InterlockedOr(out1[16 + (i & 3)], 1u << (i >> 2 & 31));
    InterlockedXor(out1[20], a);
    InterlockedMax(out1[21], a);
    InterlockedMin(out1[22 + (i >> 7)], a);
    InterlockedAnd(out1[32 + (i & 1)], a | 0xffff0000);
    uint before;
    InterlockedExchange(out1[1024 + i], a, before);
    uint seen;
    InterlockedCompareExchange(out1[2048 + i], 0, a | 1, seen);
    out0[i] = seen + before;
}
