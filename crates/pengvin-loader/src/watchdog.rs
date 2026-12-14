//! Credit: pengvin-linux-nvidia's branch Kowalski (9220ec9, ee05f0e, 6898c7a); the 300 s check was found by Sqaarf.

use crate::resolution::Site;

pub(crate) struct Held {
    pub site: Site,
    pub code: &'static [u8],
}

/// The thread at +0x2215a60 counts down 30 s without a frame; at 0 each of its two loops jumps to a store to address 0 (+0x2215c35), and a heartbeat older than 300 s ends the title too.
/// The handler at +0x23cf620 (reached only from those end paths, via its pointer at +0x71b6348) is a second layer once the jumps are out.
pub(crate) const HELD: [Held; 4] = [
    Held {
        site: Site {
            at: 0x2215c6e,
            what: "the frame watchdog's end of its 30 s",
            bytes: &[0xff, 0xcd, 0x74, 0x04, 0x89, 0xeb], // dec ebp; je +4; mov ebx, ebp
        },
        code: &[0xff, 0xcd, 0x66, 0x90, 0x89, 0xeb],
    },
    Held {
        site: Site {
            at: 0x2215d82,
            what: "the frame watchdog's end of its 30 s, in its other loop",
            bytes: &[0xff, 0xcd, 0x74, 0x04, 0x89, 0xe8], // dec ebp; je +4; mov eax, ebp
        },
        code: &[0xff, 0xcd, 0x66, 0x90, 0x89, 0xe8],
    },
    Held {
        site: Site {
            at: 0x2215bd8,
            what: "the frame watchdog's 300 s heartbeat check",
            bytes: &[0xc5, 0x78, 0x2e, 0xc7, 0x73, 0x2e], // vucomiss xmm8, xmm7; jae +0x2e
        },
        code: &[0xc5, 0x78, 0x2e, 0xc7, 0x66, 0x90],
    },
    Held {
        site: Site {
            at: 0x23cf683,
            what: "the hang handler's store to address 0",
            // mov dword ptr [0], 0x4d8bd421
            bytes: &[
                0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xd4, 0x8b, 0x4d,
            ],
        },
        code: &[
            0x66, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x66, 0x90,
        ],
    },
];

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
pub unsafe fn apply_asked(base: usize, size: usize) {
    use crate::frame_rate::Patched;
    use crate::resolution::{matches, write};
    if !crate::settings::settings().hold_watchdog {
        return;
    }
    let differs = HELD
        .iter()
        // SAFETY: the caller's promise.
        .map(|h| (&h.site, unsafe { matches(base, size, &h.site) }))
        .find(|(_, found)| *found != Patched::Done);
    if let Some((site, found)) = differs {
        tracing::warn!(
            site = format_args!("{:#x}", site.at),
            what = site.what,
            ?found,
            "title watchdog: NOT held, the title's bytes there are not the ones expected (another build?)"
        );
        println!(
            "title watchdog: NOT held ({} at title+{:#x}: {found:?})",
            site.what, site.at
        );
        return;
    }
    for h in &HELD {
        // SAFETY: the caller's promise; the bytes were compared above.
        let done = unsafe { write(base, size, &h.site, h.code) };
        tracing::warn!(
            site = format_args!("{:#x}", h.site.at),
            what = h.site.what,
            ?done,
            "title watchdog: held (dev.hold_watchdog), the title does not end itself over a stall"
        );
        println!(
            "title watchdog: held, {} at title+{:#x}: {done:?}",
            h.site.what, h.site.at
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_jumps_are_taken_out_and_nothing_else() {
        for (h, jump, to) in [
            (&HELD[0], 2, 0x2215c76),
            (&HELD[1], 2, 0x2215d8a),
            (&HELD[2], 4, 0x2215c0c),
        ] {
            let (was, now) = (h.site.bytes, h.code);
            assert!(
                matches!(was[jump], 0x74 | 0x73),
                "{}: a je or jae",
                h.site.what
            );
            assert_eq!(
                h.site.at + jump + 2 + was[jump + 1] as usize,
                to,
                "{}",
                h.site.what
            );
            assert_eq!(now[jump..jump + 2], [0x66, 0x90]);
            assert_eq!(
                (&now[..jump], &now[jump + 2..]),
                (&was[..jump], &was[jump + 2..])
            );
        }
        for h in &HELD {
            assert_eq!(h.code.len(), h.site.bytes.len(), "{}", h.site.what);
        }
    }
}
