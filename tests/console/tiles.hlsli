#include "draw.hlsli"

struct Vertex
{
    float4 position : SV_Position;
    float4 colour : COLOUR;
    float2 uv : UV;
    nointerpolation uint id : ID;
};

[numthreads(96, 1, 1)]
[outputtopology("triangle")]
void mesh(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID, out vertices Vertex v[96], out indices uint3 faces[96])
{
    SetMeshOutputCounts(96, 32);
    uint face = thread / 3 + 32 * group.x;
    uint tip = thread % 3;
    float4 at = corner(face, tip, 8, 8);
    float w = 1 + 0.5 * tip + 0.25 * (face & 3);
    Vertex o;
    o.position = float4(at.xy * w, at.z * w, w);
    o.colour = float4(real(thread), real(thread + 7), real(face), real(face + tip));
    o.uv = float2(tip == 1, tip == 2) * (1 + (face & 7));
    o.id = face;
    v[thread] = o;
    if (thread < 32)
        faces[thread] = ((face + group.x) & 1) != 0 ? uint3(0, 2, 1) + 3 * thread : uint3(0, 1, 2) + 3 * thread;
}
