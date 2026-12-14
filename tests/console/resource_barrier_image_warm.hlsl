#define COMPILE -D__XBOX_PLAIN_CACHE=1
#define IMAGE_ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(UAV(u2, numDescriptors = 1))"
RWStructuredBuffer<uint> out0 : register(u0);
#ifdef __XBOX_PLAIN_CACHE
RWTexture2D<uint> scratchImage : register(u2);
#else
globallycoherent RWTexture2D<uint> scratchImage : register(u2);
#endif

uint2 coords(uint i) { return uint2(i & 63, i >> 6); }

[RootSignature(IMAGE_ROOT)]
[numthreads(1024, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint groupIndex = group.x + 3 * (group.y + 2 * group.z);
    if (groupIndex >= 6) return;
    uint baseWord = groupIndex * 1024;
    uint i = baseWord + lane;
    uint partner = baseWord + (lane ^ (64u << (group.x == 2 ? 3 : group.x)));
    scratchImage[coords(i)] = 0x22220000u | (i + 1);
    DeviceMemoryBarrierWithGroupSync();
    uint old = scratchImage[coords(partner)];
    DeviceMemoryBarrierWithGroupSync();
    scratchImage[coords(i)] = 0x44440000u | (i + 1);
    DeviceMemoryBarrierWithGroupSync();
    uint next = scratchImage[coords(partner)];
    out0[i] = next ^ (old == (0x22220000u | (partner + 1)) ? 0u : 0x80000000u);
}
