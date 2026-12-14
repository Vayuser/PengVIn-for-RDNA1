#include "root.hlsli"

// Use binary64 words, rather than narrowing to a float, to see the sign of
// zero and distinguish infinity from a NaN in either compiler's output.
[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.y != 0 || id.z != 0) return;

    const uint n_hi[8] = { 0x40180000, 0x3ff00000, 0, 0x7ff00000,
                           0x3ff00000, 0, 0x7ff00000, 0x3ff00000 };
    const uint d_hi[8] = { 0x40080000, 0, 0x3ff00000, 0x40000000,
                           0x7ff00000, 0, 0x7ff00000, 0 };
    uint i = id.x & 7;
    uint n_sign = words[id.x] & 0x80000000;
    uint d_sign = i == 4 ? 0 : (words[id.x] & 1) << 31;
    precise double n = asdouble(0, n_hi[i] | n_sign);
    precise double d = asdouble(i == 1 ? 1 : 0, d_hi[i] | d_sign);
    precise double q = n / d;
    uint lo, hi;
    asuint(q, lo, hi);
    // The harness applies an f32 NaN check to each u32. Move the high word
    // out of that range and compare both signs and magnitudes exactly.
    // An indeterminate result only checks the NaN class, not its payload.
    bool is_nan = (hi & 0x7fffffff) > 0x7ff00000 ||
                  ((hi & 0x7fffffff) == 0x7ff00000 && lo != 0);
    out0[2 * id.x] = is_nan ? 0 : lo;
    out0[2 * id.x + 1] = is_nan ? 0x13579bdf : (hi ^ 0x55550000);
}
