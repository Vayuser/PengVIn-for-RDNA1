//! `dev.slot2_demand`: the title's pool-2 GPU heap only reserved, and backed by the card
//! chunk by chunk (`pengvin_hle::slot2`).

use pengvin_game::hooks::Slot2;
use pengvin_loader::replace::{Call, Entry, ReplaceError, replace_all};

/// The five allocator functions replaced whole, and the heap's and the pipeline cache's calls
/// rewritten: all or none.
fn plan(base: usize, s: &Slot2) -> ([Entry<'static>; 5], [Call<'static>; 2]) {
    use pengvin_hle::slot2;
    let entry = |name, f: pengvin_game::hooks::Function, with: usize| Entry {
        name,
        at: base + f.rva,
        expected: f.entry,
        with,
    };
    let call = |name, c: pengvin_game::hooks::CallSite, with: usize| Call {
        name,
        at: base + c.rva,
        expected: *c.bytes,
        with,
    };
    (
        [
            entry(
                "slot2.alloc_low",
                s.alloc_low,
                slot2::alloc_low as *const () as usize,
            ),
            entry("slot2.free", s.free, slot2::free as *const () as usize),
            entry(
                "slot2.get_size",
                s.get_size,
                slot2::get_size as *const () as usize,
            ),
            entry(
                "slot2.largest_free",
                s.largest_free,
                slot2::largest_free as *const () as usize,
            ),
            entry(
                "slot2.alloc_high",
                s.alloc_high,
                slot2::alloc_high as *const () as usize,
            ),
        ],
        [
            call(
                "slot2.heap_call",
                s.heap_call,
                slot2::reserve_heap as *const () as usize,
            ),
            call(
                "slot2.pipeline_cache_call",
                s.pipeline_cache_call,
                slot2::pipeline_cache_alloc as *const () as usize,
            ),
        ],
    )
}

/// # Safety
/// `base` is the mapped retail image, whose bytes `s` was checked against
/// (`pengvin_game::hooks::for_build`), and no title thread has run yet.
pub unsafe fn place(base: usize, s: &Slot2) -> Result<(), ReplaceError> {
    pengvin_hle::slot2::set_alloc_pool2(base + s.pipeline_cache_call.target());
    let (entries, calls) = plan(base, s);
    // SAFETY: as this function's contract; each stand-in has the signature of what it replaces
    // and lives for the process.
    unsafe { replace_all(&entries, &calls) }?;
    pengvin_hle::slot2::tell_every_5s();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_puts_each_stand_in_at_its_function_in_the_image() {
        use pengvin_game::hooks::{CallSite, Function, Words};
        use pengvin_hle::slot2;
        let f = |rva| Function {
            rva,
            entry: &[0x90; 5],
            rip_relative: &[],
        };
        let site = |rva| CallSite {
            rva,
            bytes: &[0xE8, 0, 0, 0, 0],
        };
        let s = Slot2 {
            alloc_low: f(0x10),
            free: f(0x20),
            get_size: f(0x30),
            largest_free: f(0x40),
            alloc_high: f(0x50),
            vtable: Words {
                rva: 0x100,
                slots: [(0, &[0; 8]); 5],
            },
            heap_call: site(0x60),
            pipeline_cache_call: site(0x70),
        };
        let base = 0x1_4000_0000;
        let (entries, calls) = plan(base, &s);
        let placed: Vec<(usize, usize)> = entries.iter().map(|e| (e.at - base, e.with)).collect();
        let wanted = [
            slot2::alloc_low as *const () as usize,
            slot2::free as *const () as usize,
            slot2::get_size as *const () as usize,
            slot2::largest_free as *const () as usize,
            slot2::alloc_high as *const () as usize,
        ];
        assert_eq!(
            placed,
            [0x10, 0x20, 0x30, 0x40, 0x50]
                .into_iter()
                .zip(wanted)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            (calls[0].at - base, calls[0].with),
            (0x60, slot2::reserve_heap as *const () as usize)
        );
        assert_eq!(
            (calls[1].at - base, calls[1].with),
            (0x70, slot2::pipeline_cache_alloc as *const () as usize)
        );
    }
}
