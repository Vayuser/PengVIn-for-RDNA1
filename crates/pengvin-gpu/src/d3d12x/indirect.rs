#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::d3d12x::list::CommandList;
use crate::object::This;
use crate::{resource, signature};

pub(crate) const ARG_DRAW: u32 = 0;
pub(crate) const ARG_DRAW_INDEXED: u32 = 1;
pub(crate) const ARG_DISPATCH: u32 = 2;
pub(crate) const ARG_DISPATCH_MESH: u32 = 10;
pub(crate) const ARG_DISPATCH_SINGLE: u32 = 105;
const USE_THREAD_DIMENSIONS: u32 = 0x20;

/// Hard cap on records one indirect execution may issue when [`clamp_enabled`]: a garbage
/// `max_count` (or a count buffer claiming one) must not turn into an unbounded RADV draw.
pub(crate) const BUDGET: u32 = 1 << 27;
/// Plain (uncounted) draws larger than [`PART`] are split into at most [`SPLIT`] calls.
pub(crate) const SPLIT: u32 = 4;
/// Records per split call: the Vulkan `maxDrawIndirectCount` floor every driver guarantees.
pub(crate) const PART: u32 = 65535;

/// Whether `PENGVIN_INDIRECT_CLAMP` leaves indirect clamping/splitting on (the default).
/// `"0"`, `"off"` and `"false"` (case-insensitive) select the legacy passthrough.
pub(crate) fn clamp_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| match std::env::var("PENGVIN_INDIRECT_CLAMP") {
        Ok(v) => {
            let v = v.trim().to_ascii_lowercase();
            !(v == "0" || v == "off" || v == "false")
        }
        Err(_) => true,
    })
}

/// Total bytes spanned by `max` records of `stride` bytes: the `u64` product (two `u32`
/// factors cannot overflow it; the checked form keeps the refusal explicit at call sites,
/// where the follow-up address-space range check is what actually guards garbage counts).
pub(crate) fn checked_record_bytes(stride: u32, max: u32) -> Option<u64> {
    u64::from(stride).checked_mul(u64::from(max))
}

fn clamp_budget_pure(max: u32, enabled: bool) -> u32 {
    if enabled { max.min(BUDGET) } else { max }
}

/// Cap an indirect record count at [`BUDGET`] when clamping is enabled; legit counts pass
/// through untouched. Mesh execution is exempted by the caller, never clamped here.
pub(crate) fn clamp_budget(max: u32) -> u32 {
    clamp_budget_pure(max, clamp_enabled())
}

/// Fill `out` with `(offset, count)` chunks of at most [`PART`] records covering `max`,
/// at most [`SPLIT`] chunks: totals past `SPLIT * PART` are capped there (the caller then
/// issues a bounded set of calls, never an over-range one). Pure math: the caller decides
/// whether clamping is enabled at all. Returns the number of chunks written.
pub(crate) fn split_parts(max: u32, out: &mut [(u32, u32); SPLIT as usize]) -> usize {
    let mut remaining = max.min(SPLIT * PART);
    let mut offset = 0u32;
    let mut n = 0usize;
    while remaining > 0 && n < out.len() {
        let count = remaining.min(PART);
        out[n] = (offset, count);
        offset += count;
        remaining -= count;
        n += 1;
    }
    n
}

thread_local! {
    static SEEN_HERE: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The range `[offset, offset + stride * max_count)` must lie inside its buffer of extent
/// `width`. Checked arithmetic only; alignment stays with the direct/non-direct routing
/// in the list (`can_direct_indirect`), which tolerates unaligned ranges via readback.
fn indirect_extent_ok(offset: u64, stride: u32, max_count: u32, width: u64) -> bool {
    u64::from(stride)
        .checked_mul(u64::from(max_count))
        .and_then(|bytes| offset.checked_add(bytes))
        .is_some_and(|end| end <= width)
}

fn warn_indirect_outside() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| tracing::warn!("ExecuteIndirect with an argument range outside its buffer is not run"));
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_indirect(
    list: &mut CommandList,
    sig: This,
    max_count: u32,
    arg_buffer: This,
    arg_offset: u64,
    count_buffer: This,
    count_offset: u64,
) {
    if max_count == 0 {
        return;
    }
    let Some((stride, arguments)) = signature::layout(sig) else {
        return;
    };
    if !SEEN_HERE.with(|seen| seen.borrow().contains(&(sig as usize))) {
        SEEN_HERE.with(|seen| seen.borrow_mut().push(sig as usize));
        static SEEN: pengvin_probe::Mutex<Vec<usize>> = pengvin_probe::Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&(sig as usize)) {
            seen.push(sig as usize);
            tracing::info!(stride, ?arguments, max_count, counted = !count_buffer.is_null(), "indirect execution (first time for this signature)");
        }
    }
    let kind = match arguments {
        [[ARG_DISPATCH_SINGLE, flags, ..]] if flags & USE_THREAD_DIMENSIONS == 0 => ARG_DISPATCH_SINGLE,
        [[ARG_DISPATCH_SINGLE, ..]] => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("ExecuteIndirect of dispatches counted in threads is not supported: not run"));
            return;
        }
        [[kind @ (ARG_DRAW | ARG_DRAW_INDEXED | ARG_DISPATCH | ARG_DISPATCH_MESH), ..]] => *kind,
        _ => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    kinds = ?arguments.iter().map(|a| a[0]).collect::<Vec<_>>(),
                    "ExecuteIndirect with a signature that changes state is not supported: not run"
                );
            });
            return;
        }
    };
    let Some(arg_made) = resource::made(arg_buffer) else {
        return;
    };
    if arg_made.address == 0 || stride == 0 {
        {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("ExecuteIndirect with an argument buffer that has no memory is not run"));
        }
        return;
    }
    let bounds_on = crate::d3d12x::indirect_bounds();
    if bounds_on && !indirect_extent_ok(arg_offset, stride, max_count, arg_made.desc.width) {
        warn_indirect_outside();
        return;
    }
    let Some(base_va) = arg_made.address.checked_add(arg_offset) else {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!("ExecuteIndirect argument offset overflows the address space: not run")
        });
        return;
    };
    // Refuse (rather than issue into RADV) a span overflow: `stride * max_count` wrapping in
    // u32, or the record range running off the address space, means a garbage count/stride.
    // Gated on clamp_enabled so PENGVIN_INDIRECT_CLAMP=0 is the exact legacy passthrough;
    // the checked base add above stays unconditional (an overflowing offset can never be a
    // legitimate title VA, and wrapping it was never a behavior worth preserving).
    if clamp_enabled() {
        let Some(bytes) = checked_record_bytes(stride, max_count) else {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!("ExecuteIndirect record span overflows the address space: not run")
            });
            return;
        };
        if base_va.checked_add(bytes).is_none() {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!("ExecuteIndirect record range overflows the address space: not run")
            });
            return;
        }
    }
    let count_va = match resource::made(count_buffer) {
        None => 0,
        Some(c) if c.address != 0 => {
            if bounds_on && !indirect_extent_ok(count_offset, 4, 1, c.desc.width) {
                warn_indirect_outside();
                return;
            }
            if bounds_on {
                match c.address.checked_add(count_offset) {
                    Some(va) => va,
                    None => {
                        warn_indirect_outside();
                        return;
                    }
                }
            } else {
                c.address + count_offset
            }
        }
        Some(_) => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("ExecuteIndirect with a count buffer that has no memory is not run"));
            return;
        }
    };
    // Mesh indirect execution stays unclamped (no-go on RDNA1 per blueprint); every other
    // kind is capped at BUDGET. Legit counts at or under BUDGET are unaffected either way.
    let effective_max = if kind == ARG_DISPATCH_MESH { max_count } else { clamp_budget(max_count) };
    list.record_indirect(kind, base_va, stride, effective_max, count_va);
}

#[cfg(test)]
mod tests {
    use super::{
        BUDGET, PART, SPLIT, checked_record_bytes, clamp_budget, clamp_budget_pure, clamp_enabled,
        split_parts,
    };

    #[test]
    fn record_bytes_are_checked() {
        assert_eq!(checked_record_bytes(20, 100), Some(2000));
        assert_eq!(checked_record_bytes(0, u32::MAX), Some(0));
        assert_eq!(checked_record_bytes(20, BUDGET), Some(2_684_354_560));
        assert_eq!(checked_record_bytes(16, 1 << 28), Some(1 << 32));
        assert_eq!(checked_record_bytes(u32::MAX, 2), Some(u64::from(u32::MAX) * 2));
    }

    #[test]
    fn budget_clamp_is_passthrough_unless_enabled() {
        assert_eq!(clamp_budget_pure(100, true), 100);
        assert_eq!(clamp_budget_pure(BUDGET, true), BUDGET);
        assert_eq!(clamp_budget_pure(BUDGET + 1, true), BUDGET);
        assert_eq!(clamp_budget_pure(u32::MAX, true), BUDGET);
        assert_eq!(clamp_budget_pure(u32::MAX, false), u32::MAX);
        // The env-backed entry point agrees with whichever mode this process runs in.
        let expect = if clamp_enabled() { BUDGET } else { u32::MAX };
        assert_eq!(clamp_budget(u32::MAX), expect);
        assert_eq!(clamp_budget(100), 100);
    }

    #[test]
    fn split_covers_at_most_split_times_part() {
        let mut out = [(9u32, 9u32); SPLIT as usize];
        assert_eq!(split_parts(0, &mut out), 0);
        assert_eq!(split_parts(1, &mut out), 1);
        assert_eq!(out[0], (0, 1));
        assert_eq!(split_parts(PART, &mut out), 1);
        assert_eq!(out[0], (0, PART));
        assert_eq!(split_parts(PART + 1, &mut out), 2);
        assert_eq!(out[1], (PART, 1));
        assert_eq!(split_parts(SPLIT * PART, &mut out), SPLIT as usize);
        assert_eq!(out[3], (3 * PART, PART));
        // Past the split budget the total is capped, never widened past SPLIT chunks.
        assert_eq!(split_parts(u32::MAX, &mut out), SPLIT as usize);
        assert_eq!(out[3], (3 * PART, PART));
        let total: u32 = out.iter().take(SPLIT as usize).map(|&(_, c)| c).sum();
        assert_eq!(total, SPLIT * PART);
    }
}

#[cfg(test)]
mod tests_p0p1 {
    use super::indirect_extent_ok;

    #[test]
    fn indirect_extent_accepts_exact_fit_and_rejects_overrun() {
        assert!(indirect_extent_ok(0, 16, 4, 64));
        assert!(!indirect_extent_ok(4, 16, 4, 64));
        assert!(indirect_extent_ok(60, 4, 1, 64));
        assert!(!indirect_extent_ok(61, 4, 1, 64));
    }

    #[test]
    fn indirect_extent_rejects_offset_overflow() {
        assert!(!indirect_extent_ok(u64::MAX - 8, 4, 4, u64::MAX));
    }
}
