#include "root.hlsli"
#define TYPED "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(SRV(t2, numDescriptors = 1))"

Buffer<float3> packed : register(t2);

[RootSignature(TYPED)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x + 192 * (id.y + 2 * id.z);
    // Move the exponent bits so the check compares NaN payloads as ordinary words.
    uint3 bits = asuint(packed[i]) ^ 0x7f800000u;
    out0[3 * i + 0] = bits.x;
    out0[3 * i + 1] = bits.y;
    out0[3 * i + 2] = bits.z;
}
