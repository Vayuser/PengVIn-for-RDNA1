use super::native::{BufferPublication, encode_cbv_vsharp};
use super::ImageSlotWords;

pub(crate) const CBV_SRV_UAV_INCREMENT: u32 = 32;
pub(crate) const SAMPLER_INCREMENT: u32 = 16;
pub(crate) const RTV_INCREMENT: u32 = 64;
pub(crate) const DSV_INCREMENT: u32 = 64;

const INCREMENTS: [u32; 4] = [
    CBV_SRV_UAV_INCREMENT,
    SAMPLER_INCREMENT,
    RTV_INCREMENT,
    DSV_INCREMENT,
];

pub(crate) fn increment(kind: u32) -> Option<u32> {
    INCREMENTS.get(kind as usize).copied()
}

pub(crate) fn heap_created(desc: [u32; 4], start: u64, size: u64, placed: bool) {
    crate::d3d12x::release_slots::heap_made(desc[0], start, size);
    crate::d3d12x::slot_map::heap_made(desc, start, size, placed);
    if desc[0] == 0 && desc[2] & 1 != 0 {
        crate::d3d12x::bindless_split::heap_made(start, size, placed);
    }
}

pub(crate) fn heap_destroyed(desc: [u32; 4], start: u64) {
    if desc[0] == 0 && desc[2] & 1 != 0 {
        crate::d3d12x::bindless_split::heap_gone(start);
    }
    crate::d3d12x::release_slots::heap_gone(desc[0], start);
    crate::d3d12x::slot_map::heap_gone(desc[0], start);
}

pub(crate) fn write_slot32(handle: u64, words: &[u32]) -> bool {
    if handle == 0 {
        return true;
    }
    let mut slot = [0u32; 8];
    let n = words.len().min(8);
    slot[..n].copy_from_slice(&words[..n]);
    let store = || unsafe { (handle as *mut [u32; 8]).write_unaligned(slot) };
    let stored = crate::d3d12x::slot_map::written(handle, &slot, store);
    if stored {
        crate::d3d12x::bindless_split::mark_dirty_slot(handle);
    }
    stored
}

pub(crate) fn write_slot16(handle: u64, words: [u32; 4]) {
    if handle != 0 {
        unsafe { (handle as *mut [u32; 4]).write_unaligned(words) };
    }
}

pub(crate) fn publish_null_slot(handle: u64) -> [u32; 8] {
    write_slot32(handle, &[]);
    [0; 8]
}

pub(crate) fn publish_cbv_slot(handle: u64, va: u64, size: u32) {
    write_slot32(handle, &encode_cbv_vsharp(va, size));
}

pub(crate) fn publish_buffer_slot(handle: u64, info: Option<&BufferPublication>) {
    let Some(info) = info else {
        publish_null_slot(handle);
        return;
    };
    write_slot32(handle, &info.words);
}

pub(crate) fn publish_image_slot(
    handle: u64,
    address: u64,
    first: u32,
    id: u64,
    words: ImageSlotWords,
) -> [u32; 8] {
    crate::d3d12x::release_slots::view_written(&words.slot, address, first, id);
    if handle != 0 {
        let store = || unsafe { (handle as *mut [u32; 8]).write_unaligned(words.slot) };
        let visible = crate::d3d12x::slot_map::publish_view(handle, address, first, id, store);
        if visible && !crate::d3d12x::bindless_split::contains(handle) {
            crate::d3d12x::textures::read_through_unmirrored_slot(address);
        }
        crate::d3d12x::bindless_split::mark_dirty_slot(handle);
    }
    words.slot
}

pub(crate) fn publish_handle_slot(
    at: u64,
    words: ImageSlotWords,
    store: &mut dyn FnMut(&mut dyn FnMut()),
) -> [u32; 8] {
    if at == 0 {
        return words.slot;
    }
    let mut stored = 0u32;
    store(&mut || {
        stored += 1;
        // SAFETY: `at` is a slot of the title's descriptor heap, 32 bytes, which the title gave
        // the view call to write.
        unsafe { (at as *mut [u32; 8]).write_unaligned(words.slot) };
    });
    debug_assert_eq!(
        stored, 1,
        "a descriptor arm's store hook stores exactly once"
    );
    if stored != 0 {
        crate::d3d12x::bindless_split::mark_dirty_slot(at);
    }
    words.slot
}

pub(crate) fn publish_zero_image_slot(handle: u64, words: ImageSlotWords) -> [u32; 8] {
    write_slot32(handle, &words.slot);
    words.slot
}

pub(crate) fn publish_offline_image_slot(handle: u64, words: [u32; 8]) -> [u32; 8] {
    write_slot32(handle, &words);
    words
}

pub(crate) fn copy_slots_simple(count: u32, dst: u64, src: u64, kind: u32) {
    let Some(step) = increment(kind) else {
        return;
    };
    if count == 0 || dst == 0 || src == 0 || dst == src {
        return;
    }
    let bytes = count as usize * step as usize;
    if kind != 0 {
        unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, bytes) };
        return;
    }
    crate::d3d12x::slot_map::copy(dst, src, bytes);
    crate::d3d12x::bindless_split::mark_dirty_range(dst, bytes);
}

pub(crate) fn copy_slot_ranges(
    dst_starts: &[u64],
    dst_sizes: &[u32],
    src_starts: &[u64],
    src_sizes: &[u32],
    kind: u32,
) {
    let Some(step) = increment(kind).map(u64::from) else {
        return;
    };
    let mut dst_iter = dst_starts
        .iter()
        .zip(dst_sizes)
        .flat_map(|(&at, &n)| (0..u64::from(n)).map(move |k| at + k * step));
    'ranges: for (&src_at, &n) in src_starts.iter().zip(src_sizes) {
        for k in 0..u64::from(n) {
            let Some(dst) = dst_iter.next() else {
                break 'ranges;
            };
            let src = src_at + k * step;
            if dst == 0 || src == 0 || dst == src {
                continue;
            }
            if kind != 0 {
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, step as usize) };
                continue;
            }
            crate::d3d12x::slot_map::copy(dst, src, step as usize);
            crate::d3d12x::bindless_split::mark_dirty_slot(dst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_increments_match_slot_sizes() {
        assert_eq!(increment(0), Some(32));
        assert_eq!(increment(1), Some(16));
        assert_eq!(increment(2), Some(64));
        assert_eq!(increment(3), Some(64));
        assert_eq!(increment(4), None);
    }

    #[test]
    fn write_slot32_zero_fills_tail_and_copy_slots_simple_propagates() {
        let mut backing = [[0xFFFF_FFFFu32; 8]; 3];
        let base = backing.as_mut_ptr() as u64;
        let slot = |i: u64| base + i * u64::from(CBV_SRV_UAV_INCREMENT);

        let v = [0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444];
        assert!(write_slot32(slot(0), &v));
        assert_eq!(backing[0], [v[0], v[1], v[2], v[3], 0, 0, 0, 0]);

        copy_slots_simple(1, slot(1), slot(0), 0);
        assert_eq!(backing[1], backing[0]);

        publish_null_slot(slot(2));
        assert_eq!(backing[2], [0; 8]);
    }

    #[test]
    fn a_handle_slot_is_written_by_its_arms_store_hook_once() {
        let mut backing = [[0xFFFF_FFFFu32; 8]; 2];
        let at = backing.as_mut_ptr() as u64;
        let words = ImageSlotWords {
            slot: [7, 1, 2, 3, 0, 0, 0, 0],
        };
        let read = || unsafe { (at as *const [u32; 8]).read_unaligned() };
        let seen = std::cell::RefCell::new(Vec::new());
        let mut hook = |store: &mut dyn FnMut()| {
            let before = read();
            store();
            seen.borrow_mut().push((before, read()));
        };
        let written = publish_handle_slot(at, words, &mut hook);
        assert_eq!(written, words.slot);
        assert_eq!(backing[0], words.slot);
        assert_eq!(backing[1], [0xFFFF_FFFF; 8], "the next slot untouched");
        assert_eq!(*seen.borrow(), [([0xFFFF_FFFF; 8], words.slot)]);
        assert_eq!(publish_handle_slot(0, words, &mut hook), words.slot);
        assert_eq!(seen.borrow().len(), 1);
    }

    #[test]
    fn write_slot16_writes_exact_four_dwords() {
        let mut backing = [[0u32; 4]; 2];
        let base = backing.as_mut_ptr() as u64;
        let words = [0xAAAA_BBBB, 0xCCCC_DDDD, 0xEEEE_FFFF, 0x1234_5678];
        write_slot16(base, words);
        assert_eq!(backing[0], words);
        assert_eq!(backing[1], [0; 4]);
    }
}
