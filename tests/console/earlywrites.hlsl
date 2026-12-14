#include "draw.hlsli"
#undef ROOT
#define ROOT "RootFlags(0), CBV(b0), SRV(t0), SRV(t1), DescriptorTable(SRV(t2, numDescriptors = 4)), DescriptorTable(Sampler(s0, numDescriptors = 4)), UAV(u0), UAV(u1)"
#define TARGETS R32G32B32A32_FLOAT
#define DEPTH D32_FLOAT
#define DRAW 48, 1
// Word 0 is uncovered. (42,105) sees faces 0,1; (48,94) sees faces 1,4,5.
// Depth rises from face 0 to 1, and face 4 is behind both 1 and 5.
#define EXPECT_U0 0:0 13482:1 12080:2
#define EXPECT_U1 0:0 13482:1 12080:34

RWStructuredBuffer<uint> counts : register(u0);
RWStructuredBuffer<uint> faces : register(u1);

struct Vertex
{
    float4 position : SV_Position;
    nointerpolation uint face : FACE;
    float2 uv : UV;
};

Vertex vertex(uint id : SV_VertexID)
{
    uint face = id / 3;
    uint tip = id % 3;
    float2 centre = float2(face % 4, face / 4) * 0.375 - 0.625;
    float2 reach = float2(tip == 1 ? 0.75 : -0.25, tip == 2 ? 0.75 : -0.25);
    Vertex o;
    o.position = float4(centre + reach, (face * 7 % 16 + 1) / 32.0, 1);
    o.face = face;
    o.uv = float2(tip == 1, tip == 2);
    return o;
}

[earlydepthstencil]
float4 pixel(Vertex i) : SV_Target0
{
    uint2 at = uint2(i.position.xy);
    uint cell = at.y * 128 + at.x;
    InterlockedAdd(counts[cell], 1);
    InterlockedOr(faces[cell], 1u << i.face);
    if ((i.face & 3) == 3 && ((at.x ^ at.y) & 4) != 0)
        discard;
    return float4(i.uv, i.face, i.position.z);
}
