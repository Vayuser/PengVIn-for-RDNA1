#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint u = words[i];
    int s = (int)words[i + 64];
    precise double a = (double)u;
    precise double b = (double)s;
    precise double c = (double)reals[4 * i + 1];
    precise double p = a * -1.5;
    precise double d = p - b;
    double f = fma(d, c, 1.0);
    uint lo, hi;
    asuint(f, lo, hi);
    out0[6 * i] = lo;
    out0[6 * i + 1] = hi;
    out0[6 * i + 2] = asuint((float)d);
    out0[6 * i + 3] = (uint)(int)(b * 0.5);
    out0[6 * i + 4] = (uint)(a * 0.5);
    out0[6 * i + 5] = (d < b ? 1 : 0) | (f > d ? 2 : 0) | (a == b ? 4 : 0);
}
