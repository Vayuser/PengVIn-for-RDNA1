use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::resource::ResourceDesc;

pub(crate) const SLICES: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
enum Slice {
    Rt,
    Textures,
    Targets,
    Buffers,
    Other,
}

static BY_USE: [AtomicU64; SLICES] = [const { AtomicU64::new(0) }; SLICES];

fn classify(desc: &ResourceDesc, acceleration_structure: bool) -> Slice {
    match desc.dimension {
        1 if acceleration_structure || desc.flags & 0x100 != 0 => Slice::Rt,
        1 => Slice::Buffers,
        2..=4 if desc.flags & 0x3 != 0 => Slice::Targets,
        2..=4 => Slice::Textures,
        _ => Slice::Other,
    }
}

pub(crate) struct Charge {
    slice: Slice,
    bytes: u64,
}

impl Charge {
    fn new(slice: Slice, bytes: u64) -> Self {
        BY_USE[slice as usize].fetch_add(bytes, Relaxed);
        Self { slice, bytes }
    }

    pub(crate) fn resource(desc: &ResourceDesc, acceleration_structure: bool, bytes: u64) -> Self {
        Self::new(classify(desc, acceleration_structure), bytes)
    }

    pub(crate) fn acceleration_structure(bytes: u64) -> Self {
        Self::new(Slice::Rt, bytes)
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        BY_USE[self.slice as usize].fetch_sub(self.bytes, Relaxed);
    }
}

pub(crate) fn by_use() -> Option<(u64, [u64; SLICES])> {
    let (allocated, _) = super::accounts::heap_usage()?;
    let mut parts = BY_USE.each_ref().map(|bytes| bytes.load(Relaxed));
    let known = parts[..Slice::Other as usize].iter().sum::<u64>();
    parts[Slice::Other as usize] = allocated.saturating_sub(known);
    Some((allocated, parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_and_image_flags_identify_the_resource_use() {
        let mut desc = ResourceDesc {
            dimension: 1,
            alignment: 0,
            width: 64,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: 0,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        };
        for (dimension, flags, rt, expected) in [
            (1, 0x100, false, Slice::Rt),
            (1, 0, true, Slice::Rt),
            (1, 0, false, Slice::Buffers),
            (3, 0x5, false, Slice::Targets),
            (3, 0x2, false, Slice::Targets),
            (3, 0x4, false, Slice::Textures),
            (0, 0, false, Slice::Other),
        ] {
            desc.dimension = dimension;
            desc.flags = flags;
            assert_eq!(classify(&desc, rt), expected);
        }
    }
}
