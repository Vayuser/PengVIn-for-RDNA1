#include "draw.hlsli"
#define COMPILE -D__XBOX_ENABLE_WAVE32=1
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define GROUPS 3

struct Vertex
{
    float4 position : SV_Position;
    float4 colour : COLOUR;
    nointerpolation uint3 id : ID;
};

struct Face
{
    bool hidden : SV_CullPrimitive;
};

struct Pixel
{
    float4 colour : SV_Target0;
    uint4 ids : SV_Target1;
};

groupshared uint tally[64];
groupshared float carried[64];

[numthreads(64, 1, 1)]
[outputtopology("triangle")]
void mesh(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID, out vertices Vertex v[64], out indices uint3 faces[64], out primitives Face f[64])
{
    uint kept = 12 + 4 * group.x;
    SetMeshOutputCounts(3 * kept, kept);
    uint sum = constants[group.x].y;
    for (uint k = 0; k < (thread & 7); k++)
        sum = sum * 0x9e3779b1 + words[(sum >> 22) + thread];
    tally[thread] = sum;
    carried[thread] = real(sum >> 12);
    GroupMemoryBarrierWithGroupSync();
    uint face = thread / 3 + 21 * group.x;
    uint tip = thread % 3;
    Vertex o;
    o.position = corner(face, tip, 8, 8);
    o.colour = float4(carried[63 - thread], carried[thread ^ 1], tally[(thread + 5) & 63] & 255, sum >> 24);
    o.id = uint3(face, tally[face * 3 & 63], tally[63 - face % 64] >> 8);
    v[thread] = o;
    if (thread < kept)
    {
        faces[thread] = uint3(0, 1, 2) + 3 * thread;
        Face q;
        q.hidden = (tally[thread] & 0x700) == 0x300;
        f[thread] = q;
    }
}

Pixel pixel(Vertex i)
{
    Pixel o;
    o.colour = i.colour;
    o.ids = uint4(i.id, uint(i.position.x) + 128 * uint(i.position.y));
    return o;
}
