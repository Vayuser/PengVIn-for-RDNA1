#include "root.hlsli"
#define STRICT 0

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    float a = reals[i];
    float b = reals[i + 256];
    out0[16 * i + 0] = asuint(rsqrt(a));
    out0[16 * i + 1] = asuint(sqrt(a));
    out0[16 * i + 2] = asuint(sin(a));
    out0[16 * i + 3] = asuint(cos(a));
    out0[16 * i + 4] = asuint(exp2(a));
    out0[16 * i + 5] = asuint(log2(a));
    out0[16 * i + 6] = asuint(rcp(a));
    out0[16 * i + 7] = asuint(rcp(a) * 2.0);
    out0[16 * i + 8] = asuint(rcp(-a));
    out0[16 * i + 9] = asuint(rcp(abs(a)));
    out0[16 * i + 10] = asuint(exp2(-a));
    out0[16 * i + 11] = asuint(log2(abs(a)));
    out0[16 * i + 12] = asuint(saturate(exp2(a)));
    out0[16 * i + 13] = asuint(rsqrt(a) * 2.0);
    out0[16 * i + 14] = asuint(log2(a) * 0.5);
    out0[16 * i + 15] = asuint(exp2(b) * 2.0);
    out1[8 * i + 0] = asuint(sqrt(a) * 2.0);
    out1[8 * i + 1] = asuint(log2(-a));
    out1[8 * i + 2] = asuint(exp(a));
    out1[8 * i + 3] = asuint(log(a));
    out1[8 * i + 4] = asuint(pow(abs(a), b));
    out1[8 * i + 5] = asuint(sin(a * b));
    out1[8 * i + 6] = asuint(cos(-a));
    out1[8 * i + 7] = asuint(rsqrt(abs(a)));
}
