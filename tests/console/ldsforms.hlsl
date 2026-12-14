#include "root.hlsli"
#define BACKEND ACO

groupshared uint4 quads[64];
groupshared uint4 mirrored[64];
groupshared uint2 pairs[128];
groupshared uint3 triples[64];
groupshared uint singles[256];
groupshared uint tallies[8];

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint lane : SV_GroupIndex, uint3 group : SV_GroupID)
{
    uint i = id.x;
    uint4 w = uint4(words[4 * i], words[4 * i + 1], words[4 * i + 2], words[4 * i + 3]);
    if (lane < 8)
        tallies[lane] = lane == 1 ? 0xffffffff : lane == 4 ? group.x * 3 : constants[lane].x;
    quads[lane] = w;
    mirrored[63 - lane] = w.wzyx + lane;
    pairs[lane] = w.xy;
    pairs[lane + 64] = w.zw;
    triples[lane] = w.yzw;
    singles[lane] = w.x ^ w.w;
    singles[lane + 128] = w.y + lane;
    GroupMemoryBarrierWithGroupSync();

    InterlockedAdd(tallies[0], w.x & 0xffff);
    InterlockedMin(tallies[1], w.y);
    InterlockedMax(tallies[2], w.z);
    InterlockedOr(tallies[3], 1u << (w.w & 31));
    uint swapped;
    InterlockedExchange(singles[lane + 128], w.x + lane, swapped);
    uint slot = 0xffffffff;
    if ((w.x & 3) != 0)
        InterlockedAdd(tallies[4], 1, slot);
    GroupMemoryBarrierWithGroupSync();

    uint j = (lane * 5 + 1) & 63;
    uint2 low = quads[j].xy;
    uint2 high = quads[j].zw;
    uint2 back = mirrored[(lane + 9) & 63].zw;
    uint2 p = pairs[(lane + 3) & 63];
    uint2 r = pairs[64 + ((lane * 3) & 63)];
    uint3 t = triples[(lane + 17) & 63];
    uint s = singles[lane] + singles[lane + 128] * 3;
    out0[16 * i + 0] = low.x;
    out0[16 * i + 1] = low.y ^ high.x;
    out0[16 * i + 2] = high.y;
    out0[16 * i + 3] = back.x - back.y;
    out0[16 * i + 4] = p.x + r.y;
    out0[16 * i + 5] = p.y ^ r.x;
    out0[16 * i + 6] = t.x;
    out0[16 * i + 7] = t.y - t.z;
    out0[16 * i + 8] = s;
    out0[16 * i + 9] = swapped;
    out0[16 * i + 10] = slot;
    out0[16 * i + 11] = tallies[4] ^ tallies[lane & 7];
    out0[16 * i + 12] = tallies[0];
    out0[16 * i + 13] = tallies[1];
    out0[16 * i + 14] = tallies[2];
    out0[16 * i + 15] = tallies[3];
}
