#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint a = words[i];
    uint b = words[i + 256];
    uint16_t la = (uint16_t)a;
    uint16_t lb = (uint16_t)(b | 1);
    int16_t sa = (int16_t)(a >> 16);
    int16_t sb = (int16_t)(b >> 16);
    out0[8 * i + 0] = (uint)(uint16_t)(la * lb + (la >> (lb & 15))) | (uint)(uint16_t)(la / lb) << 16;
    out0[8 * i + 1] = (uint)(int)(int16_t)(sa >> (lb & 15)) + (uint)(int)max(sa, sb) + (uint)(int)(int16_t)(sa * sb);
    uint64_t wa = (uint64_t)a << 32 | b;
    uint64_t wb = (uint64_t)b * 0x9e3779b97f4a7c15ull + a;
    uint64_t wide = (wa + wb) ^ (wa >> (b & 63)) ^ (wb << (a & 63));
    out0[8 * i + 2] = (uint)wide;
    out0[8 * i + 3] = (uint)(wide >> 32);
    int64_t signedWide = (int64_t)wa >> (a & 63);
    out0[8 * i + 4] = (uint)signedWide ^ (uint)(signedWide >> 32) ^ (wa < wb ? 1 : 0) ^ ((int64_t)wa < (int64_t)wb ? 2 : 0);
    out0[8 * i + 5] = (uint)(wa * wb >> 17) + (uint)countbits((uint)(wide >> 32)) + firstbithigh((uint)wide);
    precise double da = (double)a * 1.5 + (double)(int)b;
    precise double db = da * da - (double)reals[i];
    out0[8 * i + 6] = (uint)asuint((float)db);
    out0[8 * i + 7] = (uint)(int)(da / 3.0) + (db > da ? 1 : 0);
}
