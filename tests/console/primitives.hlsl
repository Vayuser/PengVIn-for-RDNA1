#include "draw.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define GROUPS 4

struct Vertex
{
    float4 position : SV_Position;
    float4 colour : COLOR0;
    float2 uv : TEXCOORD0;
};

struct Primitive
{
    nointerpolation uint id : ID;
    nointerpolation float3 flat : FLAT;
};

struct Pixel
{
    float4 colour : SV_Target0;
    uint4 ids : SV_Target1;
};

[numthreads(96, 1, 1)]
[outputtopology("triangle")]
void mesh(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID, out vertices Vertex v[96], out indices uint3 triangles[96], out primitives Primitive p[96])
{
    SetMeshOutputCounts(96, 32);
    uint face = thread / 3 + 32 * group.x;
    Vertex o;
    o.position = corner(face, thread % 3, 16, 8);
    o.colour = float4(real(thread), real(thread + 7), real(face), 1) * (constants[1].x & 255) / 64.0;
    o.uv = float2(thread % 3 == 1, thread % 3 == 2);
    v[thread] = o;
    if (thread < 32)
    {
        triangles[thread] = uint3(0, 1, 2) + 3 * thread;
        Primitive q;
        q.id = thread + 32 * group.x ^ constants[2].y;
        q.flat = float3(real(thread * 5), group.x, words[thread]);
        p[thread] = q;
    }
}

Pixel pixel(Vertex i, Primitive q)
{
    Pixel o;
    o.colour = i.colour + float4(i.uv, q.flat.xy);
    o.ids = uint4(q.id, asuint(q.flat.z), uint2(i.position.xy));
    return o;
}
