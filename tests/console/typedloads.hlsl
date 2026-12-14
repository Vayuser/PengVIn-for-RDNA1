#include "root.hlsli"
#define STRICT 0
#define TYPED "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(SRV(t8, numDescriptors = 8))"

Buffer<float> singles : register(t8);
Buffer<float2> pairs : register(t9);
Buffer<float4> wide : register(t10);
Buffer<float2> halves : register(t11);
Buffer<float4> bytes : register(t12);
Buffer<float4> quads : register(t13);
Buffer<float4> tens : register(t14);
Buffer<float4> signs : register(t15);

[RootSignature(TYPED)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint at = words[i] % 4096;
    float2 pair = pairs[at];
    float4 four = wide[i * 3];
    float3 three = wide[at].xyz;
    float2 half2 = halves[at];
    float4 byte4 = bytes[at];
    float4 quad = quads[i];
    float4 ten = tens[at];
    float4 sign4 = signs[at];
    out0[16 * i + 0] = asuint(singles[at]);
    out0[16 * i + 1] = asuint(pair.x) ^ asuint(pair.y) << 1;
    out0[16 * i + 2] = asuint(four.x) ^ asuint(four.w);
    out0[16 * i + 3] = asuint(four.y) ^ asuint(four.z) << 3;
    out0[16 * i + 4] = asuint(three.x) ^ asuint(three.y) ^ asuint(three.z) << 2;
    out0[16 * i + 5] = asuint(half2.x);
    out0[16 * i + 6] = asuint(half2.y);
    out0[16 * i + 7] = asuint(byte4.x) ^ asuint(byte4.w) << 1;
    out0[16 * i + 8] = asuint(byte4.y) ^ asuint(byte4.z) << 1;
    out0[16 * i + 9] = asuint(quad.x) ^ asuint(quad.y) << 1;
    out0[16 * i + 10] = asuint(quad.z) ^ asuint(quad.w) << 1;
    out0[16 * i + 11] = asuint(ten.x) ^ asuint(ten.y) << 1;
    out0[16 * i + 12] = asuint(ten.z) ^ asuint(ten.w) << 1;
    out0[16 * i + 13] = asuint(sign4.x) ^ asuint(sign4.y) << 1;
    out0[16 * i + 14] = asuint(sign4.z) ^ asuint(sign4.w) << 1;
    out0[16 * i + 15] = asuint(singles[at + 20000]) ^ asuint(wide[at + 4000].w) ^ asuint(bytes[at + 20000].y);
}
