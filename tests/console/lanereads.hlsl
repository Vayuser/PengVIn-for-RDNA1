#include "root.hlsli"
#define BACKEND ACO
#define STRICT 0

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint a = words[i];
    uint b = words[i + 256];
    float f = reals[i];
    float g = reals[i + 256];
    float whole = (float)(a & 0xffff);

    if (-QuadReadAcrossY(g) > f)
        out0[16 * i + 15] = a + b;

    uint4 ballot = WaveActiveBallot((a & 3) == 1);
    uint picked = 0;
    while (ballot.x != 0)
    {
        uint l = firstbitlow(ballot.x);
        ballot.x &= ~(1u << l);
        picked += WaveReadLaneAt(a, l);
    }

    out0[16 * i + 0] = asuint(QuadReadAcrossX(f) + g);
    out0[16 * i + 1] = asuint(abs(QuadReadAcrossX(g)) + f);
    out0[16 * i + 2] = asuint(max(abs(QuadReadAcrossDiagonal(f)), g));
    out0[16 * i + 3] = asuint(max(QuadReadAcrossY(g), f));
    out0[16 * i + 4] = (-QuadReadAcrossY(f) > g ? 1u : 0u) | (QuadReadAcrossX(g) > f ? 2u : 0u);
    out0[16 * i + 5] = asuint(WaveActiveSum(whole));
    out0[16 * i + 6] = asuint(WavePrefixSum(whole));
    out0[16 * i + 7] = WavePrefixSum(a & 0xff);
    out0[16 * i + 8] = WaveReadLaneAt(a, (a >> 3) & 63);
    out0[16 * i + 9] = picked;
    out0[16 * i + 10] = asuint(QuadReadAcrossDiagonal(g) - f);
    out0[16 * i + 11] = asuint(1.0 / QuadReadAcrossY(f));
    out0[16 * i + 12] = (uint)QuadReadAcrossX(g);
    out0[16 * i + 13] = (uint)WaveActiveMax((int)a);

    uint64_t x = a | (uint64_t)b << 32;
    uint64_t y = b | (uint64_t)words[i + 512] << 32;
    out0[16 * i + 14] = (x != y ? 1u : 0u) | ((int64_t)x < (int64_t)y ? 2u : 0u);
    if (x < y)
        out1[2 * i + 0] = a ^ b;
    if ((int64_t)x != (int64_t)(y ^ 3))
        out1[2 * i + 1] = b - a;
}
