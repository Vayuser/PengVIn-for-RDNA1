#include "root.hlsli"
#define STRICT 0

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    float a = reals[i];
    float b = reals[i + 256];
    float c = reals[i + 512];
    out0[16 * i + 0] = asuint(saturate(a * b));
    out0[16 * i + 1] = asuint(saturate(a + b));
    out0[16 * i + 2] = asuint(saturate(mad(a, b, c)));
    out0[16 * i + 3] = asuint(saturate(-a * b));
    out0[16 * i + 4] = asuint(a * b * 2.0);
    out0[16 * i + 5] = asuint((a + b) * 0.5);
    out0[16 * i + 6] = asuint(a * b * 4.0);
    out0[16 * i + 7] = asuint(mad(a, b, c) * 2.0);
    out0[16 * i + 8] = asuint(saturate(a - b));
    out0[16 * i + 9] = asuint(saturate(abs(a) + b));
    out0[16 * i + 10] = asuint(min(max(a, b), c) * 2.0);
    out0[16 * i + 11] = asuint(saturate(-(a + b)));
    out0[16 * i + 12] = asuint(saturate(mad(-a, b, c)));
    out0[16 * i + 13] = asuint(min(a, b) * 2.0);
    out0[16 * i + 14] = asuint(frac(a) * 2.0);
    out0[16 * i + 15] = asuint(saturate(abs(a) * b) + saturate(mad(abs(a), b, -c)) * 2.0);
    out1[16 * i + 0] = asuint((a - b) * 0.5);
    out1[16 * i + 1] = asuint(saturate((a + b) * 2.0));
    out1[16 * i + 2] = asuint(-a * b * 2.0);
    out1[16 * i + 3] = asuint(saturate(abs(a) - b));
    out1[16 * i + 4] = asuint(max(max(a, b), c) * 2.0);
    out1[16 * i + 5] = asuint(saturate(max(max(a, b), c)));
    out1[16 * i + 6] = asuint(trunc(a) * 2.0);
    out1[16 * i + 7] = asuint(abs(a) * b * 0.5);
    precise float pm = a * c;
    precise float pn = -c * b;
    precise float pa = abs(c) * a;
    precise float pf = mad(c, a, b);
    out1[16 * i + 8] = asuint(saturate(pm));
    out1[16 * i + 9] = asuint(saturate(pn));
    out1[16 * i + 10] = asuint(saturate(pa));
    out1[16 * i + 11] = asuint(saturate(pf) + b);
    out1[16 * i + 12] = asuint((b + c) * 4.0);
    out1[16 * i + 13] = asuint((c - a) * 2.0);
    out1[16 * i + 14] = asuint(saturate(-(b - c)));
    out1[16 * i + 15] = asuint(saturate(abs(c) - a) * 0.5);
}
