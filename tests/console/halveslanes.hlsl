#include "draw.hlsli"
#include "half_derivative.hlsli"
#define COMPILE -enable-16bit-types -D__XBOX_ENABLE_SIGNATURE_PACKING=1
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_FLOAT, R32G32B32A32_FLOAT, R32G32B32A32_UINT, R32G32B32A32_FLOAT
#define GROUPS 2

struct Vertex
{
    float4 position : SV_Position;
    float16_t4 tint : TINT;
    float16_t4 glow : GLOW;
    float16_t2 uv : UV;
    float16_t3 normal : NORMAL;
    float4 whole : WHOLE;
    nointerpolation uint id : ID;
};

struct Pixel
{
    float4 tint : SV_Target0;
    float4 glow : SV_Target1;
    float4 mixed : SV_Target2;
    uint4 ids : SV_Target3;
    float4 lanes : SV_Target4;
};

[numthreads(96, 1, 1)]
[outputtopology("triangle")]
void mesh(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID, out vertices Vertex v[96], out indices uint3 faces[96])
{
    SetMeshOutputCounts(96, 32);
    uint face = thread / 3 + 32 * group.x;
    uint tip = thread % 3;
    float4 at = corner(face, tip, 8, 8);
    float w = 1 + 0.5 * tip;
    Vertex o;
    o.position = float4(at.xy * w, at.z * w, w);
    o.tint = float16_t4(real(thread), real(thread + 7), real(face), tip);
    o.glow = float16_t4(tip == 0, tip == 1, tip == 2, real(thread * 3)) * float16_t(1 + (face & 3));
    o.uv = float16_t2(tip == 1, tip == 2) * float16_t(face & 7);
    o.normal = float16_t3(real(face + tip), real(face * 2 + tip), w);
    o.whole = float4(real(thread + 1), real(thread + 2), face, tip);
    o.id = face;
    v[thread] = o;
    if (thread < 32)
        faces[thread] = uint3(0, 1, 2) + 3 * thread;
}

Pixel pixel(Vertex i)
{
    Pixel o;
    o.tint = i.tint;
    o.glow = i.glow;
    o.mixed = float4(i.uv, i.normal.xy) + i.whole * float4(1, 1, 0, 0) + float4(0, 0, i.normal.z, half_ddx(i.uv.x));
    o.ids = uint4(i.id, f32tof16(i.tint.x), asuint(i.whole.z), uint(i.position.x));
    o.lanes = float4(QuadReadLaneAt(i.uv.x, 0), QuadReadLaneAt(i.uv.x, 1), half_ddx(i.uv.x), i.uv.x);
    return o;
}
