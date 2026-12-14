#include "root.hlsli"
#define STRICT 0
#define COMPILE -D__XBOX_HALVES=1
#define TYPED "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(UAV(u11, numDescriptors = 3))"

#ifdef __XBOX_HALVES
RWBuffer<half> narrow : register(u11);
RWBuffer<half4> bytes : register(u12);
RWBuffer<half4> quads : register(u13);
#else
RWBuffer<float> narrow : register(u11);
RWBuffer<float4> bytes : register(u12);
RWBuffer<float4> quads : register(u13);
#endif

[RootSignature(TYPED)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint w = words[i];
    uint v = words[i + 256];
    half lo = asfloat16((uint16_t)w);
    half hi = asfloat16((uint16_t)(w >> 16));
    half other = asfloat16((uint16_t)v);
    half last = asfloat16((uint16_t)(v >> 16));
    narrow[i] = lo;
    bytes[i] = half4(lo, hi, other, last);
    quads[i] = half4(last, other, hi, lo);
}
