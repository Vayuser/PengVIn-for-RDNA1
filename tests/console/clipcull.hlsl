#include "draw.hlsli"
#define TARGETS R32G32B32A32_UINT
#define DRAW 30, 1

struct Vertex
{
    float4 position : SV_Position;
    float3 clip : SV_ClipDistance0;
    float4 cull : SV_CullDistance0;
    float cull_last : SV_CullDistance1;
    nointerpolation uint face : FACE;
};

Vertex vertex(uint id : SV_VertexID)
{
    uint face = id / 3;
    uint tip = id % 3;
    Vertex o;
    // Place identical triangles on whole-pixel translations of the 128 x 128 canvas.
    float2 origin = float2(24 * (face % 5), 48 * (face / 5));
    float2 at = origin + float2(tip == 1 ? 20 : 2, tip == 2 ? 38 : 2);
    o.position = float4(at.x / 64 - 1, 1 - at.y / 64, 0.5, 1);
    o.face = face;
    // One control, three partially clipped triangles, five rejected triangles,
    // and a triangle that must keep its full area despite two negative vertices.
    float cut = tip == 0 ? -1.0 : 2.0;
    o.clip = float3(face == 1 ? cut : 1, face == 2 ? cut : 1, face == 3 ? cut : 1);
    o.cull = float4(face == 4 ? -1 : 1, face == 5 ? -1 : 1,
                   face == 6 ? -1 : 1, face == 7 ? -1 : 1);
    o.cull_last = face == 8 || (face == 9 && tip != 0) ? -1 : 1;
    return o;
}

uint4 pixel(Vertex i) : SV_Target0
{
    return uint4(i.face + 1, 7, 11, 19);
}
