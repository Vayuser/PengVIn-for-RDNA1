#define ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"

struct Item
{
    float3 position;
    uint flags;
    uint pair;
    float2 uv;
};

cbuffer Constants : register(b0)
{
    float4x4 transform;
    uint4 masks;
    float3 offset;
    uint count;
};
StructuredBuffer<Item> items : register(t0);
ByteAddressBuffer raw : register(t1);
RWStructuredBuffer<Item> moved : register(u0);
RWByteAddressBuffer bytes : register(u1);

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    Item item = items[i];
    Item o;
    o.position = float3(asuint(item.position) & masks.xyz);
    o.flags = item.flags ^ masks.w ^ count;
    o.pair = item.pair >> 16 | (item.pair + i) << 16;
    o.uv = float2(asuint(item.uv) >> 8);
    moved[i] = o;
    uint4 four = raw.Load4(16 * i);
    uint3 three = raw.Load3(4 * i + 4096);
    uint2 two = raw.Load2(8 * i + 8192);
    bytes.Store4(16 * i, four.wzyx + three.xyzx);
    bytes.Store2(8 * i + 16384, two.yx ^ raw.Load(4 * (i & 255) + 12288));
    bytes.Store(4 * i + 32768, asuint(transform[i & 3][i >> 2 & 3]) ^ asuint(offset[i % 3]));
}
