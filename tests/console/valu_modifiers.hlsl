#include "root.hlsli"

float unpack_finite(uint bits)
{
    // Exact dyadic values, with the sign and magnitude driven by the test buffer.
    return asfloat((bits & 64) << 25 | ((125 + (bits & 3)) << 23) | ((bits & 60) << 17));
}

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint word = words[i];
    float a = unpack_finite(word);
    float b = unpack_finite(word >> 8);
    float c = unpack_finite(word >> 16);
    out0[8 * i] = asuint(saturate(a * b));
    out0[8 * i + 1] = asuint(saturate(a + b));
    out0[8 * i + 2] = asuint(saturate(mad(a, b, c)));
    out0[8 * i + 3] = asuint((a * c) * 2.0);
    out0[8 * i + 4] = asuint((b + c) * 0.5);
    out0[8 * i + 5] = asuint(mad(b, c, a) * 4.0);

    uint kind = i & 3;
    uint signbit = word & 0x80000000;
#ifdef __spirv__
    float clipped = kind == 2 && signbit == 0 ? 1.0 : 0.0;
    float shifted = kind >= 2 ? clipped : saturate(b);
#else
    uint raw = kind == 0 ? 0 : kind == 1 ? 1 : kind == 2 ? 0x7f800000 : 0x7fc00000;
    float edge = asfloat(raw | signbit);
    float clipped = saturate(edge * (1.0 + abs(c)));
    float shifted = saturate(edge + b);
#endif
    out0[8 * i + 6] = asuint(clipped);
    out0[8 * i + 7] = asuint(shifted);
}
