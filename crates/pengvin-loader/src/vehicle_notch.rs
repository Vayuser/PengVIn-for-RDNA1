//! Ports the PS5's R2 throttle notch (source 1937662562) to run after the Xbox producer `0x140d1b510`, which only turns the source off.
//! The throttle here is the pad's right trigger after its dead zone (pad +0x4c), not the accelerate action's control value.

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};

const CALL_SITE: usize = 0xd1_ab6a;
const PRODUCER: usize = 0xd1_b510;
const PLAYER_VEHICLE: usize = 0x4dd_7540;
const CONTROL_MODE: usize = 0x74_f3b0;
const PROFILE_CHOOSER: usize = 0xd1_bc90;
const PRODUCER_GATE: usize = 0xd1_bab0;
const SOURCE_FIND: usize = 0xd1_b0b0;
const SOURCE_GET: usize = 0xd1_b010;
const COMPONENT_12: usize = 0x4ec_2d10;
const COMPONENT_17: usize = 0x4e2_4670;

const NOTCH_SOURCE: u32 = 1_937_662_562;
const SOURCE_TYPE: u32 = 3_185_043_843;

type Producer = extern "win64" fn(usize, usize) -> u8;
type Lookup = extern "win64" fn(u32) -> usize;
type Mode = extern "win64" fn(usize) -> u32;
type Chooser = extern "win64" fn(usize, *mut u32, *mut u32, u8) -> u64;
type Gate = extern "win64" fn(u32, u64, u8) -> u8;
type Find = extern "win64" fn(usize, *mut [u8; 4], u32) -> u64;
type Get = extern "win64" fn(usize, *mut [usize; 2], *const [u8; 4]) -> u64;
type IsType = extern "win64" fn(usize, u32) -> u8;
type SetKey = extern "win64" fn(usize, u32);

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The PS5's recorded throttle (its global 0xA97B390), as f32 bits; -1 at start.
static RECORDED: AtomicU32 = AtomicU32::new(0xbf80_0000);
static THROTTLE: AtomicU32 = AtomicU32::new((-1.0f32).to_bits());

pub(crate) fn sample_throttle(value: f32) {
    let value = if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        -1.0
    };
    THROTTLE.store(value.to_bits(), Ordering::Relaxed);
}

fn decide(class: u8, gated: bool, geared: bool, throttle: f32, recorded: &mut f32) -> bool {
    if !gated {
        return false;
    }
    if (9..=11).contains(&class) {
        return true;
    }
    if geared {
        *recorded = throttle;
        return true;
    }
    // As compared there: off unless recorded+0.1 > throttle > recorded-0.1.
    if *recorded + 0.1 > throttle && throttle > *recorded - 0.1 {
        return true;
    }
    *recorded = -1.0;
    false
}

/// # Safety
/// `T` is a function pointer type matching the title function at `offset` (see the constants
/// above), and the image is installed at `BASE`.
unsafe fn at<T: Copy>(offset: usize) -> T {
    const { assert!(size_of::<T>() == size_of::<usize>()) };
    let addr = BASE.load(Ordering::Relaxed) + offset;
    // SAFETY: per the caller, `T` is a function pointer, the size of `addr` (asserted above).
    unsafe { std::mem::transmute_copy(&addr) }
}

extern "win64" fn producer(owner: usize, player: usize) -> u8 {
    // SAFETY: `Producer` is the type of the title's producer at `PRODUCER`, which `install`
    // wrapped once `BASE` was set.
    let original: Producer = unsafe { at(PRODUCER) };
    let result = original(owner, player);
    // SAFETY: called where the title calls its producer, with its arguments.
    unsafe { notch(owner, player) };
    result
}

/// # Safety
/// `owner` and `player` are what the title passes its vehicle producer.
unsafe fn notch(owner: usize, player: usize) {
    if owner == 0 || player == 0 {
        return;
    }
    // SAFETY: per the caller `owner` and `player` (non-null, checked) are the producer's; the
    // reads follow the producer's own, and the calls are the title functions it and the PS5 block
    // call, on the title's thread, with the arguments they are given there.
    unsafe {
        let player_id = *((player + 156) as *const u32);
        let holder = at::<Lookup>(PLAYER_VEHICLE)(player_id);
        if holder == 0 || *((holder + 16) as *const u8) & 0x20 == 0 {
            return;
        }
        let vehicle = *((holder + 2200) as *const usize);
        if vehicle == 0 {
            return;
        }
        let class = *((vehicle + 250) as *const u8);
        if class == 8 {
            return;
        }
        let vehicle_id = *((vehicle + 156) as *const u32);
        let mode = at::<Mode>(CONTROL_MODE)(player);
        let simple = (mode & !2) == 0 || mode == 3;
        let (mut key, mut other) = (0u32, 0u32);
        at::<Chooser>(PROFILE_CHOOSER)(vehicle, &mut key, &mut other, simple as u8);
        let gate = at::<Gate>(PRODUCER_GATE)(player_id, vehicle_id as u64, class) != 0;
        let flagged = match at::<Lookup>(COMPONENT_12)(vehicle_id) {
            0 => true,
            c => *((c + 0x14d) as *const u8) != 0,
        };
        let geared = match at::<Lookup>(COMPONENT_17)(vehicle_id) {
            0 => false,
            c => *((c + 0x5d0) as *const u16) != 0xffff && *((c + 0x5d8) as *const u16) != 0xffff,
        };
        let throttle = f32::from_bits(THROTTLE.load(Ordering::Relaxed));
        let mut recorded = f32::from_bits(RECORDED.load(Ordering::Relaxed));
        let apply = decide(class, gate && flagged, geared, throttle, &mut recorded);
        RECORDED.store(recorded.to_bits(), Ordering::Relaxed);

        let registry = owner + 704;
        let mut handle = [0u8; 4];
        at::<Find>(SOURCE_FIND)(registry, &mut handle, NOTCH_SOURCE);
        if handle[2] == 0 || u16::from_le_bytes([handle[0], handle[1]]) == 0 {
            return;
        }
        let key_handle = [handle[0], handle[1], handle[2], 0];
        let mut got = [0usize; 2];
        at::<Get>(SOURCE_GET)(registry, &mut got, &key_handle);
        let (refs, source) = (got[0], got[1]);
        if source == 0 || refs == 0 {
            return;
        }
        let table = *(source as *const *const usize);
        let is_type: IsType = std::mem::transmute(*table);
        let busy = &*((owner + 744) as *const AtomicI32);
        if is_type(source, SOURCE_TYPE) != 0 {
            busy.fetch_add(1, Ordering::SeqCst);
            (*(refs as *const AtomicI32)).fetch_sub(1, Ordering::SeqCst);
            if apply {
                let set_key: SetKey = std::mem::transmute(*table.add(10));
                set_key(source, key);
            } else {
                *((source + 24) as *mut u8) = 0;
            }
            busy.fetch_sub(1, Ordering::SeqCst);
        } else {
            (*(refs as *const AtomicI32)).fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
pub(crate) unsafe fn install(base: usize, size: usize) {
    if CALL_SITE + 5 > size || PRODUCER >= size {
        return;
    }
    BASE.store(base, Ordering::Relaxed);
    let sites = [(CALL_SITE, PRODUCER, producer as *const () as usize)];
    // SAFETY: the image is mapped and still idle, as promised by the caller.
    match unsafe { crate::near::redirect_calls(base, size, &sites) } {
        Ok(()) => tracing::info!("R2 notch: vehicle trigger producer hooked"),
        Err(error) => tracing::warn!(%error, "R2 notch: vehicle hook unavailable"),
    }
}
