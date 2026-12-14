#include "tiles.hlsli"
#define TARGETS R32G32B32A32_UINT
#define GROUPS 2
#define COMPILE -D__XBOX_TEST_QUAD_MASK=1
#define QUAD_HIDDEN 6

struct Pixel
{
    uint4 colour : SV_Target0;
#ifndef __XBOX_TEST_QUAD_MASK
    uint coverage : SV_Coverage;
#endif
};

Pixel pixel(Vertex i)
{
    // Work done before the derivative needs the neighbouring helper pixels.
    precise float v = i.position.x * 0.125 + i.position.y * 0.25;
    Pixel o;
    o.colour = uint4(asuint(ddx_fine(v)), asuint(ddy_fine(v)), i.id + 1, 0xabcdu);
#ifndef __XBOX_TEST_QUAD_MASK
    const uint2 at = uint2(i.position.xy) & 1;
    const uint bit = at.x | (at.y << 1);
    o.coverage = 1u ^ ((QUAD_HIDDEN >> bit) & 1);
#endif
    return o;
}
