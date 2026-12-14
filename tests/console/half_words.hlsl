#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint word = words[i];
    uint packed = (word & 0x83ff83ff) | 0x3c003c00;
    // Pair subnormals with infinities and NaNs with signed zero, in both orders.
    uint edge = (i & 1) == 0 ? 0x00017c00 : 0x7e010000;
    edge = (i & 2) == 0 ? edge : (edge << 16) | (edge >> 16);
    edge |= word & 0x80008000;
    out0[4 * i] = asuint(f16tof32(packed));
    out0[4 * i + 1] = asuint(f16tof32(packed >> 16));
    out0[4 * i + 2] = asuint(f16tof32(edge));
    out0[4 * i + 3] = asuint(f16tof32(edge >> 16));
}
