#include "tiles.hlsli"
#define COMPILE -D__XBOX_ENABLE_WAVE32=1
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_UINT
#define GROUPS 2

struct Pixel
{
    float4 colour : SV_Target0;
    uint4 counts : SV_Target1;
};

Pixel pixel(Vertex i)
{
    float slope = ddx(i.uv.y);
    Pixel o;
    uint2 at = uint2(i.position.xy);
    uint turns = 0, sum = constants[i.id & 15].x;
    float grown = i.uv.x;
    float sampled = colours.Sample(smooth, i.uv * 0.25).x;
    for (uint k = 0; k < (at.x & 7) + (i.id & 3); k++)
    {
        sum = sum * 0x9e3779b1 + words[(sum >> 20) + k];
        if ((sum & 0x30000) == 0)
            continue;
        grown += real(sum >> 16) * 0.125;
        if (grown > 4)
            break;
        turns++;
    }
    switch ((at.y ^ i.id) & 3)
    {
    case 0:
        grown = grown * 2 + slope;
        break;
    case 1:
        if ((sum & 1) != 0)
            discard;
        grown -= 1;
        break;
    case 2:
        while ((sum & 0xf) > 3)
        {
            sum >>= 1;
            turns += 16;
        }
        break;
    default:
        grown = sampled * turns;
        break;
    }
    o.colour = float4(grown, i.colour.xyz * turns);
    o.counts = uint4(turns, sum, countbits(sum), firstbithigh(sum | 1));
    return o;
}
