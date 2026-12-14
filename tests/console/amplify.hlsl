#include "draw.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define GROUPS 3

struct Carried
{
    uint picks[32];
    float4 tint;
    uint group;
    uint count;
};

struct Vertex
{
    float4 position : SV_Position;
    float4 colour : COLOUR;
    nointerpolation uint3 id : ID;
};

struct Pixel
{
    float4 colour : SV_Target0;
    uint4 ids : SV_Target1;
};

groupshared Carried carried;

[numthreads(32, 1, 1)]
void amplify(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID)
{
    bool kept = (words[thread + 32 * group.x] & 3) != 0;
    if (kept)
        carried.picks[WavePrefixCountBits(kept)] = thread + 32 * group.x;
    uint count = WaveActiveCountBits(kept);
    if (thread == 0)
    {
        carried.tint = float4(real(group.x), real(group.x + 1), group.x, count);
        carried.group = group.x ^ constants[4].z;
        carried.count = count;
    }
    DispatchMesh((count + 7) / 8, 1, 1, carried);
}

[numthreads(24, 1, 1)]
[outputtopology("triangle")]
void mesh(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID, in payload Carried from, out vertices Vertex v[24], out indices uint3 faces[24])
{
    uint here = min(8, from.count - 8 * group.x);
    SetMeshOutputCounts(3 * here, here);
    uint face = from.picks[min(8 * group.x + thread / 3, 31)];
    Vertex o;
    o.position = corner(face, thread % 3, 16, 8);
    o.colour = from.tint + float4(real(face), thread % 3, group.x, 0);
    o.id = uint3(face, from.group, from.count);
    v[thread] = o;
    if (thread < here)
        faces[thread] = uint3(0, 1, 2) + 3 * thread;
}

Pixel pixel(Vertex i)
{
    Pixel o;
    o.colour = i.colour;
    o.ids = uint4(i.id, uint(i.position.x) + 128 * uint(i.position.y));
    return o;
}
