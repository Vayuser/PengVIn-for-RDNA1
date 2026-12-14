#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define GROUPS 3

struct Pixel
{
    float4 colour : SV_Target0;
    uint4 seen : SV_Target1;
    float depth : SV_Depth;
};

Pixel pixel(Vertex i, bool front : SV_IsFrontFace)
{
    Pixel o;
    uint2 at = uint2(i.position.xy);
    if ((at.x + at.y & 3) == (i.id & 3))
        discard;
    clip(i.uv.x - 0.125 * (i.id & 7));
    o.colour = float4(i.position.zw, i.uv);
    o.seen = uint4(i.id, front ? 1 : 2, at);
    if ((i.id & 8) != 0 && i.colour.x > i.colour.y)
        discard;
    o.depth = (i.id & 16) != 0 ? i.position.z * 0.5 : frac(i.uv.y) * 0.25 + 0.5;
    return o;
}
