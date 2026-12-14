#ifdef GATHER_FIXTURE
#define ROOT "RootFlags(0), CBV(b0), SRV(t0), SRV(t1), DescriptorTable(SRV(t2, numDescriptors = 6)), DescriptorTable(Sampler(s0, numDescriptors = 6))"
#define ROOT_MEMORY "RootFlags(XBOX_FORCE_MEMORY_BASED_ABI), CBV(b0), SRV(t0), SRV(t1), DescriptorTable(SRV(t2, numDescriptors = 6)), DescriptorTable(Sampler(s0, numDescriptors = 6))"
#else
#define ROOT "RootFlags(0), CBV(b0), SRV(t0), SRV(t1), DescriptorTable(SRV(t2, numDescriptors = 6)), DescriptorTable(Sampler(s0, numDescriptors = 5))"
#define ROOT_MEMORY "RootFlags(XBOX_FORCE_MEMORY_BASED_ABI), CBV(b0), SRV(t0), SRV(t1), DescriptorTable(SRV(t2, numDescriptors = 6)), DescriptorTable(Sampler(s0, numDescriptors = 5))"
#endif

cbuffer Constants : register(b0)
{
    uint4 constants[16];
};
StructuredBuffer<uint> words : register(t0);
StructuredBuffer<float> reals : register(t1);
Texture2D<float4> colours : register(t2);
Texture2D<float4> floats : register(t3);
Texture2DArray<float4> layers : register(t4);
Texture3D<float4> volume : register(t5);
TextureCube<float4> sky : register(t6);
Texture2D<float> depths : register(t7);
SamplerState smooth : register(s0);
SamplerState nearest : register(s1);
SamplerState stretched : register(s2);
SamplerState mirrored : register(s3);
SamplerComparisonState shadow : register(s4);
#ifdef GATHER_FIXTURE
SamplerState gatherClamp : register(s5);
#endif

float real(uint i)
{
    return reals[4 * (i % 4000) + 1 + i % 3];
}

float4 corner(uint face, uint vertex, uint columns, uint rows)
{
    float2 cell = float2(face % columns, face / columns % rows);
    float2 at = cell + float2(vertex == 1 ? 0.9 : 0.05, vertex == 2 ? 0.9 : 0.05);
    float2 clip = at / float2(columns, rows) * 2 - 1;
    return float4(clip.x, -clip.y, 0.25 + 0.5 * real(face * 3 + vertex) * 0.01, 1);
}
