#include "root.hlsli"
#define STRICT 0
#define TYPED "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(UAV(u4, numDescriptors = 4)), DescriptorTable(UAV(u8, numDescriptors = 8))"

RWTexture2D<unorm float4> colours : register(u4);
RWTexture2D<float4> halves : register(u5);
RWTexture2D<unorm float4> tens : register(u6);
RWTexture2D<float3> elevens : register(u7);
RWBuffer<float> singles : register(u8);
RWBuffer<float2> pairs : register(u9);
RWBuffer<float4> wide : register(u10);
RWBuffer<float> narrow : register(u11);
RWBuffer<unorm float4> bytes : register(u12);
RWBuffer<float4> quads : register(u13);
RWBuffer<unorm float2> units : register(u14);
RWBuffer<uint4> integers : register(u15);

[RootSignature(TYPED)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    float a = reals[i];
    float b = reals[i + 256];
    float c = reals[i + 512];
    float d = reals[i + 768];
    uint2 at = uint2(i % 64, i / 64 * 7 + 3);
    colours[at] = float4(a, b, c, d);
    halves[at] = float4(b, c, d, a);
    tens[at] = float4(c, d, a, b);
    elevens[at] = float3(d, a, b);
    singles[i] = a;
    pairs[i] = float2(b, c);
    wide[i] = float4(c, d, a, b);
    narrow[i] = d;
    bytes[i] = float4(a, b, c, d);
    quads[i] = float4(d, c, b, a);
    units[i] = float2(a, c);
    integers[i] = uint4(words[i], words[i] >> 8, words[i] >> 24, i);
}
