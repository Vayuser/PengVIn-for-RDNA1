
pub(crate) const STUB_DATA: usize = pengvin_linux::mem::PAGE;

/// Stub code and data pages within `rel32` reach of the image at `base`; the code page is writable until [`seal_stubs`]. Null with no memory in reach.
pub(crate) fn stub_pages(base: usize) -> *mut u8 {
    let image = pengvin_linux::mem::reservation(base).map_or(base..base + 1, |held| held.range);
    pengvin_linux::mem::near(image, 2 * STUB_DATA)
        .inspect(|page| pengvin_probe::code(page.as_ptr() as usize, STUB_DATA, 0, "rico stubs"))
        .map_or(std::ptr::null_mut(), |page| page.as_ptr())
}

/// False when the page could not be closed as code; then nothing may jump to it.
pub(crate) fn seal_stubs(page: usize) -> bool {
    std::ptr::NonNull::new(page as *mut u8)
        .is_some_and(|page| pengvin_linux::mem::seal(page, STUB_DATA).is_ok())
}

pub(crate) fn rel32(from_next: usize, to: usize) -> Option<[u8; 4]> {
    let d = to as i64 - from_next as i64;
    i32::try_from(d).ok().map(i32::to_le_bytes)
}

pub(crate) unsafe fn patch(at: usize, expect: &[u8], code: &[u8]) -> bool {
    // SAFETY: inside the mapped image; made writable for the write and put back.
    unsafe {
        if std::slice::from_raw_parts(at as *const u8, expect.len()) != expect {
            return false;
        }
        pengvin_linux::mem::patch(at, code.len(), |bytes| bytes.copy_from_slice(code)).is_ok()
    }
}

/// `head` (at least 14 bytes, whole position-independent instructions) is displaced into the returned trampoline; None if the bytes differ or no page was had.
/// # Safety
/// Before any title thread can run the function.
pub(crate) unsafe fn trampoline(at: usize, head: &[u8], to: usize) -> Option<usize> {
    let jump = |to: usize| -> [u8; 14] {
        let mut j = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        j[6..].copy_from_slice(&(to as u64).to_le_bytes());
        j
    };
    if head.len() < 14 {
        return None;
    }
    // SAFETY: inside the mapped image, read before anything changes.
    if unsafe { std::slice::from_raw_parts(at as *const u8, head.len()) } != head {
        return None;
    }
    let mut trampoline = head.to_vec();
    trampoline.extend(jump(at + head.len()));
    let page = pengvin_linux::mem::code(&trampoline).ok()?;
    let mut code = vec![0x90u8; head.len()];
    code[..14].copy_from_slice(&jump(to));
    // SAFETY: the head was checked above; per the caller nothing runs it yet.
    unsafe { patch(at, head, &code) }.then_some(page.as_ptr() as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_only_page(bytes: &[u8]) -> usize {
        let mut page = vec![0u8; 0x20];
        page.extend_from_slice(bytes);
        pengvin_linux::mem::code(&page).unwrap().as_ptr() as usize
    }

    fn at(address: usize, len: usize) -> Vec<u8> {
        // SAFETY: the test's own page.
        unsafe { std::slice::from_raw_parts(address as *const u8, len) }.to_vec()
    }

    #[test]
    fn a_jump_goes_over_a_head_only_when_the_bytes_there_are_the_head() {
        let head: Vec<u8> = (1..=16).collect();
        let page = read_only_page(&head);
        let target = page + 0x20;
        let other: Vec<u8> = (101..=116).collect();
        // SAFETY: `target` is in the test's own sealed page, which no thread runs.
        assert!(unsafe { trampoline(target, &other, 0x1122_3344_5566_7788) }.is_none());
        assert_eq!(at(target, 16), head, "other bytes are left alone");
        // SAFETY: as above, `target` is in the test's own page, which no thread runs.
        let made = unsafe { trampoline(target, &head, 0x1122_3344_5566_7788) }.expect("the head is there");
        let now = at(target, 16);
        assert_eq!(now[..6], [0xff, 0x25, 0, 0, 0, 0], "jmp [rip+0]");
        assert_eq!(now[6..14], 0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(now[14..], [0x90, 0x90], "the rest of the head is nops");
        assert_eq!(at(made, 16), head, "the trampoline runs the displaced head first");
    }
}
