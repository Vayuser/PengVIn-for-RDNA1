#define BACKEND ACO
#define ROOT "CBV(b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"

cbuffer Constants : register(b0)
{
    uint4 constants[4092];
    uint4 places[4];
};
RWStructuredBuffer<uint> out0 : register(u0);
RWStructuredBuffer<uint> nodes : register(u1);

static const float3 CORNERS[16] = {
    float3(6, -1, -1), float3(7, 1, 1), float3(2, -1, -1), float3(3, 1, 1), float3(8, -1, -1), float3(9, 1, 1), float3(4, -1, -1), float3(5, 1, 1),
    float3(1, -1, -1), float3(9, 1, 1), float3(4, -2, -2), float3(5, 2, 2), float3(2, -0.5, -1), float3(3, 0.5, 1), float3(7, -1, -0.5), float3(8, 1, 0.5),
};
static const float3 VERTICES[5] = { float3(0, 0, 4), float3(8, 0, 4), float3(0, 8, 4), float3(8, 8, 4), float3(-8, 0, 4) };
static const uint REMAP = 0x06040209;
static const uint MISS = 0xffffffff;

struct Ray
{
    float extent;
    float3 origin;
    float3 dir;
    float3 inv;
};

float infinity()
{
    return asfloat(0x7f800000u);
}

uint mixed(uint i, uint seed)
{
    uint h = (i + seed) * 0x9e3779b1;
    h ^= h >> 15;
    h *= 0x85ebca6b;
    return h ^ (h >> 13);
}

Ray boxRay(uint h)
{
    uint s = h & 3;
    float along = s < 2 ? 1.0 : -1.0;
    uint dy = (h >> 8) % 3;
    uint dz = (h >> 12) % 3;
    uint e = h >> 16 & 3;
    Ray r;
    r.origin = float3(s == 0 ? -3.0 : (s == 1 ? 0.5 : (s == 2 ? 12.0 : 6.5)), float(int((h >> 2) % 6) - 3) * 0.25 + 0.03125,
                      float(int((h >> 5) % 6) - 3) * 0.25 + 0.09375);
    r.dir = float3(along, dy == 0 ? 0.0 : (dy == 1 ? 0.125 : -0.125), dz == 0 ? 0.0 : (dz == 1 ? 0.125 : -0.125));
    r.inv = float3(along, dy == 0 ? infinity() : (dy == 1 ? 8.0 : -8.0), dz == 0 ? infinity() : (dz == 1 ? 8.0 : -8.0));
    r.extent = e == 0 ? 1000.0 : (e == 1 ? 4.625 : (e == 2 ? 8.625 : infinity()));
    return r;
}

float3 turned(float3 v, uint facing)
{
    return facing == 0 ? v : (facing == 1 ? v.zxy : v.yzx);
}

float edge(uint box, uint j)
{
    return CORNERS[2 * box + j / 3][j % 3];
}

uint written(uint w, uint g)
{
    uint o = w < 64 ? w & 31 : (w < 96 ? w - 64 & 15 : w - 96 & 15);
    uint node = w < 64 ? w >> 5 : (w < 96 ? w - 64 >> 4 : w - 96 >> 4);
    if (w < 96 && o < 4)
    {
        uint k = 4 * node + o;
        return ((k + 1) * 0x110000 + (k << 8) + 5 - (k & 1)) ^ g << 24;
    }
    if (w < 64)
        return o < 28 ? asuint(edge(4 * node + (o - 4) / 6, (o - 4) % 6)) : 0;
    if (w < 96)
    {
        uint h = 2 * (o - 4);
        return f32tof16(edge(4 * node + h / 6, h % 6)) | f32tof16(edge(4 * node + (h + 1) / 6, (h + 1) % 6)) << 16;
    }
    return o < 15 ? asuint(turned(VERTICES[o / 3], node)[o % 3]) : REMAP;
}

Ray triangleRay(uint h, uint kind, uint facing)
{
    uint s = h >> 9 & 3;
    float t = s == 0 ? 8.0 : (s == 1 ? 16.0 : (s == 2 ? 4.0 : -8.0));
    float n = (h >> 11 & 1) != 0 ? -1.0 : 1.0;
    uint dp = (h >> 12) % 3;
    uint dq = (h >> 14) % 3;
    uint e = h >> 16 & 3;
    float3 dir = float3(dp == 0 ? 0.0 : (dp == 1 ? 0.5 : -0.5), dq == 0 ? 0.0 : (dq == 1 ? 0.5 : -0.5), n);
    float across = float(int(h % (kind == 2 ? 18 : 10)) - (kind < 2 ? 1 : 9)) + 0.25;
    float3 at = float3(across, float(int((h >> 5) % 9) - 1) + 0.5, 4.0);
    Ray r;
    r.origin = turned(at - dir * t, facing);
    r.dir = turned(dir, facing);
    r.inv = turned(float3(dp == 0 ? infinity() : (dp == 1 ? 2.0 : -2.0), dq == 0 ? infinity() : (dq == 1 ? 2.0 : -2.0), n), facing);
    r.extent = e == 0 ? 1000.0 : (e == 1 ? 6.625 : (e == 2 ? infinity() : 20.625));
    return r;
}

float3 node3(uint at)
{
    return asfloat(uint3(nodes[at], nodes[at + 1], nodes[at + 2]));
}

float3 corner(uint at, bool wide, uint i, uint high)
{
    if (wide)
        return node3(at + 4 + 6 * i + 3 * high);
    float3 c;
    [unroll] for (uint k = 0; k < 3; k++)
    {
        uint byte = 4 * at + 16 + 12 * i + 6 * high + 2 * k;
        c[k] = f16tof32(nodes[byte >> 2] >> ((byte & 2) * 8));
    }
    return c;
}

void order(inout float near0, inout uint found0, inout float near1, inout uint found1)
{
    bool swap = found0 == MISS ? found1 != MISS || near1 < near0 : found1 != MISS && near1 < near0;
    if (swap)
    {
        float n = near0;
        uint f = found0;
        near0 = near1;
        found0 = found1;
        near1 = n;
        found1 = f;
    }
}

uint4 boxes(uint at, bool wide, Ray r)
{
    float distance[4];
    uint found[4];
    [unroll] for (uint i = 0; i < 4; i++)
    {
        float3 low = corner(at, wide, i, 0);
        float3 high = corner(at, wide, i, 1);
        float enter = -infinity();
        float leave = infinity();
        [unroll] for (uint c = 0; c < 3; c++)
        {
            bool back = asuint(r.inv[c]) >> 31 != 0;
            enter = max(enter, ((back ? high[c] : low[c]) - r.origin[c]) * r.inv[c]);
            leave = min(leave, ((back ? low[c] : high[c]) - r.origin[c]) * r.inv[c]);
        }
        uint child = nodes[at + i];
        bool hit = child != MISS && leave >= enter && leave >= 0 && max(enter, 0) <= r.extent;
        distance[i] = hit ? max(enter, 0) : infinity();
        found[i] = hit ? child : MISS;
    }
    order(distance[0], found[0], distance[2], found[2]);
    order(distance[1], found[1], distance[3], found[3]);
    order(distance[0], found[0], distance[1], found[1]);
    order(distance[2], found[2], distance[3], found[3]);
    order(distance[1], found[1], distance[2], found[2]);
    return uint4(found[0], found[1], found[2], found[3]);
}

uint4 facet(uint at, uint kind, Ray r)
{
    uint3 from = kind == 0 ? uint3(0, 3, 6) : (kind == 1 ? uint3(3, 9, 6) : (kind == 2 ? uint3(6, 9, 12) : uint3(6, 12, 0)));
    float3 d = r.dir;
    float3 wide = abs(d);
    uint kz = wide.x >= wide.y ? (wide.x >= wide.z ? 0 : 2) : (wide.y >= wide.z ? 1 : 2);
    uint kx = (kz + 1) % 3;
    uint ky = (kz + 2) % 3;
    float x[3];
    float y[3];
    float z[3];
    [unroll] for (uint k = 0; k < 3; k++)
    {
        float3 v = node3(at + from[k]) - r.origin;
        x[k] = v[kx] * d[kz] - d[kx] * v[kz];
        y[k] = v[ky] * d[kz] - d[ky] * v[kz];
        z[k] = v[kz];
    }
    float u = x[2] * y[1] - y[2] * x[1];
    float v = x[0] * y[2] - y[0] * x[2];
    float w = x[1] * y[0] - y[1] * x[0];
    bool inside = !((u < 0 || v < 0 || w < 0) && (u > 0 || v > 0 || w > 0));
    float det = (u + v + w) * d[kz];
    float t = u * z[0] + v * z[1] + w * z[2];
    bool hit = inside && t * det >= 0;
    uint remap = nodes[at + 15] >> (8 * kind);
    float4 weights = float4(u, v, w, u) * d[kz];
    float missed = asuint(det) >> 31 != 0 ? -infinity() : infinity();
    return uint4(asuint(hit ? t : missed), asuint(det), asuint(weights[remap & 3]), asuint(weights[remap >> 2 & 3]));
}

uint4 intersect(uint base, uint word, uint type, Ray r, bool whole)
{
#ifdef __XBOX_SCARLETT
    uint64_t region = (uint64_t(places[2].y) << 32 | places[2].x) + 4 * base;
    if (whole)
    {
        uint4 everything = __XB_BvhMakeDescriptor(0, 0, 0, true, true, true);
        return __XB_BvhIntersectRay(everything, (region + 4 * word) >> 3 | type, r.extent, r.origin, r.dir, r.inv);
    }
    uint4 local = __XB_BvhMakeDescriptor(region, 1024, 0, true, true, true);
    return __XB_BvhIntersectRay(local, word >> 1 | type, r.extent, r.origin, r.dir, r.inv);
#else
    return type >= 4 ? boxes(base + word, type == 5, r) : facet(base + word, type, r);
#endif
}

uint4 query(uint base, uint pick, uint h, bool whole)
{
    uint word = pick == 0 ? 0 : (pick == 1 ? 32 : (pick == 2 ? 64 : (pick == 3 ? 80 : (pick == 5 ? 112 : (pick == 6 ? 128 : 96)))));
    uint type = pick < 2 ? 5 : (pick < 4 ? 4 : h >> 24 & 3);
    Ray r;
    if (pick < 4)
        r = boxRay(h);
    else
        r = triangleRay(h, type, pick == 5 ? 1 : (pick == 6 ? 2 : 0));
    uint4 raw = intersect(base, word, type, r, whole);
    if (pick < 4)
        return raw;
    float den = asfloat(raw.y);
    float t = asfloat(raw.x) / den;
    if (!(t >= 0 && t < r.extent))
        return uint4(0, 0, 0, 0);
    return uint4(1, uint(t * 16 + 0.5), uint(asfloat(raw.z) / den * 4096 + 0.5), uint(asfloat(raw.w) / den * 4096 + 0.5));
}

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint lane : SV_GroupIndex, uint3 group : SV_GroupID)
{
    uint g = group.x + 4 * (group.y + 4 * group.z);
    uint base = 256 * g;
    if (lane < 36)
    {
        [unroll] for (uint k = 0; k < 4; k++)
            nodes[base + 4 * lane + k] = written(4 * lane + k, g);
    }
    DeviceMemoryBarrierWithGroupSync();
    uint n = 64 * g + lane;
    uint pick = lane & 7;
    uint4 relative = query(base, pick, mixed(n, 0x51ed270b), false);
    uint4 absolute = query(base, (pick + 4) & 7, mixed(n, 0x1a7e49b1), true);
    [unroll] for (uint k = 0; k < 4; k++)
    {
        out0[8 * n + k] = relative[k];
        out0[8 * n + 4 + k] = absolute[k];
    }
}
