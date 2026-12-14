#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint a = words[i];
    bool odd = (a & 1) != 0;
    out0[8 * i + 0] = WaveActiveSum(a & 0xffff);
    out0[8 * i + 1] = WavePrefixSum(a & 0xff);
    out0[8 * i + 2] = WaveActiveCountBits(odd) | WavePrefixCountBits(odd) << 8 | WaveGetLaneIndex() << 16 | WaveGetLaneCount() << 24;
    out0[8 * i + 3] = WaveActiveBitOr(a) ^ WaveActiveBitAnd(a | 0xff00ff00) ^ WaveActiveBitXor(a);
    out0[8 * i + 4] = WaveActiveMin(a) + WaveActiveMax(a >> 1);
    out0[8 * i + 5] = WaveReadLaneFirst(a) ^ WaveReadLaneAt(a, 37);
    out0[8 * i + 6] = (WaveActiveAnyTrue(a == 0) ? 1 : 0) | (WaveActiveAllTrue(a != 0) ? 2 : 0) | (WaveIsFirstLane() ? 4 : 0);
    if (odd)
    {
        out0[8 * i + 7] = WaveActiveSum(a >> 16) + WavePrefixCountBits((a & 2) != 0) + WaveReadLaneFirst(a);
    }
}
