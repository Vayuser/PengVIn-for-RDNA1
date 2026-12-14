#define ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"

cbuffer Constants : register(b0)
{
    uint4 constants[16];
};
StructuredBuffer<uint> words : register(t0);
StructuredBuffer<float> reals : register(t1);
RWStructuredBuffer<uint> out0 : register(u0);
RWStructuredBuffer<uint> out1 : register(u1);
