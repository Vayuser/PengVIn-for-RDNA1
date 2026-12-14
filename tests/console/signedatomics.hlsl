#define SIGNED "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
#define BACKEND ACO

StructuredBuffer<uint> words : register(t0);
RWStructuredBuffer<uint> out0 : register(u0);
RWStructuredBuffer<int> out1 : register(u1);

[RootSignature(SIGNED)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint i = 64 * (group.x + 3 * (group.y + 2 * group.z)) + lane;
    int a = (int)words[i];
    InterlockedMin(out1[a & 7], a);
    InterlockedMax(out1[8 + (a & 7)], a);
    InterlockedAdd(out1[16 + (i & 3)], -(a >> 20));
    int before;
    InterlockedMin(out1[1024 + i], a, before);
    int seen;
    InterlockedMax(out1[2048 + i], a >> 4, seen);
    int taken;
    InterlockedAdd(out1[3072 + i], -(a >> 2), taken);
    out0[i] = (uint)(before ^ seen ^ taken);
}
