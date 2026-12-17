use crate::frame_rate::Patched;
use crate::resolution::{Site, matches, write};

const MIB: u64 = 1 << 20;

pub(crate) const POOL_2: [Site; 2] = [
    Site { at: 0x6186268, what: "Series S pool 2's size", bytes: &[0x00, 0x00, 0xd0, 0x4f, 0, 0, 0, 0] },
    Site { at: 0x61862b8, what: "Series X pool 2's size", bytes: &[0x00, 0x00, 0x70, 0x89, 0, 0, 0, 0] },
];

pub(crate) const TRANSIENT: Site = Site {
    at: 0x1d488ac,
    what: "the transient pages (Series S, Series X)",
    bytes: &[0xb8, 0x90, 0x12, 0x00, 0x00, 0xbe, 0x60, 0x2c, 0x00, 0x00],
};

/// Pool 2's allocator hands out 32-bit offsets (0xffffffff for none): it takes less than 4 GiB.
const POOL_2_LARGEST_MB: u64 = 4095;

const ARRAY_PAGES: u64 = 16384;

pub(crate) const ARRAY_USES: [Site; 4] = [
    Site { at: 0x2473fa1, what: "the transient page array (lea r11)", bytes: &[0x4c, 0x8d, 0x1d, 0x38, 0x6f, 0x17, 0x05] },
    Site { at: 0x2474079, what: "the transient page array (lea r11)", bytes: &[0x4c, 0x8d, 0x1d, 0x60, 0x6e, 0x17, 0x05] },
    Site { at: 0x24740ec, what: "the transient page array (lea r11)", bytes: &[0x4c, 0x8d, 0x1d, 0xed, 0x6d, 0x17, 0x05] },
    Site { at: 0x5eb278d, what: "the transient page array (lea r8)", bytes: &[0x4c, 0x8d, 0x05, 0x4c, 0x87, 0x73, 0x01] },
];

const TRANSIENT_LARGEST_MB: u64 = 4095;

const OWN_PIXELS: u64 = 2560 * 1440;
const MEASURED_PIXELS: u64 = 3840 * 2160;
const SERIES_X_POOL_2_MB: u64 = 2199;
const POOL_2_HELD_MB: u64 = 3223;
const SERIES_X_TRANSIENT_MB: u64 = 710;

pub fn render_size((width, height): (u32, u32), scale: f32) -> (u32, u32) {
    let side = |n: u32| ((n as f32 * scale) as u32) & !1;
    (side(width), side(height))
}

pub(crate) fn sized(pixels: u64) -> Option<(u64, u64)> {
    if pixels <= OWN_PIXELS {
        return None;
    }
    let delta = u128::from(pixels - OWN_PIXELS);
    let pool_2 = (u128::from(SERIES_X_POOL_2_MB)
        + u128::from(POOL_2_HELD_MB - SERIES_X_POOL_2_MB) * delta
            / u128::from(MEASURED_PIXELS - OWN_PIXELS))
        .clamp(u128::from(POOL_2_HELD_MB), u128::from(POOL_2_LARGEST_MB)) as u64;
    let need = 183 + 135 * u128::from(pixels) / 1_000_000;
    let transient = (need * 115)
        .div_ceil(100)
        .clamp(u128::from(SERIES_X_TRANSIENT_MB), u128::from(TRANSIENT_LARGEST_MB)) as u64;
    Some((pool_2, transient))
}

pub(crate) fn pool_2_code(mb: u64) -> Vec<u8> {
    (mb * MIB).to_le_bytes().to_vec()
}

pub(crate) fn transient_code(mb: u64) -> Vec<u8> {
    let pages = u32::try_from(mb * 16).expect("a size in range is under 2^32 pages");
    let mut code = vec![0xb8];
    code.extend(pages.to_le_bytes());
    code.push(0xbe);
    code.extend(pages.to_le_bytes());
    code
}

pub(crate) fn lea_code(site: &Site, base: usize, to: usize) -> Option<Vec<u8>> {
    let end = (base + site.at + site.bytes.len()) as i128;
    let disp = i32::try_from(to as i128 - end).ok()?;
    let mut code = site.bytes[..3].to_vec();
    code.extend(disp.to_le_bytes());
    Some(code)
}

/// # Safety
/// As [`apply`]'s.
unsafe fn write_all(base: usize, size: usize, name: &str, asked: &[(&Site, Vec<u8>)]) -> bool {
    for (site, _) in asked {
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            println!("{name}: not applied: {} at title+{:#x}: {found:?}", site.what, site.at);
            return false;
        }
    }
    for (site, code) in asked {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, code) };
        tracing::info!(site = format_args!("{:#x}", site.at), what = site.what, ?done, "{name}: patched");
        if done != Patched::Done {
            println!("{name}: not applied: {} at title+{:#x}: {done:?}", site.what, site.at);
            return false;
        }
    }
    true
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply(base: usize, size: usize, render: Option<(u32, u32)>) {
    let Some((w, h)) = render else {
        return;
    };
    let Some((pool_2_mb, transient_mb)) = sized(u64::from(w) * u64::from(h)) else {
        return;
    };
    let why = format!("for a {w}x{h} render");
    let code = pool_2_code(pool_2_mb);
    // SAFETY: the caller's promise.
    if unsafe { write_all(base, size, "pool 2", &[(&POOL_2[0], code.clone()), (&POOL_2[1], code)]) } {
        println!("pool 2: {pool_2_mb} MiB on either console {why}, in place of 2199 (Series X) and 1277 (Series S)");
    }
    let pages = transient_mb * 16;
    let mut asked = vec![(&TRANSIENT, transient_code(transient_mb))];
    let mut moved = None;
    if pages > ARRAY_PAGES {
        let first = base + ARRAY_USES[0].at;
        let last = base + ARRAY_USES[3].at + ARRAY_USES[3].bytes.len();
        let Ok(array) = pengvin_linux::mem::near(first..last, (pages * 8) as usize) else {
            println!("transient pages: not applied: no memory in reach of the array's users for {pages} pages");
            return;
        };
        let to = array.as_ptr() as usize;
        let codes: Option<Vec<_>> = ARRAY_USES.iter().map(|site| lea_code(site, base, to)).collect();
        let Some(codes) = codes else {
            println!("transient pages: not applied: the array at {to:#x} is out of reach");
            pengvin_linux::mem::unmap_near(array);
            return;
        };
        asked.extend(ARRAY_USES.iter().zip(codes));
        moved = Some(array);
    }
    // SAFETY: the caller's promise.
    if unsafe { write_all(base, size, "transient pages", &asked) } {
        let array = moved.map_or("the title's array".to_string(), |array| format!("{pages} pages' array at {:#x}", array.as_ptr() as usize));
        println!("transient pages: {transient_mb} MiB on either console {why}, in place of 710 (Series X) and 297 (Series S); {array}");
    } else if let Some(array) = moved {
        // Another boot patch already sized these pages: leave the title's code alone and the
        // mapping we never wired up goes back.
        pengvin_linux::mem::unmap_near(array);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_array_uses_aim_at_the_array_and_can_be_aimed_elsewhere() {
        const IMAGE: usize = 0x1_4000_0000;
        for site in &ARRAY_USES {
            assert_eq!(lea_code(site, IMAGE, IMAGE + 0x75eaee0).as_deref(), Some(site.bytes), "{:#x}", site.at);
            let moved = lea_code(site, IMAGE, IMAGE + 0x7000_0000).unwrap();
            assert_eq!(moved[..3], site.bytes[..3]);
            let disp = i32::from_le_bytes(moved[3..].try_into().unwrap()) as i64;
            assert_eq!((IMAGE + site.at + 7) as i64 + disp, (IMAGE + 0x7000_0000) as i64);
        }
        assert_eq!(lea_code(&ARRAY_USES[0], IMAGE, IMAGE + 0x2473fa8 + (1 << 31)), None);
    }

}
