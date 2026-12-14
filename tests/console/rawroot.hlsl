#define ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
cbuffer Constants : register(b0) { float4x4 transform; uint4 masks; float3 offset; uint count; };
ByteAddressBuffer raw : register(t1);
RWByteAddressBuffer bytes : register(u1);
[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    bytes.Store(4 * i, raw.Load(4 * (i & 255) + 12288) + masks.x);
    bytes.Store3(16 * i + 4096, raw.Load3(4 * i + 4096));
}
