/// The control bit of a driver's SMEM shadow mask: one bit in 38..=46, as the driver ABI gives it.
fn smem_shadow_control_bit(mask: u64) -> Option<u32> {
    (mask.is_power_of_two() && (38..=46).contains(&mask.trailing_zeros())).then(|| mask.trailing_zeros())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShadowKind {
    Low,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowPosition {
    Below,
    Inside,
    Above,
    Crossing,
}

impl WindowPosition {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Below => "below the window",
            Self::Inside => "inside the window",
            Self::Above => "above the window",
            Self::Crossing => "crossing the window's edge",
        }
    }
}

impl ShadowKind {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Low => "SMEM shadow",
            Self::High => "SMEM high alias",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShadowTarget {
    pub start: u64,
    pub len: u64,
    pub kind: ShadowKind,
    pub position: WindowPosition,
}

const ADDRESS_BITS: u64 = (1 << 48) - 1;

pub(crate) fn smem_shadow_target(at: u64, len: u64, mask: u64) -> Option<ShadowTarget> {
    let bit = smem_shadow_control_bit(mask)?;
    let (start, size) = super::context::fault_window(at, len);
    let start = start & ADDRESS_BITS;
    let last = start.checked_add(size - 1)?;
    if last > ADDRESS_BITS {
        return None;
    }
    let (lo, hi) = (crate::um::SPACE.0 as u64, crate::um::SPACE.1 as u64);
    if start < hi && lo <= last {
        return None;
    }
    if start >> bit != last >> bit {
        return None;
    }
    let (control, next) = ((start >> bit) & 1, (start >> (bit + 1)) & 1);
    if control == next {
        return None;
    }
    let target = start ^ mask;
    let end = target + size;
    let position = if end <= lo {
        WindowPosition::Below
    } else if target >= hi {
        WindowPosition::Above
    } else if target >= lo && end <= hi {
        WindowPosition::Inside
    } else {
        WindowPosition::Crossing
    };
    Some(ShadowTarget { start: target, len: size, kind: if control == 1 { ShadowKind::Low } else { ShadowKind::High }, position })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smem_shadow_target_decodes_only_unequal_control_bits() {
        let mask = 1 << 46;
        let low = smem_shadow_target(0x4000_0001_4000, 0x1000, mask).unwrap();
        assert_eq!((low.start, low.kind, low.position), (0x14000, ShadowKind::Low, WindowPosition::Below));
        let high = smem_shadow_target(0x8000_0123_4000, 0x1000, mask).unwrap();
        assert_eq!((high.start, high.kind, high.position), (0xc000_0123_4000, ShadowKind::High, WindowPosition::Above));
        assert_eq!(smem_shadow_target(0xffff_8000_0123_4000, 0x1000, mask), Some(high));
        assert_eq!(smem_shadow_target(0xc000_0123_4000, 0x1000, mask), None);
        assert_eq!(smem_shadow_target(0x14000, 0x1000, mask), None);
        assert_eq!(smem_shadow_target(0x4000_0001_4000, 0x1000, 0), None);
    }

    #[test]
    fn smem_shadow_target_places_the_whole_fault_range() {
        let mask = 1 << 46;
        let (lo, hi) = (crate::um::SPACE.0 as u64, crate::um::SPACE.1 as u64);
        let first = smem_shadow_target(0x4000_0000_0000 | lo, 0x1000, mask).unwrap();
        assert_eq!((first.start, first.position), (lo, WindowPosition::Inside));
        let last = smem_shadow_target(0x4000_0000_0000 | (hi - 0x1000), 0x1000, mask).unwrap();
        assert_eq!((last.start, last.position), (hi - 0x1000, WindowPosition::Inside));
        let above = smem_shadow_target(0x4000_0000_0000 | hi, 0x1000, mask).unwrap();
        assert_eq!((above.start, above.position), (hi, WindowPosition::Above));
        let across = smem_shadow_target(0x4000_0000_0000, 8 << 20, mask).unwrap();
        assert_eq!((across.start, across.len, across.position), (0, 8 << 20, WindowPosition::Crossing));
        assert_eq!(smem_shadow_target(lo, 0x1000, mask), None, "a raw report inside the window");
        assert_eq!(smem_shadow_target(0x3fff_ffff_f000, 0x2000, mask), None, "a range over a control-bit segment boundary");
    }
}
