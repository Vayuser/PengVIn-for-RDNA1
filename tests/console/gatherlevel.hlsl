#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_FLOAT, R32G32B32A32_FLOAT
#define GROUPS 2

struct Pixel
{
    float4 level : SV_Target0;
    float4 shifted : SV_Target1;
    float4 clamped : SV_Target2;
};

float4 gathered(uint level, float2 uv, int2 offset)
{
    int side = 32 >> level;
    int2 low = int2(floor(uv * side - 0.5)) + offset;
    int2 high = clamp(low + 1, 0, side - 1);
    low = clamp(low, 0, side - 1);
    return float4(colours.Load(int3(low.x, high.y, level)).x, colours.Load(int3(high, level)).x, colours.Load(int3(high.x, low.y, level)).x,
                  colours.Load(int3(low, level)).x);
}

Pixel pixel(Vertex i)
{
    Pixel o;
    uint2 at = uint2(i.position.xy);
    uint level = (at.x + at.y + i.id) % 6;
    uint side = 32 >> level;
    float2 uv = (float2(at * 3 + i.id & (side - 1)) + 0.75) / side;
#ifdef __XBOX_SCARLETT
    o.level = colours.XB_GatherLevel(nearest, uv, level);
    o.shifted = colours.XB_GatherLevel(nearest, uv, level, int2(1, -2));
#else
    o.level = gathered(level, uv, int2(0, 0));
    o.shifted = gathered(level, uv, int2(1, -2));
#endif
    float2 smooth_uv = i.uv * 0.37 + 0.011 * i.id;
    float least = (i.id & 7) * 0.5;
    o.clamped = colours.SampleGrad(stretched, smooth_uv, ddx(smooth_uv) * 4, ddy(smooth_uv) * 0.5, int2(0, 0), least);
    o.clamped += colours.SampleGrad(smooth, smooth_uv * 2, ddx(smooth_uv), ddy(smooth_uv) * 3, int2(-1, 2), least + 0.25);
    return o;
}
