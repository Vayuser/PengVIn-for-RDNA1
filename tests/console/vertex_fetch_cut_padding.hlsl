#define ROOT "RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), SRV(t0)"
#define TARGETS R32_UINT
#define DRAW 6, 1
#define VERTEX_LAYOUT MARKER 0 R32_UINT 0 4 0
#define VERTEX_BUFFER 0 t0 12 44
#define VIEW_BYTES 44
#include "vertex_fetch.hlsli"
