use std::ffi::c_void;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64};

use super::sys;
use crate::layout::{BLOCK, BLOCKS_AT, CONTROL, Control, Header, MAGIC, META, REGION, RING, RING_AT, TALLY_AT, THREADS};

pub struct Region {
    base: *mut u8,
    fd: i32,
}

unsafe impl Send for Region {}
unsafe impl Sync for Region {}

impl Region {
    pub fn create() -> Result<Self, String> {
        unsafe {
            let fd = sys::memfd_create(c"pengvin-probes".as_ptr(), sys::MFD_CLOEXEC);
            if fd < 0 {
                return Err(sys::error("memfd_create"));
            }
            if sys::ftruncate(fd, REGION as i64) != 0 {
                let why = sys::error("sizing the probe memory");
                sys::close(fd);
                return Err(why);
            }
            let region = Self::map(fd)?;
            let control = region.base.cast::<Control>();
            (*control).magic = MAGIC;
            (*control).block = BLOCK as u64;
            region.control().recording.store(1, Release);
            Ok(region)
        }
    }

    pub(crate) fn open(fd: i32) -> Result<Self, String> {
        let region = Self::map(fd)?;
        let control = unsafe { &*region.base.cast::<Control>() };
        if control.magic != MAGIC || control.block != BLOCK as u64 {
            return Err("the probe memory handed over is not this build's".to_owned());
        }
        Ok(region)
    }

    fn map(fd: i32) -> Result<Self, String> {
        let flags = sys::MAP_SHARED | sys::MAP_NORESERVE;
        let base = unsafe {
            sys::mmap(std::ptr::null_mut(), REGION, sys::PROT_READ | sys::PROT_WRITE, flags, fd, 0)
        };
        if base == sys::MAP_FAILED {
            return Err(sys::error("mapping the probe memory"));
        }
        Ok(Self { base: base.cast(), fd })
    }

    pub fn fd(&self) -> i32 {
        self.fd
    }

    pub fn control(&self) -> &Control {
        unsafe { &*self.base.cast::<Control>() }
    }

    pub fn block(&self, index: usize) -> *mut u8 {
        assert!(index < THREADS);
        unsafe { self.base.add(BLOCKS_AT + index * BLOCK) }
    }

    pub fn header(&self, index: usize) -> &Header {
        unsafe { &*self.block(index).cast::<Header>() }
    }

    pub fn ring(&self, index: usize, at: u64) -> *const u64 {
        unsafe { self.block(index).add(RING_AT + (at as usize & (RING - 1))).cast() }
    }

    pub fn tally(&self, index: usize, slot: usize) -> (u64, u64) {
        unsafe {
            let at = self.block(index).add(TALLY_AT + slot * 16).cast::<AtomicU64>();
            ((*at).load(Relaxed), (*at.add(1)).load(Relaxed))
        }
    }

    pub fn clear_tallies(&self, index: usize, slots: usize) {
        unsafe { std::ptr::write_bytes(self.block(index).add(TALLY_AT), 0, slots * 16) };
    }

    pub fn meta(&self, from: usize) -> &[u8] {
        let len = (self.control().meta_len.load(Acquire) as usize).min(META);
        unsafe { std::slice::from_raw_parts(self.base.add(CONTROL + from.min(len)), len - from.min(len)) }
    }

    pub(crate) fn meta_at(&self, at: usize) -> *mut u8 {
        unsafe { self.base.add(CONTROL + at) }
    }

    pub fn wait_frame(&self, seen: u32, nanos: u64) -> u32 {
        #[repr(C)]
        struct Timespec {
            seconds: i64,
            nanos: i64,
        }
        let word: &AtomicU32 = &self.control().frame_wake;
        let timeout = Timespec { seconds: (nanos / 1_000_000_000) as i64, nanos: (nanos % 1_000_000_000) as i64 };
        unsafe {
            sys::syscall(sys::SYS_FUTEX, word as *const AtomicU32, sys::FUTEX_WAIT, seen, &timeout as *const Timespec, 0usize, 0u32);
        }
        word.load(Acquire)
    }

    pub(crate) fn wake_frame(&self) {
        let word: &AtomicU32 = &self.control().frame_wake;
        word.fetch_add(1, Release);
        unsafe {
            sys::syscall(sys::SYS_FUTEX, word as *const AtomicU32, sys::FUTEX_WAKE, 1i32, 0usize, 0usize, 0u32);
        }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        unsafe {
            sys::munmap(self.base.cast::<c_void>(), REGION);
        }
    }
}
