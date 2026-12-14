use std::sync::atomic::{AtomicUsize, Ordering};

use pengvin_game::hooks::Bvh;
use pengvin_loader::replace::{Call, ReplaceError, replace_all};

static BACKING: AtomicUsize = AtomicUsize::new(0);
static FREE: AtomicUsize = AtomicUsize::new(0);

fn backing_with(size: usize, original: usize, note: impl FnOnce(u64, u64)) -> usize {
    // SAFETY: `original` is the title's allocation function, or a stand-in with its signature.
    let alloc = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize) -> usize>(original) };
    let block = alloc(size);
    note(block as u64, size as u64);
    block
}

fn free_with(block: usize, original: usize, note: impl FnOnce(u64)) -> usize {
    // The note comes first: the title's free has not run when `note` is told.
    note(block as u64);
    // SAFETY: as in [`backing_with`], for the title's free.
    let free = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize) -> usize>(original) };
    free(block)
}

extern "win64" fn backing(size: usize) -> usize {
    backing_with(size, BACKING.load(Ordering::Relaxed), pengvin_gpu::host_rt::note_backing)
}

extern "win64" fn free(block: usize) -> usize {
    free_with(block, FREE.load(Ordering::Relaxed), pengvin_gpu::host_rt::note_free)
}

fn call_sites(bvh: &Bvh) -> [(&'static str, pengvin_game::hooks::CallSite, usize); 3] {
    [
        ("bvh.backing_call", bvh.backing_call, 0),
        ("bvh.free_call", bvh.free_call, 1),
        ("bvh.teardown_call", bvh.teardown_call, 1),
    ]
}

/// # Safety
/// `base` is the mapped retail image, whose bytes `bvh` was checked against
/// (`pengvin_game::hooks::for_build`), and no title thread has run yet.
pub unsafe fn place(base: usize, bvh: &Bvh) -> Result<(), ReplaceError> {
    BACKING.store(base + bvh.backing.rva, Ordering::Relaxed);
    FREE.store(base + bvh.free.rva, Ordering::Relaxed);
    let wrappers = [backing as *const () as usize, free as *const () as usize];
    let calls = call_sites(bvh).map(|(name, site, wrapper)| Call {
        name,
        at: base + site.rva,
        expected: *site.bytes,
        with: wrappers[wrapper],
    });
    // SAFETY: as this function's contract; the wrappers have the signatures of the functions
    // the calls named and live for the process.
    unsafe { replace_all(&[], &calls) }.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    extern "win64" fn alloc(size: usize) -> usize {
        size * 2
    }

    extern "win64" fn release(block: usize) -> usize {
        block + 1
    }

    #[test]
    fn the_teardowns_free_is_rewritten_with_the_others_through_the_free_wrapper() {
        use pengvin_game::hooks::{CallSite, Function};
        let site = |rva| CallSite { rva, bytes: &[0xE8, 0, 0, 0, 0] };
        let function = |rva| Function { rva, entry: &[0xC3], rip_relative: &[] };
        let bvh = Bvh {
            backing_call: site(0x10),
            free_call: site(0x20),
            teardown_call: site(0x30),
            backing: function(0x100),
            free: function(0x200),
        };
        let sites = call_sites(&bvh);
        let names: Vec<_> = sites.iter().map(|s| s.0).collect();
        assert_eq!(names, ["bvh.backing_call", "bvh.free_call", "bvh.teardown_call"]);
        assert_eq!(sites.map(|s| s.1.rva), [0x10, 0x20, 0x30]);
        assert_eq!(sites[2].2, sites[1].2, "the teardown's give-back runs the free wrapper");
        assert_ne!(sites[0].2, sites[1].2);
    }

    #[test]
    fn the_backing_wrapper_returns_what_the_title_gave_and_tells_it() {
        let told = Cell::new(None);
        let block = backing_with(0x1000, alloc as *const () as usize, |va, len| told.set(Some((va, len))));
        assert_eq!(block, 0x2000);
        assert_eq!(told.get(), Some((0x2000, 0x1000)), "the block and the size asked for");
    }

    #[test]
    fn the_free_wrapper_tells_before_the_title_frees_and_leaves_its_result() {
        let told = Cell::new(None);
        let left = free_with(0x4000, release as *const () as usize, |va| told.set(Some(va)));
        assert_eq!(told.get(), Some(0x4000));
        assert_eq!(left, 0x4001);
        FREED.with(|f| f.set(false));
        let before = Cell::new(None);
        free_with(0x1, release_marking as *const () as usize, |_| before.set(Some(FREED.with(Cell::get))));
        assert_eq!(before.get(), Some(false), "told before the title's free ran");
        assert!(FREED.with(Cell::get), "and the title's free ran after");
    }

    thread_local! {
        static FREED: Cell<bool> = const { Cell::new(false) };
    }

    extern "win64" fn release_marking(block: usize) -> usize {
        FREED.with(|f| f.set(true));
        block + 1
    }

    #[test]
    fn the_wrappers_of_the_calls_pass_the_title_its_arguments() {
        BACKING.store(alloc as *const () as usize, Ordering::Relaxed);
        FREE.store(release as *const () as usize, Ordering::Relaxed);
        let call = backing as *const () as usize;
        // SAFETY: ours, with the title function's signature.
        let block = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize) -> usize>(call) }(0x800);
        assert_eq!(block, 0x1000);
        let call = free as *const () as usize;
        // SAFETY: as above.
        let left = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize) -> usize>(call) }(0x10);
        assert_eq!(left, 0x11);
    }
}
