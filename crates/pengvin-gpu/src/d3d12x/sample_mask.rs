pub(crate) const ALL: u64 = u64::MAX;

pub(crate) fn hidden_pixels(mask: u64, samples: u32) -> u8 {
    let kept = if samples >= 16 { 0xffff } else { (1u64 << samples.max(1)) - 1 };
    (0..4).filter(|p| (mask >> (16 * p)) & kept == 0).fold(0, |h, p| h | (1 << p))
}

pub(crate) fn leaves_pixel_out(mask: u64) -> bool {
    (0..4).any(|p| (mask >> (16 * p)) & 0xffff == 0)
}
