#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    precise float a = reals[i];
    precise float b = reals[i + 256];
    precise float c = reals[i + 512];
    precise float sum = a + b;
    precise float product = a * b;
    precise float mixed = a * b + c;
    bool ordered = !isnan(a) && !isnan(b) && !isnan(c);
    bool normal = (asuint(a) & 0x7f800000) != 0 || (asuint(a) & 0x7fffffff) == 0;
    out0[16 * i + 0] = asuint(sum);
    out0[16 * i + 1] = asuint(product);
    out0[16 * i + 2] = asuint(mixed);
    out0[16 * i + 3] = ordered && b != 0 ? asuint(-b) : 0;
    out0[16 * i + 4] = asuint(min(a, b));
    out0[16 * i + 5] = asuint(max(a, b));
    out0[16 * i + 6] = ordered ? asuint(clamp(a, min(b, c), max(b, c))) : 0;
    out0[16 * i + 7] = asuint(saturate(a));
    out0[16 * i + 8] = asuint(floor(a)) ^ asuint(ceil(b)) ^ asuint(trunc(c)) ^ asuint(round(a));
    out0[16 * i + 9] = asuint(frac(a));
    out0[16 * i + 10] = normal ? asuint(abs(a)) : 0;
    out0[16 * i + 11] = (uint)(int)a + (uint)b;
    out0[16 * i + 12] = (a < b ? 1 : 0) | (a <= b ? 2 : 0) | (a == b ? 4 : 0) | (ordered && a != b ? 8 : 0) | (isnan(a) ? 16 : 0) | (isinf(b) ? 32 : 0) | (isfinite(c) ? 64 : 0);
    out0[16 * i + 13] = asuint((float)words[i]) ^ asuint((float)(int)words[i + 64]);
    out0[16 * i + 14] = asuint(sqrt(abs(a)));
    out0[16 * i + 15] = asuint(a / b);
}
