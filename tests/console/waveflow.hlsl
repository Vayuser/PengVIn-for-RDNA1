#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint a = words[i];
    uint total = 0;
    uint rounds = 0;
    for (uint k = 0; k < (a & 7); ++k)
    {
        total += WaveActiveSum(a >> k & 0xff) + WavePrefixCountBits((a >> k & 1) != 0);
        rounds += WaveActiveCountBits(true);
        if ((a >> (k + 8) & 3) == 3)
        {
            uint old;
            InterlockedAdd(out1[k], WaveActiveCountBits(true), old);
            total ^= WaveReadLaneFirst(a);
        }
    }
    uint lanes = WaveActiveCountBits((a & 0x10) != 0);
    uint first = WaveReadLaneFirst(i);
    uint slot;
    InterlockedAdd(out1[16], lanes == 0 ? 0 : 1, slot);
    out0[4 * i + 0] = total;
    out0[4 * i + 1] = rounds;
    out0[4 * i + 2] = lanes | first << 8;
    out0[4 * i + 3] = WaveActiveBallot((a & 0x20) != 0).x ^ WaveActiveBallot((a & 0x20) != 0).y;
}
