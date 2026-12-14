struct Between
{
    float4 position : SV_Position;
    nointerpolation uint marker : MARKER;
};

#ifdef PENGVIN_PC_REFERENCE
StructuredBuffer<uint> words : register(t0);
Between vertex(uint id : SV_VertexID)
{
    uint marker = (12 * id + 8 <= VIEW_BYTES) ? words[3 * id + 1] : 0;
#else
Between vertex(uint id : SV_VertexID, uint marker : MARKER)
{
#endif
    uint corner = id % 3;
    float x = id < 3 ? -0.875 : 0.125;
    Between o;
    o.position = float4(x + (corner == 1 ? 0.75 : 0), corner == 2 ? 0.625 : -0.625, 0.5, 1);
    o.marker = marker;
    return o;
}

uint pixel(Between i) : SV_Target
{
    return i.marker;
}
