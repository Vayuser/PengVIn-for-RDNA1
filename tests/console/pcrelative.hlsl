#include "root.hlsli"
#define BACKEND ACO

static const uint table[32] = {
    0x8b0e2d43, 0x1f3a9c57, 0x6d2b7e01, 0xc4f09a3b, 0x02e7d5c9, 0x97a14f68, 0x5c3e0b2d, 0xe81d6f74,
    0x3a5c9e10, 0xb26f4d87, 0x7e9013ac, 0x04d8b6f2, 0xd1c37a59, 0x69f2e04b, 0x28b5c1de, 0xf74a8932,
    0x15d9e7a6, 0xac6304fb, 0x4f81b25e, 0x93e7c018, 0x60a4d3f9, 0xcb1f586d, 0x37c09e24, 0x8e52a7b1,
    0x0bf4613c, 0x726da98f, 0xd9083c45, 0x46b1f7e3, 0xe53c2a96, 0x1a9f84d0, 0xbd7605c2, 0x5128ef7b,
};

static const float weights[16] = {
    0.5, -1.25, 3.0, 0.125, -7.5, 2.75, 1.0e-3, -0.0625, 11.0, -0.333, 6.5, 0.875, -2.0, 4.25, 1.5e3, -9.75,
};

#define STEP(k)                                       \
    acc = acc * 0x9e3779b1 + ((k) ^ (acc >> 15));     \
    mix = (mix ^ ((k) * 0x85ebca6b)) * 0xc2b2ae35 + (acc >> 9);
#define STEP4(k) STEP(k) STEP(k + 1) STEP(k + 2) STEP(k + 3)
#define STEP16(k) STEP4(k) STEP4(k + 4) STEP4(k + 8) STEP4(k + 12)
#define STEP64(k) STEP16(k) STEP16(k + 16) STEP16(k + 32) STEP16(k + 48)
#define STEP256(k) STEP64(k) STEP64(k + 64) STEP64(k + 128) STEP64(k + 192)
#define STEP1024(k) STEP256(k) STEP256(k + 256) STEP256(k + 512) STEP256(k + 768)
#define STEPS STEP1024(0) STEP1024(1024) STEP1024(2048) STEP1024(3072) STEP1024(4096) STEP1024(5120)

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint w = words[i];
    uint picked = table[w & 31] ^ table[(w >> 5) & 31];
    precise float scaled = weights[w >> 28] * reals[4 * (i & 1023) + 1] + weights[(w >> 9) & 15];
    uint acc = picked;
    uint mix = w;
    uint turns = (w >> 13 & 3) + 1;
    for (uint turn = 0; turn < turns; turn++)
    {
        if ((w & (1u << (turn + 16))) != 0)
        {
            STEPS
        }
        acc ^= table[(acc >> 7) & 31];
    }
    out0[4 * i + 0] = picked;
    out0[4 * i + 1] = asuint(scaled);
    out0[4 * i + 2] = acc;
    out0[4 * i + 3] = mix ^ turns;
}
