#include "draw.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define DRAW 96, 2

struct Vertex
{
    float4 position : SV_Position;
    float4 bent : BENT;
    noperspective float4 level : LEVEL;
    nointerpolation uint4 ids : IDS;
    centroid float3 mid : MID;
    float single : SINGLE;
};

struct Pixel
{
    float4 bent : SV_Target0;
    float4 level : SV_Target1;
    uint4 ids : SV_Target2;
};

Vertex vertex(uint id : SV_VertexID, uint instance : SV_InstanceID)
{
    uint face = id / 3 + 32 * instance;
    uint tip = id % 3;
    float4 at = corner(face, tip, 8, 8);
    float w = 1 + 0.5 * tip + instance;
    Vertex o;
    o.position = float4(at.xy * w, at.z * w, w);
    o.bent = float4(real(id), real(id + 11), real(face), tip);
    o.level = float4(tip == 0, tip == 1, tip == 2, real(id * 3)) * (1 + face);
    o.ids = uint4(id, instance, face ^ constants[3].x, words[id + 5 * instance]);
    o.mid = float3(real(face + tip), w, instance);
    o.single = real(id * 7 + instance);
    return o;
}

Pixel pixel(Vertex i)
{
    Pixel o;
    o.bent = i.bent + float4(i.mid, i.single);
    o.level = i.level;
    o.ids = i.ids;
    return o;
}
