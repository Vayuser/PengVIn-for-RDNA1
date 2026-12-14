// Based on PedroRBC's amplification linkage fixture in issue #7.
#include "draw.hlsli"
#define COMPILE -enable-16bit-types -D__XBOX_ENABLE_SIGNATURE_PACKING=1
#define TARGETS R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define GROUPS 3

struct Carried
{
    uint picks[32];
    uint group;
    uint count;
};

struct Vertex
{
    float4 position : SV_Position;
    nointerpolation uint3 id : ID;
};

struct Face
{
    nointerpolation uint marker : MARKER;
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
        carried.group = group.x ^ constants[4].z;
        carried.count = count;
    }
    DispatchMesh((count + 7) / 8, 1, 1, carried);
}

[numthreads(24, 1, 1)]
[outputtopology("triangle")]
void mesh(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID, in payload Carried from, out vertices Vertex v[24], out indices uint3 faces[24], out primitives Face primitive[24])
{
    uint here = min(8, from.count - 8 * group.x);
    SetMeshOutputCounts(3 * here, here);
    uint face = from.picks[min(8 * group.x + thread / 3, 31)];
    Vertex o;
    o.position = corner(face, thread % 3, 16, 8);
    o.id = uint3(face, from.group, from.count);
    v[thread] = o;
    if (thread < here)
    {
        faces[thread] = uint3(0, 1, 2) + 3 * thread;
        Face p;
        p.marker = from.picks[8 * group.x + thread] + 1;
        primitive[thread] = p;
    }
}

// DXIL packs marker into the fourth component of the same input row as id.
uint4 pixel(Vertex i, Face p) : SV_Target0
{
    return uint4(i.id, p.marker);
}
