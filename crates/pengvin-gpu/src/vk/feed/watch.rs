
use std::collections::BTreeSet;
use pengvin_probe::Mutex;

use pengvin_linux::mem::dirty::{self, Faults, Refusal};

use super::{Watch, WatchRun, Written};

static FEED_WATCHED: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    Listed,
    Title,
    Refused,
}

#[derive(Debug)]
pub struct Dirty {
    faults: Faults,
    watched: BTreeSet<usize>,
}

impl Dirty {
    pub fn new(faults: Faults) -> Dirty {
        Dirty {
            faults,
            watched: BTreeSet::new(),
        }
    }

    fn seen(&mut self, base: usize, title_watches: bool, watch: impl FnOnce() -> bool) -> Seen {
        if title_watches {
            return Seen::Title;
        }
        if !self.watched.contains(&base) {
            if !watch() {
                return Seen::Refused;
            }
            self.watched.insert(base);
            FEED_WATCHED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(base);
        }
        Seen::Listed
    }

    fn lost(&mut self, base: usize) {
        self.watched.remove(&base);
        FEED_WATCHED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&base);
    }
}

impl Drop for Dirty {
    fn drop(&mut self) {
        if self.watched.is_empty() {
            return;
        }
        let mut global = FEED_WATCHED.lock().unwrap_or_else(|e| e.into_inner());
        for base in &self.watched {
            global.remove(base);
        }
    }
}

impl Watch for Dirty {
    fn written(&mut self, run: &mut WatchRun) -> Written {
        let (mut from, end) = (run.at as usize, run.end as usize);
        let watches = dirty::watches();
        if run.listed == Some(watches)
            && !dirty::maybe_written(from, end - from)
            && watches == dirty::watches()
        {
            return Written::Pages(Vec::new());
        }
        run.listed = None;
        let mut pages = Vec::new();
        while from < end {
            let Some(held) = pengvin_linux::mem::reservation(from) else {
                return Written::All;
            };
            let (base, stop) = (held.range.start, held.range.end.min(end));
            let title = pengvin_win32::watch::title_watches(base);
            let faults = self.faults;
            let seen = self.seen(base, title, || dirty::watch(base, faults).is_ok());
            if seen != Seen::Listed {
                return Written::All;
            }
            match dirty::written(from, stop - from, true, usize::MAX) {
                Ok(found) => {
                    pages.extend(found.pages.into_iter().map(|page| page as u64));
                }
                Err(why) => {
                    if why == Refusal::NotWatched {
                        self.lost(base);
                    }
                    return Written::All;
                }
            }
            from = stop;
        }
        if self.faults == Faults::Every && watches == dirty::watches() {
            run.listed = Some(watches);
        }
        Written::Pages(pages)
    }
}

#[cfg(test)]
pub(crate) fn serial_watch_tests() -> pengvin_probe::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reservation_the_title_watches_itself_is_never_reset_by_the_feed() {
        let mut dirty = Dirty::new(Faults::Afforded);
        let asked = std::cell::Cell::new(false);
        let watch = || {
            asked.set(true);
            true
        };
        assert_eq!(dirty.seen(0x1000_0000, true, watch), Seen::Title);
        assert!(!asked.get(), "the feed does not watch it");
        assert!(dirty.watched.is_empty());
    }

    #[test]
    fn a_reservation_is_watched_once_and_listed_after() {
        let mut dirty = Dirty::new(Faults::Afforded);
        let watches = std::cell::Cell::new(0);
        let watch = || {
            watches.set(watches.get() + 1);
            true
        };
        assert_eq!(dirty.seen(0x1000_0000, false, watch), Seen::Listed);
        assert_eq!(dirty.seen(0x1000_0000, false, watch), Seen::Listed);
        assert_eq!(watches.get(), 1);
        dirty.lost(0x1000_0000);
        assert_eq!(dirty.seen(0x1000_0000, false, watch), Seen::Listed);
        assert_eq!(watches.get(), 2);
    }

    #[test]
    fn a_refused_watch_is_retried_and_can_recover() {
        let mut dirty = Dirty::new(Faults::Afforded);
        let watches = std::cell::Cell::new(0);
        let refuse = || {
            watches.set(watches.get() + 1);
            false
        };
        assert_eq!(dirty.seen(0x2000_0000, false, refuse), Seen::Refused);
        assert_eq!(dirty.seen(0x2000_0000, false, refuse), Seen::Refused);
        assert_eq!(watches.get(), 2);
        assert_eq!(dirty.seen(0x2000_0000, false, || true), Seen::Listed);
    }

    #[test]
    fn addresses_in_no_reservation_count_as_written() {
        let mut dirty = Dirty::new(Faults::Afforded);
        assert_eq!(dirty.written(&mut WatchRun::new(0x1000, 0x3000)), Written::All);
    }

    use std::ffi::c_void;
    use pengvin_linux::mem::PAGE;
    use pengvin_win32::winmem as mem;

    const BYTES: usize = 4 << 20;

    fn reserve(kind: mem::VIRTUAL_ALLOCATION_TYPE) -> usize {
        use mem::GetCurrentProcess;
        let mut requirements = mem::MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: crate::um::SPACE.0 as *mut c_void,
            HighestEndingAddress: (0xE000_0000usize - 1) as *mut c_void,
            Alignment: crate::um::CELL,
        };
        let mut parameter = mem::MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = mem::MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        let kind = mem::MEM_RESERVE | mem::MEM_COMMIT | kind;
        let null = std::ptr::null_mut();
        let made = unsafe {
            let process = GetCurrentProcess();
            mem::VirtualAlloc2(
                process,
                null,
                BYTES,
                kind,
                mem::PAGE_READWRITE,
                &mut parameter,
                1,
            )
        };
        assert!(!made.is_null(), "{}", std::io::Error::last_os_error());
        made as usize
    }

    fn write(at: usize, offsets: &[usize]) {
        for &offset in offsets {
            unsafe { std::ptr::write_volatile((at + offset) as *mut u8, 7) };
        }
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn a_plain_reservation_is_watched_when_first_asked_and_lists_exactly_the_pages_written() {
        let _serial = serial_watch_tests();
        let at = reserve(0);
        let mut run = WatchRun::new(at as u64, (at + BYTES) as u64);
        let mut dirty = Dirty::new(Faults::Afforded);
        let every: Vec<u64> = (run.at..run.end).step_by(PAGE).collect();
        assert_eq!(
            dirty.written(&mut run),
            Written::Pages(every),
            "pages committed before the watch read as written"
        );
        assert_eq!(dirty.written(&mut run), Written::Pages(Vec::new()));
        write(at, &[5, 3 * PAGE + 7, BYTES - 1]);
        let expected = [at, at + 3 * PAGE, at + BYTES - PAGE].map(|page| page as u64);
        assert_eq!(dirty.written(&mut run), Written::Pages(expected.to_vec()));
        assert_eq!(dirty.written(&mut run), Written::Pages(Vec::new()));
        unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
    fn an_every_watch_lists_the_pages_written_after_a_reset() {
        let _serial = serial_watch_tests();
        let at = reserve(0);
        let mut run = WatchRun::new(at as u64, (at + BYTES) as u64);
        let mut dirty = Dirty::new(Faults::Every);
        let every: Vec<u64> = (run.at..run.end).step_by(PAGE).collect();
        assert_eq!(
            dirty.written(&mut run),
            Written::Pages(every),
            "pages committed before the watch read as written"
        );
        assert_eq!(dirty.written(&mut run), Written::Pages(Vec::new()));
        write(at, &[5, 3 * PAGE + 7, BYTES - 1]);
        let expected = [at, at + 3 * PAGE, at + BYTES - PAGE].map(|page| page as u64);
        assert_eq!(dirty.written(&mut run), Written::Pages(expected.to_vec()));
        assert_eq!(dirty.written(&mut run), Written::Pages(Vec::new()));
        unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
    fn a_run_stays_cached_only_while_both_reservations_can_be_listed() {
        use pengvin_linux::mem::{self, Access, Owner, Place};

        let _serial = serial_watch_tests();
        let at = mem::reserve(Place::Anywhere, 2 * PAGE, PAGE, Owner::Title).unwrap();
        let second = at + PAGE;
        mem::transact(|table| table.split(at..second)).unwrap();
        for page in [at, second] {
            mem::commit(page, PAGE, Access::ReadWrite).unwrap();
        }
        let mut run = WatchRun::new(at as u64, (second + PAGE) as u64);
        let mut dirty = Dirty::new(Faults::Every);
        assert_eq!(dirty.written(&mut run), Written::Pages(vec![at as u64, second as u64]));
        assert_eq!(dirty.written(&mut run), Written::Pages(Vec::new()));
        assert!(run.listed.is_some());

        mem::release(second).unwrap();
        assert_eq!(dirty.written(&mut run), Written::All);
        assert!(run.listed.is_none());
        mem::release(at).unwrap();
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
    fn coalescing_a_placeholder_invalidates_the_feeds_cached_clean_range() {
        let _serial = serial_watch_tests();
        let granularity = mem::GRANULARITY;
        let process = unsafe { mem::GetCurrentProcess() };
        let alloc = |at, len, kind, access| unsafe {
            mem::VirtualAlloc2(process, at, len, kind, access, std::ptr::null_mut(), 0)
        };
        let free = |at, len, kind| unsafe { mem::VirtualFree(at, len, kind) };
        let null = std::ptr::null_mut();
        let base = alloc(
            null,
            2 * granularity,
            mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER,
            mem::PAGE_NOACCESS,
        );
        assert!(!base.is_null());
        let second = (base as usize + granularity) as *mut c_void;
        let preserve = mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER;
        let replace = mem::MEM_RESERVE | mem::MEM_REPLACE_PLACEHOLDER | mem::MEM_COMMIT;
        assert_ne!(free(second, granularity, preserve), 0);
        assert_eq!(
            alloc(second, granularity, replace, mem::PAGE_READWRITE),
            second
        );

        let from = second as u64;
        let end = from + granularity as u64;
        let mut run = WatchRun::new(from, end);
        let all: Vec<_> = (from..end).step_by(PAGE).collect();
        let mut dirty = Dirty::new(Faults::Every);
        assert_eq!(dirty.written(&mut run), Written::Pages(all.clone()));
        assert_eq!(dirty.written(&mut run), Written::Pages(Vec::new()));
        assert!(run.listed.is_some());

        assert_ne!(free(second, granularity, preserve), 0);
        let coalesce = mem::MEM_RELEASE | mem::MEM_COALESCE_PLACEHOLDERS;
        assert_ne!(free(base, 2 * granularity, coalesce), 0);
        assert_eq!(
            alloc(base, 2 * granularity, replace, mem::PAGE_READWRITE),
            base
        );
        write(second as usize, &[0]);

        assert_eq!(dirty.written(&mut run), Written::Pages(all));
        assert_ne!(free(base, 0, mem::MEM_RELEASE), 0);
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn a_reservation_with_the_titles_own_write_watch_counts_as_written_and_keeps_its_listing() {
        let _serial = serial_watch_tests();
        let at = reserve(mem::MEM_WRITE_WATCH);
        let mut run = WatchRun::new(at as u64, (at + BYTES) as u64);
        assert_eq!(
            unsafe { mem::ResetWriteWatch(at as *const c_void, BYTES) },
            0
        );
        write(at, &[PAGE + 1]);
        let mut dirty = Dirty::new(Faults::Afforded);
        assert_eq!(dirty.written(&mut run), Written::All);
        assert_eq!(dirty.written(&mut run), Written::All);
        let mut pages = vec![std::ptr::null_mut(); BYTES / PAGE];
        let (mut count, mut granularity) = (pages.len(), 0u32);
        let listed = unsafe {
            let pages = pages.as_mut_ptr();
            mem::GetWriteWatch(
                0,
                at as *const c_void,
                BYTES,
                pages,
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(listed, 0);
        assert_eq!(pages[..count], [(at + PAGE) as *mut c_void]);
        unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
    }
    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn mixed_plain_and_title_watched_reservations_keep_the_titles_listing() {
        let _serial = serial_watch_tests();
        let plain = reserve(0);
        let title = reserve(mem::MEM_WRITE_WATCH);
        let mut dirty = Dirty::new(Faults::Afforded);
        let mut run = WatchRun::new(plain as u64, (plain + BYTES) as u64);
        dirty.written(&mut run);
        assert_eq!(
            dirty.written(&mut run),
            Written::Pages(Vec::new())
        );
        assert_eq!(
            unsafe { mem::ResetWriteWatch(title as *const c_void, BYTES) },
            0
        );
        write(title, &[PAGE + 1]);
        let from = plain.min(title) as u64;
        let end = (plain.max(title) + BYTES) as u64;
        assert_eq!(dirty.written(&mut WatchRun::new(from, end)), Written::All);
        let found = dirty::written(title, BYTES, false, usize::MAX).unwrap();
        assert!(found.pages.contains(&(title + PAGE)));
        unsafe {
            mem::VirtualFree(plain as *mut c_void, 0, mem::MEM_RELEASE);
            mem::VirtualFree(title as *mut c_void, 0, mem::MEM_RELEASE);
        }
    }
}
