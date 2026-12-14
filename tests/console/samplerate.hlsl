#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define DEPTH D32_FLOAT
#define SAMPLES 4
#define GROUPS 2

struct Sampled
{
    sample float4 position : SV_Position;
    sample float4 colour : COLOUR;
    sample float2 uv : UV;
    nointerpolation uint id : ID;
};

struct Pixel
{
    float4 colour : SV_Target0;
    uint4 seen : SV_Target1;
};

Pixel pixel(Sampled i, uint sample : SV_SampleIndex, uint coverage : SV_Coverage)
{
    Pixel o;
    o.colour = float4(i.uv, i.colour.x - i.colour.y, i.position.x - floor(i.position.x));
    o.seen = uint4(sample, coverage, i.id, asuint(i.position.y));
    return o;
}
