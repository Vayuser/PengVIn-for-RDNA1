#include "root.hlsli"
#define TYPED "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(SRV(t13, numDescriptors = 1))"

Buffer<float4> halves : register(t13);

[RootSignature(TYPED)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    // Move the exponent bits so the harness compares NaN payloads as ordinary words.
    uint4 bits = asuint(halves[i]) ^ 0x7f800000;
    out0[4 * i + 0] = bits.x;
    out0[4 * i + 1] = bits.y;
    out0[4 * i + 2] = bits.z;
    out0[4 * i + 3] = bits.w;
}
