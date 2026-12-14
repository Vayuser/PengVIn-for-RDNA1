#include "tiles.hlsli"
#define TARGETS R32G32B32A32_UINT
#define GROUPS 2

struct Pixel
{
    uint4 colour : SV_Target0;
    uint coverage : SV_Coverage;
};

Pixel pixel(Vertex i)
{
    const uint2 at = uint2(i.position.xy);
    const uint pattern = (at.x ^ at.y ^ i.id) & 3;
    Pixel o;
    o.colour = uint4(i.id + 1, at, 0xabcdu);
    // A one-sample target observes bit 0, not any of the upper bits.
    o.coverage = (pattern & 1) | ((pattern & 2) ? 0xfffffffeu : 0u);
    return o;
}
