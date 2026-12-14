#define COMPILE -D__XBOX_PLAIN_CACHE=1
#define ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
RWStructuredBuffer<uint> out0 : register(u0);
#ifdef __XBOX_PLAIN_CACHE
RWStructuredBuffer<uint> out1 : register(u1);
#else
// The PC reference must bypass stale cache lines as well. A plain PC UAV can agree on old data.
globallycoherent RWStructuredBuffer<uint> out1 : register(u1);
#endif

[RootSignature(ROOT)]
[numthreads(1024, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint groupIndex = group.x + 3 * (group.y + 2 * group.z);
    uint baseWord = groupIndex * 1024;
    uint i = baseWord + lane;
    uint partner = baseWord + (lane ^ (64u << (group.x == 2 ? 3 : group.x)));
    out1[i] = 0x22220000u | (i + 1);
    DeviceMemoryBarrierWithGroupSync();
    uint old = out1[partner];
    DeviceMemoryBarrierWithGroupSync();
    out1[i] = 0x44440000u | (i + 1);
    DeviceMemoryBarrierWithGroupSync();
    uint next = out1[partner];
    out0[i] = next ^ (old == (0x22220000u | (partner + 1)) ? 0u : 0x80000000u);
}
