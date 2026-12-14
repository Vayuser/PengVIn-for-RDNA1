#define ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(UAV(u2, numDescriptors = 2))"

cbuffer Constants : register(b0)
{
    uint4 constants[16];
};
StructuredBuffer<uint> words : register(t0);
StructuredBuffer<float> reals : register(t1);
RWStructuredBuffer<uint> out0 : register(u0);
RWStructuredBuffer<uint> out1 : register(u1);
RWTexture2D<uint> narrow : register(u2);
RWTexture2D<uint64_t> wide : register(u3);

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint g = group.x + 3 * (group.y + 2 * group.z);
    uint i = g * 64 + lane;
    uint a = words[i];
    uint b = words[i + 1024];
    uint row = g * 8;
    uint2 crowd = uint2(lane & 7, 0);
    uint2 own = uint2(lane, 0);
    uint old;

    InterlockedOr(narrow[crowd + uint2(0, row + 0)], a);
    InterlockedXor(narrow[crowd + uint2(0, row + 1)], a);
    InterlockedMax(narrow[crowd + uint2(0, row + 2)], a);
    InterlockedMin(narrow[crowd + uint2(0, row + 3)], a);
    InterlockedAdd(narrow[crowd + uint2(0, row + 4)], a);
    InterlockedAnd(narrow[crowd + uint2(0, row + 5)], a | 0x0f0f0f0f);
    uint seen;
    InterlockedOr(narrow[own + uint2(0, row + 6)], 0, seen);
    InterlockedCompareExchange(narrow[own + uint2(0, row + 6)], seen, a, old);
    out1[8192 + 4 * i + 0] = old;
    InterlockedCompareExchange(narrow[own + uint2(0, row + 6)], seen, b, old);
    out1[8192 + 4 * i + 1] = old;
    InterlockedAdd(narrow[own + uint2(0, row + 7)], b, old);
    out1[8192 + 4 * i + 2] = old;

    DeviceMemoryBarrierWithGroupSync();

    for (uint r = 0; r < 8; r++) {
        uint2 at = uint2(lane, row + r);
        uint now;
        InterlockedOr(narrow[at], 0, now);
        out1[(row + r) * 64 + lane] = now;
    }
}
