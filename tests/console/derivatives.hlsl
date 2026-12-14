#include "tiles.hlsli"
#define TARGETS R32G32B32A32_FLOAT, R32G32B32A32_FLOAT, R32G32B32A32_FLOAT
#define GROUPS 2

struct Pixel
{
    float4 slopes : SV_Target0;
    float4 fine : SV_Target1;
    float4 curved : SV_Target2;
};

Pixel pixel(Vertex i)
{
    Pixel o;
    float bent = i.uv.x * i.uv.y + i.colour.x * i.colour.x;
    o.slopes = float4(ddx(i.uv), ddy(i.uv));
    o.fine = float4(ddx_fine(i.uv.x), ddy_fine(i.uv.y), ddx_coarse(i.colour.z), ddy_coarse(i.colour.w));
    o.curved = float4(ddx(bent), ddy(bent), fwidth(i.uv.x), ddx_fine(ddy_coarse(bent) * i.position.x));
    if ((i.id & 4) != 0)
        o.curved.w = ddy(i.position.y * i.uv.x);
    return o;
}
