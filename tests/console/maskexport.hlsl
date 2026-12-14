#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define SAMPLES 4
#define GROUPS 2

struct Pixel
{
    float4 colour : SV_Target0;
    uint4 seen : SV_Target1;
    float depth : SV_Depth;
    uint mask : SV_Coverage;
};

Pixel pixel(Vertex i)
{
    Pixel o;
    uint2 at = uint2(i.position.xy);
    o.colour = float4(i.uv, i.position.z, i.colour.x);
    o.mask = (i.id & 1) != 0 ? 0x5 : ~(at.x * 3 + at.y + i.id);
    o.seen = uint4(o.mask, i.id, at);
    o.depth = (i.id & 2) != 0 ? i.position.z * 0.5 : frac(i.uv.y) * 0.25 + 0.5;
    return o;
}
