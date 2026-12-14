#include "root.hlsli"

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint a = words[i];
    uint steps = a & 31;
    uint hash = a;
    for (uint k = 0; k < steps; ++k)
    {
        hash = hash * 1664525 + 1013904223;
        if ((hash & 0x700) == 0x300)
        {
            hash ^= words[hash & 1023];
            continue;
        }
        if ((hash & 0xf000) == 0x5000)
        {
            break;
        }
    }
    uint walked = 0;
    uint at = a & 1023;
    while (walked < 12 && (words[at] & 3) != 0)
    {
        at = words[at] & 1023;
        ++walked;
    }
    uint chosen;
    switch (a >> 29)
    {
    case 0: chosen = hash + 1; break;
    case 1: chosen = hash ^ at; break;
    case 2:
    case 3: chosen = words[at]; break;
    case 5: chosen = walked; break;
    default: chosen = ~hash; break;
    }
    out0[4 * i + 0] = hash;
    out0[4 * i + 1] = at;
    out0[4 * i + 2] = walked;
    out0[4 * i + 3] = chosen;
}
