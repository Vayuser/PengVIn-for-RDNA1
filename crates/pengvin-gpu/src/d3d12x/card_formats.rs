//! GFX11.5/11.7 want `RESOURCE_LEVEL` in the `V#`'s word 3, which the host passes as 0, so the card path stays off there.


use std::sync::OnceLock;
use pengvin_probe::Mutex;

use pengvin_shader::spirv::CARD_FORMATS_GFX12;

const COUNTS: u64 = (1 << 37) - (28 << 20);
const REASONS: [&str; 4] = ["format", "add_tid_swizzle_or_oob_select", "stride_below_element", "reach_outside_title_memory"];
const BYTES: usize = 4 * REASONS.len();

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(gfx12_host)
}

fn gfx12_host() -> bool {
    super::backend::get().is_some_and(|vk| vk.host_gfx == pengvin_shader::HostGfx::Gfx12)
}

static GFX11_NATIVE: OnceLock<bool> = OnceLock::new();

pub(crate) fn gfx11_native_on(gfx11_0: bool) -> bool {
    *GFX11_NATIVE.get_or_init(|| gfx11_0)
}

pub(crate) fn gfx11_native() -> bool {
    GFX11_NATIVE.get().copied().unwrap_or(false)
}

pub(crate) fn formats() -> [u128; 2] {
    if on() { CARD_FORMATS_GFX12 } else { [0; 2] }
}

pub(crate) fn missed() -> Option<u64> {
    on().then_some(COUNTS)
}

static MADE: OnceLock<bool> = OnceLock::new();
static TOLD: Mutex<[u32; 4]> = Mutex::new([0; 4]);

pub(crate) fn start() {
    MADE.get_or_init(|| {
        if !on() {
            return false;
        }
        let made = crate::um::own_at(COUNTS as usize, BYTES).is_some();
        if !made {
            panic!("the typed accesses' counts at {COUNTS:#x} cannot be made");
        }
        unsafe { std::ptr::write_bytes(COUNTS as *mut u8, 0, BYTES) };
        tracing::info!("typed buffer accesses by index go to the card's own instruction on a GFX12 or GFX11.0 host");
        true
    });
}

pub(crate) fn report() {
    if !MADE.get().copied().unwrap_or(false) {
        return;
    }
    let now = unsafe { std::ptr::read_volatile(COUNTS as *const [u32; 4]) };
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if grew(&told, &now) {
        *told = now;
        tracing::warn!("typed accesses the card's instruction could not take, translated in full: {}", line(&now));
    }
}

fn grew(told: &[u32; 4], now: &[u32; 4]) -> bool {
    told.iter().zip(now).any(|(&told, &now)| now != told && now >= told.saturating_mul(2).max(1))
}

fn line(counts: &[u32; 4]) -> String {
    REASONS.iter().zip(counts).map(|(reason, count)| format!("{reason}={count}")).collect::<Vec<_>>().join(" ")
}
