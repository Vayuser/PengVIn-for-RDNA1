#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_FLOAT

struct Pixel
{
    float4 level : SV_Target0;
    float4 implicit : SV_Target1;
};

Pixel pixel(Vertex i)
{
    Pixel o;
    float2 uv = i.uv * 0.41 + 0.013 * i.id;
    float reference = frac(i.colour.x * 3.7 + 0.002 * i.id);
    o.level.x = depths.SampleCmpLevelZero(shadow, uv, reference);
    o.level.y = depths.SampleCmpLevelZero(shadow, uv * 1.7, reference, int2(1, -1));
    o.level.z = depths.SampleCmpLevelZero(shadow, uv + 0.5, 1 - reference);
    o.level.w = dot(depths.GatherCmp(shadow, uv, reference), float4(1, 2, 4, 8));
    o.implicit.x = depths.SampleCmp(shadow, uv * 2, reference);
    o.implicit.y = depths.SampleCmp(shadow, uv, reference, int2(-2, 1));
    o.implicit.z = depths.Sample(smooth, uv);
    o.implicit.w = depths.Load(int3(uint2(i.position.xy) & 31, 0));
    return o;
}
