use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use pengvin_game::hooks::Vignette;
use pengvin_loader::detour::{DetourError, call_site};

const REQUESTS: usize = 4;
const FIRST_REQUEST: usize = 0x10;
const REQUEST: usize = 0x40;
const ENABLED: usize = 0x18;
const STRENGTH: usize = 0x30;

struct Placed {
    base: usize,
    effect: Vignette,
}

static PLACED: OnceLock<Placed> = OnceLock::new();
static DRAWN: AtomicBool = AtomicBool::new(true);

pub fn enabled() -> bool {
    DRAWN.load(Ordering::Relaxed)
}

pub fn set(drawn: bool) {
    DRAWN.store(drawn, Ordering::Release);
}

struct Values {
    intensity: f32,
    colours: [[f32; 9]; 2],
    factors: [[f32; 6]; 2],
    requests: [[(u64, f32); REQUESTS]; 2],
}

impl Values {
    unsafe fn swap(&mut self, placed: &Placed) {
        let effect = &placed.effect;
        let values = (placed.base + effect.values) as *mut f32;
        unsafe {
            std::ptr::swap(values.add(effect.intensity), &mut self.intensity);
            for (first, block) in effect.gradient_colours.into_iter().zip(&mut self.colours) {
                std::ptr::swap(values.add(first).cast(), block);
            }
            for (first, block) in effect.gradient_factors.into_iter().zip(&mut self.factors) {
                std::ptr::swap(values.add(first).cast(), block);
            }
            for (rva, requests) in effect.requested.into_iter().zip(&mut self.requests) {
                swap_requests((placed.base + rva) as *mut u8, requests);
            }
        }
    }
}

unsafe fn swap_requests(table: *mut u8, with: &mut [(u64, f32); REQUESTS]) {
    for (at, (enabled, strength)) in with.iter_mut().enumerate() {
        unsafe {
            let request = table.add(FIRST_REQUEST + at * REQUEST);
            let was = (
                request.add(ENABLED).cast::<u64>().read_unaligned(),
                request.add(STRENGTH).cast::<f32>().read_unaligned(),
            );
            request.add(ENABLED).cast::<u64>().write_unaligned(*enabled);
            request
                .add(STRENGTH)
                .cast::<f32>()
                .write_unaligned(*strength);
            (*enabled, *strength) = was;
        }
    }
}

extern "win64" fn build() {
    let Some(placed) = PLACED.get() else { return };
    let target = placed.base + placed.effect.build_call.target();
    let build = unsafe { std::mem::transmute::<usize, extern "win64" fn()>(target) };
    if enabled() {
        return build();
    }
    let mut kept = Values {
        intensity: 0.0,
        colours: [[1.0; 9]; 2],
        factors: [[1.0; 6]; 2],
        requests: [[(0, 0.0); REQUESTS]; 2],
    };
    unsafe { kept.swap(placed) };
    build();
    unsafe { kept.swap(placed) };
}

pub unsafe fn place(base: usize, effect: Vignette) -> Result<(), DetourError> {
    let site = effect.build_call;
    PLACED.get_or_init(|| Placed { base, effect });
    unsafe { call_site(base + site.rva, site.bytes, build as *const () as usize) }
}
