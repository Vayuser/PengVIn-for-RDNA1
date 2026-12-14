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
    uint64_t w = (uint64_t)b << 32 | a;
    uint row = g * 8;
    uint2 crowd = uint2(lane & 7, 0);
    uint2 own = uint2(lane, 0);
    uint64_t wold;

    InterlockedMax(wide[crowd + uint2(0, row + 0)], w);
    InterlockedMin(wide[crowd + uint2(0, row + 1)], w);
    InterlockedOr(wide[crowd + uint2(0, row + 2)], w);
    InterlockedXor(wide[crowd + uint2(0, row + 3)], w);
    InterlockedAdd(wide[crowd + uint2(0, row + 4)], w);
    InterlockedAnd(wide[crowd + uint2(0, row + 5)], w | 0x0f0f0f0f0f0f0f0full);
    uint64_t wseen;
    InterlockedOr(wide[own + uint2(0, row + 6)], 0, wseen);
    InterlockedCompareExchange(wide[own + uint2(0, row + 6)], wseen, w, wold);
    out0[12288 + 2 * i + 0] = (uint)wold;
    out0[12288 + 2 * i + 1] = (uint)(wold >> 32);
    InterlockedAdd(wide[own + uint2(0, row + 7)], w, wold);
    out1[8192 + 4 * i + 3] = (uint)(wold >> 32);

    DeviceMemoryBarrierWithGroupSync();

    for (uint r = 0; r < 8; r++) {
        uint2 at = uint2(lane, row + r);
        uint64_t wnow;
        InterlockedOr(wide[at], 0, wnow);
        out0[2 * ((row + r) * 64 + lane) + 0] = (uint)wnow;
        out0[2 * ((row + r) * 64 + lane) + 1] = (uint)(wnow >> 32);
    }
}
