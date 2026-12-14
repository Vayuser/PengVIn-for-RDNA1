#include "draw.hlsli"
#define COMPILE -enable-16bit-types -D__XBOX_ENABLE_SIGNATURE_PACKING=1
#define TARGETS R32G32B32A32_FLOAT
#define GROUPS 2

struct Vertex {
    float4 position : SV_Position;
    float16_t2 pair : PAIR;
    nointerpolation uint id : ID;
};

[numthreads(96, 1, 1)]
[outputtopology("triangle")]
void mesh(uint thread : SV_GroupThreadID, uint3 group : SV_GroupID,
          out vertices Vertex vertices[96], out indices uint3 faces[32])
{
    SetMeshOutputCounts(96, 32);
    uint face = thread / 3 + 32 * group.x;
    uint tip = thread % 3;
    float4 at = corner(face, tip, 8, 8);
    float w = 1 + 0.5 * tip;
    Vertex v;
    v.position = float4(at.xy * w, at.z * w, w);
    v.pair = float16_t2((face & 1) ? -1.0 : 1.0,
                        (face & 2) ? -0.0001220703125 : 0.0001220703125);
    v.id = face;
    vertices[thread] = v;
    if (thread < 32)
        faces[thread] = 3 * thread + uint3(0, 1, 2);
}

float4 pixel(Vertex v) : SV_Target0
{
    return float4(v.pair, float(v.pair.x - v.pair.y), float(v.id));
}
