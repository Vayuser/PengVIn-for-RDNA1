use std::sync::atomic::{AtomicU32, AtomicU64};

pub const MAGIC: u64 = 0x3242_4f52_5056_5050;
pub const THREADS: usize = 512;
pub const TALLIES: usize = 16384;
pub const RING: usize = 1 << 20;
pub const SLACK: usize = 4096;
pub const HEADER: usize = 4096;
pub const TALLY_AT: usize = HEADER;
pub const RING_AT: usize = HEADER + TALLIES * 16;
pub const BLOCK: usize = RING_AT + RING + SLACK;
pub const CONTROL: usize = 4096;
pub const META: usize = 16 << 20;
pub const BLOCKS_AT: usize = CONTROL + META;
pub const REGION: usize = BLOCKS_AT + THREADS * BLOCK;
pub const ARGS_MOST: usize = 255;

pub const FREE: u32 = 0;
pub const LIVE: u32 = 1;
pub const LEAVING: u32 = 2;

pub const WRITE_AT: usize = 64;
pub const LIMIT_AT: usize = 72;
pub const LOST_AT: usize = 80;
pub const READ_AT: usize = 128;

pub const BEGIN: u8 = 1;
pub const END: u8 = 2;
pub const CALL: u8 = 5;
pub const WAIT: u8 = 6;
pub const FRAME: u8 = 8;
pub const FACT: u8 = 9;

pub const META_BOUNDARY: u32 = 1;
pub const META_IMAGE: u32 = 2;
pub const META_THUNKS: u32 = 3;
pub const META_NAME: u32 = 4;
pub const META_CODE: u32 = 5;

pub const fn word(kind: u8, site: u32, args: usize) -> u64 {
    site as u64 | (kind as u64) << 32 | (args as u64) << 40
}

pub const fn unword(word: u64) -> (u8, u32, usize) {
    ((word >> 32) as u8, word as u32, (word >> 40) as usize & 0xff)
}

#[repr(C)]
pub struct Control {
    pub magic: u64,
    pub block: u64,
    pub recording: AtomicU32,
    pub frame_wake: AtomicU32,
    pub frame: AtomicU64,
    pub meta_len: AtomicU64,
    pub meta_lock: AtomicU32,
    pub slots: AtomicU32,
    pub sites: AtomicU32,
    pub attached: AtomicU32,
    pub anchor: AtomicU64,
    pub span_ticks: AtomicU64,
    pub call_ticks: AtomicU64,
    pub tally_ticks: AtomicU64,
    pub meta_lost: AtomicU64,
    pub claimed: AtomicU32,
    pub unclaimed: AtomicU32,
    pub bare: AtomicU32,
    pub bare_every: AtomicU32,
}

#[repr(C)]
pub struct Header {
    pub state: AtomicU32,
    pub tid: AtomicU32,
    pub generation: AtomicU32,
    pub name_len: AtomicU32,
    pub name: [u8; 48],
    pub write: AtomicU64,
    pub limit: AtomicU64,
    pub lost: AtomicU64,
    pub _writer: [u64; 5],
    pub read: AtomicU64,
}

const _: () = {
    assert!(std::mem::offset_of!(Header, write) == WRITE_AT);
    assert!(std::mem::offset_of!(Header, limit) == LIMIT_AT);
    assert!(std::mem::offset_of!(Header, lost) == LOST_AT);
    assert!(std::mem::offset_of!(Header, read) == READ_AT);
    assert!(std::mem::size_of::<Header>() <= HEADER);
    assert!(std::mem::size_of::<Control>() <= CONTROL);
    assert!(BLOCK.is_multiple_of(4096));
};
