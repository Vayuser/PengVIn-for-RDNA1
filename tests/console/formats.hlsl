#include "tiles.hlsli"
#define TARGETS R8G8B8A8_UNORM, R16G16B16A16_FLOAT, R10G10B10A2_UNORM, R11G11B10_FLOAT, R32G32B32A32_SINT, R16G16B16A16_UNORM, R8G8B8A8_UNORM_SRGB, R32_UINT
#define GROUPS 2

struct Pixel
{
    float4 bytes : SV_Target0;
    float4 halves : SV_Target1;
    float4 tens : SV_Target2;
    float4 packed : SV_Target3;
    int4 whole : SV_Target4;
    float4 shorts : SV_Target5;
    float4 gamma : SV_Target6;
    uint one : SV_Target7;
};

Pixel pixel(Vertex i)
{
    Pixel o;
    float4 c = float4(frac(i.uv), frac(i.position.xy / 16));
    o.bytes = c;
    o.halves = c * 300 - 100;
    o.tens = c.wzyx;
    o.packed = c * 7;
    o.whole = int4(i.id, -int(i.id), int2(i.position.xy) - 64);
    o.shorts = c.yxwz * 1.5 - 0.25;
    o.gamma = c.zwxy;
    o.one = i.id * 0x01010101 ^ uint(i.position.x);
    return o;
}
