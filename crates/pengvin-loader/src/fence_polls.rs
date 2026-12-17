use crate::frame_rate::Patched;
use crate::resolution::{Site, matches, write};

const POLL: usize = 0x4fb0ad0;
const POLL_LEN: usize = 0x161;
const POLL_BLAKE3: &str = "c485c725dad27f105203124e85fa25ec9a3ab85031718859db1fa8090179ad72";
const CONSOLE_STAND_INS: [(usize, [u8; 3], [u8; 3]); 2] = [
    (0x4fb0bd7, [0x0f, 0x01, 0xfa], [0x0f, 0x1f, 0x00]),
    (0x4fb0c00, [0x0f, 0x01, 0xfb], [0xf3, 0x90, 0x90]),
];

const REACHED: Site = Site {
    at: 0x10a330,
    what: "the title's test of a fence value",
    bytes: &[
        0x48, 0x29, 0xd1, 0x48, 0x0f, 0xba, 0xe1, 0x37, 0x0f, 0x93, 0xc0, 0xc3,
    ],
};
const SLEEP_0: Site = Site {
    at: 0x4fb0e90,
    what: "the title's Sleep(0)",
    bytes: &[0x31, 0xc9, 0x48, 0xff, 0x25, 0xff, 0x2c, 0x7e, 0x01],
};
const YIELD: Site = Site {
    at: 0x4fb0c22,
    what: "the fence poll's Sleep(0)",
    bytes: &[0xe8, 0x69, 0x02, 0x00, 0x00],
};

fn mov_rax(value: usize) -> [u8; 10] {
    let mut out = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0];
    out[2..].copy_from_slice(&(value as u64).to_le_bytes());
    out
}

fn stub(base: usize, wait: extern "win64" fn(u64, u64) -> bool) -> Vec<u8> {
    let mut waited = vec![0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xf9, 0x48, 0x89, 0xf2];
    waited.extend(mov_rax(wait as usize));
    waited.extend([
        0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x84, 0xc0, 0x74, 0x01, 0xc3,
    ]);
    let mut compared = mov_rax(base + REACHED.at).to_vec();
    compared.extend([0x49, 0x39, 0xc4, 0x75, waited.len() as u8]);
    let skipped = (compared.len() + waited.len()) as u8;
    let mut code = vec![0x4d, 0x85, 0xf6, 0x75, skipped];
    code.extend(compared);
    code.extend(waited);
    code.extend(mov_rax(base + SLEEP_0.at));
    code.extend([0xff, 0xe0]);
    code
}

unsafe fn recognized(base: usize, size: usize) -> bool {
    if POLL + POLL_LEN > size {
        return false;
    }
    let mut found =
        unsafe { std::slice::from_raw_parts((base + POLL) as *const u8, POLL_LEN) }.to_vec();
    for (at, console, stand_in) in CONSOLE_STAND_INS {
        let spot = &mut found[at - POLL..at - POLL + stand_in.len()];
        if *spot == stand_in {
            spot.copy_from_slice(&console);
        }
    }
    blake3::hash(&found).to_hex().as_str() == POLL_BLAKE3
}

#[allow(clippy::missing_safety_doc)]
pub unsafe fn install(base: usize, size: usize, wait: extern "win64" fn(u64, u64) -> bool) {
    let done = if !unsafe { recognized(base, size) } {
        Patched::Differs
    } else if let Some(differs) = [&REACHED, &SLEEP_0]
        .into_iter()
        .map(|site| unsafe { matches(base, size, site) })
        .find(|found| *found != Patched::Done)
    {
        differs
    } else if let Some(mut call) = unsafe {
        crate::near::emit_near_stub(
            "the title's fence poll, asleep until the card",
            base + YIELD.at,
            |_| Some(stub(base, wait)),
        )
    } {
        call[0] = 0xe8;
        unsafe { write(base, size, &YIELD, &call) }
    } else {
        Patched::Failed("no stub within reach")
    };
    if done == Patched::Done {
        tracing::info!("the title's fence poll sleeps until the card reaches its value");
    } else {
        tracing::warn!(?done, "the title's fence poll is left spinning");
    }
}
