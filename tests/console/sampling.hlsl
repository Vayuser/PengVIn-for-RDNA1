#define GATHER_FIXTURE
#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_FLOAT, R32G32B32A32_FLOAT, R32G32B32A32_FLOAT
#define GROUPS 2

struct Pixel
{
    float4 plain : SV_Target0;
    float4 chosen : SV_Target1;
    float4 fetched : SV_Target2;
    float4 shaped : SV_Target3;
};

Pixel pixel(Vertex i)
{
    Pixel o;
    float2 uv = i.uv * 0.37 + 0.011 * i.id;
    uint2 at = uint2(i.position.xy);
    o.plain = colours.Sample(smooth, uv) + colours.Sample(nearest, uv * 3) + colours.Sample(mirrored, uv * 5);
    o.chosen = colours.SampleLevel(smooth, uv, (i.id & 7) * 0.5) + colours.SampleBias(smooth, uv * 2, 1.5) + colours.SampleGrad(stretched, uv, ddx(uv) * 4, ddy(uv) * 0.5);
    uint width, height, levels;
    colours.GetDimensions(i.id & 3, width, height, levels);
    o.fetched = colours.Load(int3(at & 15, i.id & 1)) + floats.Load(int3(at.yx & 15, 0)) * float4(width, height, levels, 1);
    o.fetched += colours.Gather(gatherClamp, uv) + colours.GatherBlue(gatherClamp, uv, int2(1, -2));
    o.shaped = floats.SampleLevel(nearest, uv, 0) + layers.Sample(smooth, float3(uv, i.id & 3)) + volume.SampleLevel(smooth, float3(uv, i.uv.x), 1) + layers.Load(int4(at & 7, i.id & 3, 1));
    o.shaped.w = colours.CalculateLevelOfDetail(smooth, uv * (1 + (i.id & 3)));
    return o;
}
