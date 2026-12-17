pub(crate) fn jump(at: usize, to: usize) -> Option<[u8; 5]> {
    let rel = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let [a, b, c, d] = rel.to_le_bytes();
    Some([0xe9, a, b, c, d])
}

const INSTRUCTION: usize = 15;

pub(crate) fn place_near(what: &str, at: usize, bytes: &[u8]) -> Option<usize> {
    place_near_reaching(what, at..at + INSTRUCTION, bytes)
}

pub(crate) fn place_near_reaching(
    what: &str,
    reach: std::ops::Range<usize>,
    bytes: &[u8],
) -> Option<usize> {
    let at = reach.start;
    let place = pengvin_linux::mem::near(reach, bytes.len()).ok()?;
    // SAFETY: a fresh mapping of ours, writable and at least `bytes.len()` long.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), place.as_ptr(), bytes.len()) };
    if let Err(error) = pengvin_linux::mem::seal(place, bytes.len()) {
        tracing::error!(%error, "near: memory near the title could not be sealed");
        pengvin_linux::mem::unmap_near(place);
        return None;
    }
    pengvin_probe::code(place.as_ptr() as usize, bytes.len().next_multiple_of(pengvin_linux::mem::PAGE), at, what);
    Some(place.as_ptr() as usize)
}

pub(crate) unsafe fn emit_near_stub(
    what: &str,
    at: usize,
    build: impl FnOnce(usize) -> Option<Vec<u8>>,
) -> Option<[u8; 5]> {
    emit_near_stub_reaching(what, at, at..at + 5, build)
}

pub(crate) fn emit_near_stub_reaching(
    what: &str,
    at: usize,
    reach: std::ops::Range<usize>,
    build: impl FnOnce(usize) -> Option<Vec<u8>>,
) -> Option<[u8; 5]> {
    const MAX_STUB_BYTES: usize = 256;

    let reach = reach.start.min(at)..reach.end.max(at + 5);
    let place = pengvin_linux::mem::near(reach, MAX_STUB_BYTES).ok()?;
    let stub = place.as_ptr() as usize;
    let room = MAX_STUB_BYTES.next_multiple_of(pengvin_linux::mem::PAGE);
    let made = build(stub)
        .filter(|body| body.len() <= room)
        .and_then(|body| Some((jump(at, stub)?, body)))
        .and_then(|(jmp, body)| {
            // SAFETY: the fresh mapping above, writable and `room` long, which nothing runs yet.
            unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), place.as_ptr(), body.len()) };
            pengvin_linux::mem::seal(place, room).ok()?;
            Some(jmp)
        });
    match made {
        Some(_) => pengvin_probe::code(stub, room, at, what),
        None => pengvin_linux::mem::unmap_near(place),
    }
    made
}

pub(crate) fn absolute_jump(to: usize) -> [u8; 14] {
    let mut jump = [0; 14];
    jump[..2].copy_from_slice(&[0xff, 0x25]);
    jump[6..].copy_from_slice(&to.to_le_bytes());
    jump
}

/// # Safety
/// The image is mapped at `base` for `size` bytes and can be written before it runs.
pub(crate) unsafe fn redirect_calls(
    base: usize,
    size: usize,
    calls: &[(usize, usize, usize)],
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};

    let mut sites = Vec::with_capacity(calls.len());
    for &(site, original, target) in calls {
        let expected = (site + 5 <= size && original < size)
            .then(|| jump(base + site, base + original))
            .flatten()
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "call outside the title image"))?;
        let at = base + site;
        let mut expected = expected;
        expected[0] = 0xe8;
        // SAFETY: this five-byte instruction is inside the idle image.
        if unsafe { (at as *const [u8; 5]).read() } != expected {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!("unexpected title call at RVA {site:#x}"),
            ));
        }
        sites.push((at, expected, target));
    }

    let mut patches = Vec::with_capacity(sites.len());
    for (at, expected, target) in sites {
        // SAFETY: prepare a thunk reachable from the checked call.
        let mut replacement =
            unsafe { emit_near_stub("a redirected call's jump", at, |_| Some(absolute_jump(target).to_vec())) }
                .ok_or_else(|| Error::other("no space for a title call thunk"))?;
        replacement[0] = 0xe8;
        patches.push((at, expected, replacement));
    }

    for (i, &(at, _, replacement)) in patches.iter().enumerate() {
        // SAFETY: the title call is still idle.
        if let Err(error) = unsafe {
            pengvin_linux::mem::patch(at, replacement.len(), |bytes| {
                bytes.copy_from_slice(&replacement)
            })
        } {
            for &(site, original, _) in patches[..=i].iter().rev() {
                // SAFETY: restoring checked instructions in the idle image.
                if let Err(restore) = unsafe {
                    pengvin_linux::mem::patch(site, original.len(), |bytes| {
                        bytes.copy_from_slice(&original)
                    })
                } {
                    tracing::error!(site, %restore, "could not restore a title call");
                }
            }
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(at: usize) -> Option<(usize, String)> {
        std::fs::read_to_string("/proc/self/maps")
            .unwrap()
            .lines()
            .find_map(|line| {
                let mut fields = line.split_whitespace();
                let (lo, hi) = fields.next()?.split_once('-')?;
                let (lo, hi) = (
                    usize::from_str_radix(lo, 16).ok()?,
                    usize::from_str_radix(hi, 16).ok()?,
                );
                (lo..hi)
                    .contains(&at)
                    .then(|| (lo, fields.next().unwrap_or_default().to_owned()))
            })
    }

    #[test]
    fn a_stub_is_built_at_its_own_address_sealed_and_reached_by_the_jump() {
        let at = pengvin_linux::mem::code(&[0xc3; 16]).unwrap().as_ptr() as usize;
        let mut built_at = 0;
        // SAFETY: nothing runs the code at `at`, and the jump is not installed.
        let jmp = unsafe {
            emit_near_stub("test", at, |stub| {
                built_at = stub;
                Some(vec![0xb8, 7, 0, 0, 0, 0xc3]) // mov eax, 7; ret
            })
        }
        .expect("memory within reach");
        assert_eq!(Some(jmp), jump(at, built_at));
        assert_eq!(
            pengvin_linux::mem::query(built_at).unwrap().reservation.owner,
            pengvin_linux::mem::Owner::Ours
        );
        assert_eq!(
            mapping(built_at).unwrap().1,
            "r-xp",
            "read and execute, not writable"
        );
        // SAFETY: the sealed stub above, a function of no arguments.
        let seven = unsafe { std::mem::transmute::<usize, extern "C" fn() -> u32>(built_at)() };
        assert_eq!(seven, 7);
        let mut second = 0;
        // SAFETY: as above.
        unsafe {
            emit_near_stub("test", at, |stub| {
                second = stub;
                Some(vec![0xc3])
            })
        }
        .unwrap();
        assert_ne!(mapping(second).unwrap().0, mapping(built_at).unwrap().0);
    }

    #[test]
    fn a_stub_that_is_not_built_leaves_no_mapping() {
        let at = 0x20_0000_0000usize;
        let mut asked = 0;
        // SAFETY: nothing is written anywhere.
        let none = unsafe {
            emit_near_stub("test", at, |stub| {
                asked = stub;
                None
            })
        };
        assert!(none.is_none());
        let got = pengvin_linux::mem::query(asked);
        assert!(
            got.is_none(),
            "its reservation was given back: asked={asked:#x} query={got:?} maps={:?}",
            mapping(asked)
        );
        // SAFETY: as above.
        let long = unsafe {
            emit_near_stub("test", at, |stub| {
                asked = stub;
                Some(vec![0x90; 2 * pengvin_linux::mem::PAGE])
            })
        };
        assert!(long.is_none());
        let got = pengvin_linux::mem::query(asked);
        assert!(
            got.is_none(),
            "long stub reservation was given back: asked={asked:#x} query={got:?} maps={:?}",
            mapping(asked)
        );
    }

    #[test]
    fn placed_bytes_are_within_reach_and_read_only() {
        let at = pengvin_linux::mem::code(&[0xc3; 16]).unwrap().as_ptr() as usize;
        let bytes: Vec<u8> = (0..40).collect();
        let place = place_near("test", at, &bytes).expect("memory within reach");
        assert!(jump(at, place).is_some());
        assert_eq!(mapping(place).unwrap().1, "r-xp");
        assert_eq!(
            // SAFETY: `place` holds the sealed, readable copy of `bytes` made above.
            unsafe { std::slice::from_raw_parts(place as *const u8, bytes.len()) },
            bytes
        );
    }
}
