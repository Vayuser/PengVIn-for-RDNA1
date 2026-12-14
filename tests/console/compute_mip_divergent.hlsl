#define COMPILE -D__XBOX_ENABLE_WAVE32=1
#define ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), DescriptorTable(SRV(t2, numDescriptors=1)), DescriptorTable(Sampler(s0, numDescriptors=1))"
RWStructuredBuffer<uint> out0 : register(u0);
Texture2D<float4> bands : register(t2);
SamplerState nearest : register(s0);

[RootSignature(ROOT)]
[numthreads(32, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint group_number = group.x + 3 * (group.y + 2 * group.z);
    uint index = (group_number * 64 + lane) * 3;
    float step = group.x == 0 ? 1.0 : 4.0;
    uint2 thread = uint2((lane & 1) + 2 * ((lane >> 2) & 3), ((lane >> 1) & 1) + 2 * (lane >> 4));
    float2 uv = (float2(thread) * step + 0.5) / 32.0;
    float observed = 0.0;
    [branch]
    if ((lane & 3) == 0)
    {
// The two footprints are one or four level-0 texels per pixel.
#ifdef __spirv__
        observed = bands.SampleLevel(nearest, uv, group.x == 0 ? 0.0 : 2.0).x;
#else
        observed = bands.Sample(nearest, uv).x;
#endif
    }
    out0[index] = asuint(observed);
    out0[index + 1] = asuint(bands.SampleLevel(nearest, uv, 0).x);
    out0[index + 2] = asuint(bands.SampleLevel(nearest, uv, 2).x);
}
