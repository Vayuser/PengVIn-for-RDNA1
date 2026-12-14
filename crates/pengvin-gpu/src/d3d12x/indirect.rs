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
    let base_va = arg_made.address + arg_offset;
    let count_va = match resource::made(count_buffer) {
        None => 0,
        Some(c) if c.address != 0 => c.address + count_offset,
        Some(_) => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("ExecuteIndirect with a count buffer that has no memory is not run"));
            return;
        }
    };
    list.record_indirect(kind, base_va, stride, max_count, count_va);
}
