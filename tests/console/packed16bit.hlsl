#define STRICT 0
#define PACKED "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"

StructuredBuffer<half2> packs : register(t0);
StructuredBuffer<float> reals : register(t1);
RWStructuredBuffer<uint> out0 : register(u0);
RWStructuredBuffer<uint> out1 : register(u1);

uint pack(half2 p) { return asuint16(p.x) | (uint)asuint16(p.y) << 16; }

[RootSignature(PACKED)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    half2 w = packs[i];
    half2 v = packs[i + 256];
    float a = reals[i];
    float b = reals[i + 512];
    half2 p = half2((half)mad(a, b, (float)w.x), (half)mad(-a, (float)w.y, b));
    out0[8 * i + 0] = pack(p * v);
    half2 q = half2((half)saturate(mad(a, (float)v.x, b)), (half)saturate(mad(-(float)v.y, a, b)));
    out0[8 * i + 1] = pack(q + w);
    out0[8 * i + 2] = asuint((float)w.y) ^ asuint((float)v.y * 3.0);
    out0[8 * i + 3] = (isnan(w.y) ? 1u : 0u) | (isinf(v.y) ? 2u : 0u) | (isfinite(w.y) ? 4u : 0u);
    half2 s = half2(w.y > v.y ? w.y : v.x, w.x < v.y ? v.y : w.x);
    out0[8 * i + 4] = pack(s);
    out0[8 * i + 5] = asuint(saturate(mad((float)w.x, a, b)));
    out0[8 * i + 6] = asuint(mad(-(float)w.x, a, (float)v.x));
    out0[8 * i + 7] = pack(half2((half)(a * b), (half)saturate(a - b)) * w);
}
