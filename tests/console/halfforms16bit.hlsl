#include "root.hlsli"
#define BACKEND ACO
#define STRICT 0

groupshared half spread[128];
groupshared uint16_t shorts[128];

uint pack(half2 p) { return asuint16(p.x) | (uint)asuint16(p.y) << 16; }
uint pack(uint16_t2 p) { return p.x | (uint)p.y << 16; }

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint lane : SV_GroupIndex)
{
    uint i = id.x;
    uint a = words[i];
    uint b = words[i + 256];
    float f = reals[i];
    float g = reals[i + 256];
    float r = reals[i + 512];
    half2 h = (half2)float2(f, g);
    half2 v = (half2)float2(g, r);
    half2 w = h + v.yx;
    uint16_t2 s = uint16_t2(a, a >> 16);
    uint16_t2 t = uint16_t2(b & 15, (b >> 16) & 15);

    spread[lane] = h.x;
    spread[lane + 64] = v.y;
    shorts[(lane * 5) & 127] = (uint16_t)b;
    GroupMemoryBarrierWithGroupSync();
    half2 back = half2(spread[(lane + 3) & 127], spread[(lane * 7) & 127]);
    uint16_t near = shorts[(lane * 5) & 127];

    half2 acc = w;
    [loop]
    for (uint k = 0; k < (a & 3); k++)
        acc += h * v;

    out0[16 * i + 0] = pack(w);
    out0[16 * i + 1] = pack(mad(h, v, w));
    out0[16 * i + 2] = pack(mad(-h, v, w));
    out0[16 * i + 3] = pack(-h * v.yx);
    out0[16 * i + 4] = pack(half2(mad(w.y, v.x, h.y), mad(-h.x, v.y, w.y)));
    out0[16 * i + 5] = pack(h - v);
    out0[16 * i + 6] = pack(max(h, v)) ^ pack(min(w, v)) << 1;
    out0[16 * i + 7] = pack(max(-h, w));
    out0[16 * i + 8] = pack(saturate(h * v));
    out0[16 * i + 9] = pack(acc);
    out0[16 * i + 10] = pack(s << t) ^ pack(s.yx >> t);
    out0[16 * i + 11] = pack(half2(clamp(h.x, (half)0.25, (half)2.0), sin(h.y))) ^ pack(half2(cos(w.x), exp2(v.y))) << 3;
    out0[16 * i + 12] = (uint)(uint16_t)w.x | (uint)(uint16_t)h.y << 16;
    out0[16 * i + 13] = pack(half2(QuadReadAcrossX(h.x) + v.x, (half)QuadReadAcrossY(f)));
    out0[16 * i + 14] = pack(back);
    out0[16 * i + 15] = near;
    out1[4 * i + 0] = pack(half2(sin(w.x), cos(h.y))) ^ pack(half2(exp2(h.x), exp2(w.y))) << 5;
    out1[4 * i + 1] = (uint)(uint16_t)v.y | (uint)(uint16_t)w.y << 16;
    out1[4 * i + 2] = asuint(saturate(mad(-(float)w.y, f, g)));
    half2 n = mad(h, (half)2.0, (half)-1.0);
    half nz = mad(v.x, (half)2.0, (half)-1.0);
    out1[4 * i + 3] = asuint16(dot(half3(n, nz), half3(n, nz))) | (uint)asuint16(n.y) << 16;
}
