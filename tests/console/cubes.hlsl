#define GATHER_FIXTURE
#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_FLOAT

struct Pixel
{
    float4 plain : SV_Target0;
    float4 chosen : SV_Target1;
};

Pixel pixel(Vertex i)
{
    Pixel o;
    float3 direction = float3(i.uv * 2 - 1, frac(i.colour.z) - 0.5) + float3(0.1, -0.3, 0.2) * (i.id & 7);
    float3 flipped = float3(-direction.z, direction.x, -direction.y);
    o.plain = sky.Sample(smooth, direction) + sky.Sample(nearest, flipped) * 0.5;
    o.chosen = sky.SampleLevel(smooth, direction, (i.id & 3) * 0.75) + sky.SampleBias(smooth, flipped, 1.0) + sky.Gather(gatherClamp, direction);
    return o;
}
