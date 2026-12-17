//! Not `process_vm_readv`: it refuses `VM_PFNMAP | VM_IO` mappings, which the card driver's mappings of title memory are.

pub fn read(at: u64, out: &mut [u8]) -> bool {
    let read = at >= 0x1_0000 && pengvin_linux::fault::read(at as usize, out);
    #[cfg(feature = "diagnostics")]
    if read {
        refused::note(at);
    }
    read
}

#[cfg(feature = "diagnostics")]
mod refused {
    use std::sync::atomic::{AtomicBool, Ordering};

    static SEEN: AtomicBool = AtomicBool::new(false);

    pub(super) fn note(at: u64) {
        if !SEEN.load(Ordering::Relaxed) && !vm_readable(at) && !SEEN.swap(true, Ordering::Relaxed) {
            let started = std::time::Instant::now();
            let (line, flags) = mapping(at);
            tracing::info!(
                at = format_args!("{at:#x}"),
                maps = %line,
                vm_flags = %flags,
                took_ms = started.elapsed().as_secs_f64() * 1e3,
                "title memory: process_vm_readv refuses an address the guarded read reads (once)"
            );
        }
    }

    fn vm_readable(at: u64) -> bool {
        pengvin_linux::sys::read_own(at as usize, &mut [0]).is_ok_and(|read| read == 1)
    }

    fn mapping(at: u64) -> (String, String) {
        let holds = |line: &str| {
            let range = line.split_whitespace().next().unwrap_or("");
            let mut ends = range.split('-').map(|v| u64::from_str_radix(v, 16).ok());
            matches!((ends.next(), ends.next()), (Some(Some(lo)), Some(Some(hi))) if lo <= at && at < hi)
        };
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        let line = maps.lines().find(|l| holds(l)).unwrap_or("(none)").to_owned();
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap_or_default();
        let flags = smaps
            .lines()
            .skip_while(|l| !holds(l))
            .find_map(|l| l.strip_prefix("VmFlags:"))
            .map_or_else(|| "(none)".to_owned(), |f| f.trim().to_owned());
        (line, flags)
    }
}
