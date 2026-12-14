#ifdef __spirv__
[[vk::ext_instruction(/* OpQuantizeToF16 */ 116)]]
float quantize_half(float value);
#endif

float half_ddx(float16_t value)
{
#ifdef __spirv__
    // Keep the rounding step in the PC reference. RADV can fold a plain
    // f32 -> f16 -> f32 conversion pair out of the derivative.
    return quantize_half(ddx(float(value)));
#else
    return ddx(value);
#endif
}
