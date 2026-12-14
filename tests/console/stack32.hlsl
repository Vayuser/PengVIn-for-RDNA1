#include "root.hlsli"
#define COMPILE -D__XBOX_ENABLE_WAVE32=1 -D__XBOX_ENABLE_SPILL_TO_LDS=1 -D__XBOX_PER_THREAD_SCRATCH_SIZE_LIMIT_IN_BYTES=0

struct Node
{
    uint left;
    uint right;
    float low;
    float high;
};

Node node(uint at)
{
    Node n;
    uint w = words[at & 4095];
    n.left = w & 255;
    n.right = w >> 8 & 255;
    n.low = reals[4 * (at & 1023) + 1];
    n.high = reals[4 * (at & 1023) + 2];
    return n;
}

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint i = id.x;
    uint stack[24];
    uint top = 0;
    stack[top++] = constants[i & 15].x & 255;
    float reach = reals[4 * i + 3];
    float nearest = 3.0e38;
    uint visited = 0, hit = 0xffffffff, deepest = 0;
    while (top != 0 && visited < 48)
    {
        uint at = stack[--top];
        Node n = node(at + i);
        visited++;
        deepest = max(deepest, top);
        if (n.low > reach || n.high < -reach)
            continue;
        if ((at & 3) == 0)
        {
            float d = abs(n.low * n.high);
            if (d < nearest)
            {
                nearest = d;
                hit = at;
            }
            continue;
        }
        bool swap = n.low > n.high;
        uint first = swap ? n.right : n.left;
        uint second = swap ? n.left : n.right;
        if (top < 23)
            stack[top++] = second;
        if (top < 23 && first != second)
            stack[top++] = first;
    }
    out0[4 * i + 0] = hit;
    out0[4 * i + 1] = asuint(nearest);
    out0[4 * i + 2] = visited | deepest << 8 | top << 16;
    out0[4 * i + 3] = top != 0 ? stack[top - 1] : 0x55aa55aa;
}
