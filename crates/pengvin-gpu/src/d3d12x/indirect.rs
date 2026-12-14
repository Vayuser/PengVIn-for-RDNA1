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
    let base_va = if bounds_on {
        match arg_made.address.checked_add(arg_offset) {
            Some(va) => va,
            None => {
                warn_indirect_outside();
                return;
            }
        }
    } else {
        arg_made.address + arg_offset
    };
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
    list.record_indirect(kind, base_va, stride, max_count, count_va);
}

#[cfg(test)]
mod tests {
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
