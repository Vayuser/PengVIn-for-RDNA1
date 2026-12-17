
use std::collections::BTreeSet;
use pengvin_probe::Mutex;

use pengvin_linux::mem::dirty::{self, Faults, Refusal};

use super::{Watch, Written};

static FEED_WATCHED: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    Listed,
    Title,
    Refused,
}

#[derive(Debug, Default)]
pub struct Dirty {
    watched: BTreeSet<usize>,
}

impl Dirty {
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
    fn written(&mut self, at: u64, end: u64) -> Written {
        let (mut from, end) = (at as usize, end as usize);
        let mut pages = Vec::new();
        while from < end {
            let Some(held) = pengvin_linux::mem::reservation(from) else {
                return Written::All;
            };
            let (base, stop) = (held.range.start, held.range.end.min(end));
            let title = pengvin_win32::watch::title_watches(base);
            let seen = self.seen(base, title, || dirty::watch(base, Faults::Afforded).is_ok());
            if seen != Seen::Listed {
                return Written::All;
            }
            match dirty::written(from, stop - from, true, usize::MAX) {
                Ok(found) => pages.extend(found.pages.into_iter().map(|page| page as u64)),
                Err(why) => {
                    if why == Refusal::NotWatched {
                        self.lost(base);
                    }
                    return Written::All;
                }
            }
            from = stop;
        }
        Written::Pages(pages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reservation_the_title_watches_itself_is_never_reset_by_the_feed() {
        let mut dirty = Dirty::default();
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
        let mut dirty = Dirty::default();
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
        let mut dirty = Dirty::default();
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
        let mut dirty = Dirty::default();
        assert_eq!(dirty.written(0x1000, 0x3000), Written::All);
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
    fn a_plain_reservation_is_watched_when_first_asked_and_lists_exactly_the_pages_written() {
        let at = reserve(0);
        let (from, to) = (at as u64, (at + BYTES) as u64);
        let mut dirty = Dirty::default();
        let every: Vec<u64> = (from..to).step_by(PAGE).collect();
        assert_eq!(
            dirty.written(from, to),
            Written::Pages(every),
            "pages committed before the watch read as written"
        );
        assert_eq!(dirty.written(from, to), Written::Pages(Vec::new()));
        write(at, &[5, 3 * PAGE + 7, BYTES - 1]);
        let expected = [at, at + 3 * PAGE, at + BYTES - PAGE].map(|page| page as u64);
        assert_eq!(dirty.written(from, to), Written::Pages(expected.to_vec()));
        assert_eq!(dirty.written(from, to), Written::Pages(Vec::new()));
        unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
    }

    #[test]
    fn a_reservation_with_the_titles_own_write_watch_counts_as_written_and_keeps_its_listing() {
        let at = reserve(mem::MEM_WRITE_WATCH);
        let (from, to) = (at as u64, (at + BYTES) as u64);
        assert_eq!(
            unsafe { mem::ResetWriteWatch(at as *const c_void, BYTES) },
            0
        );
        write(at, &[PAGE + 1]);
        let mut dirty = Dirty::default();
        assert_eq!(dirty.written(from, to), Written::All);
        assert_eq!(dirty.written(from, to), Written::All);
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
    fn mixed_plain_and_title_watched_reservations_keep_the_titles_listing() {
        let plain = reserve(0);
        let title = reserve(mem::MEM_WRITE_WATCH);
        let mut dirty = Dirty::default();
        dirty.written(plain as u64, (plain + BYTES) as u64);
        assert_eq!(
            dirty.written(plain as u64, (plain + BYTES) as u64),
            Written::Pages(Vec::new())
        );
        assert_eq!(
            unsafe { mem::ResetWriteWatch(title as *const c_void, BYTES) },
            0
        );
        write(title, &[PAGE + 1]);
        let from = plain.min(title) as u64;
        let end = (plain.max(title) + BYTES) as u64;
        assert_eq!(dirty.written(from, end), Written::All);
        let found = dirty::written(title, BYTES, false, usize::MAX).unwrap();
        assert!(found.pages.contains(&(title + PAGE)));
        unsafe {
            mem::VirtualFree(plain as *mut c_void, 0, mem::MEM_RELEASE);
            mem::VirtualFree(title as *mut c_void, 0, mem::MEM_RELEASE);
        }
    }
}
