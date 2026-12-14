#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint a = words[i];
    uint b = words[i + 256];
    int sa = (int)a;
    uint shift = b & 31;
    out0[8 * i + 0] = a + b * 3 - (a >> shift);
    out0[8 * i + 1] = (uint)(sa >> shift) ^ (a << shift);
    out0[8 * i + 2] = countbits(a) | firstbithigh(a) << 8 | firstbitlow(b) << 16 | firstbithigh(sa) << 24;
    out0[8 * i + 3] = reversebits(a) ^ (b == 0 ? 0 : a / b) ^ (b == 0 ? 0 : a % b);
    out0[8 * i + 4] = (uint)(sa / (int)(b | 1)) + (uint)(sa % (int)(b | 1));
    out0[8 * i + 5] = min(a, b) + max(sa, (int)b) + clamp(a, 100, b);
    out0[8 * i + 6] = (uint)((uint64_t)a * b >> 32) + (uint)(((int64_t)sa * (int)b) >> 32);
    out0[8 * i + 7] = (a & constants[i & 15].x) | (b & ~constants[i & 15].y) | ((a >> 7 & 0x1ff) << (b & 7));
}
