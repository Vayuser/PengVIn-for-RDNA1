pub mod lighting;

pub const BUILT: usize = 5;

pub const BUILT_CONTEXT_IDS: usize = 12;
pub const CONTEXT_IDS: usize = 24;

pub const ASYNC_SLOT_BASE: u8 = 5;
pub const BUILT_ASYNC_SLOTS: usize = 6;
pub const ASYNC_SLOTS: usize = 10;
pub(crate) const EXPANDED_FENCE_RANGE: [u8; 6] = [0x8D, 0x48, 0xF1, 0x83, 0xF9, 0xF5];

pub const BUILT_ASYNC_FENCE_SLOTS: usize = 11;
pub const ASYNC_FENCE_SLOTS: usize = 16;

const ASYNC_RING_STRIDE: usize = 0x210;
const ASYNC_RING_SENTINEL: u64 = 0xFF00_0000_0000_0000;

const RETAIL_1_0_2_1_BLAKE3: &str =
    "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AsyncCompute {
    #[default]
    Keep,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    Slot,
    Worker,
    Thread,
    Rank,
    ContextId,
    AsyncSlot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fill {
    Zero,
    Ones,
    Copy,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Table {
    pub rva: usize,
    pub len: usize,
    pub stride: usize,
    pub rows: &'static [usize],
    pub by: By,
    pub fill: Fill,
    pub sites: u32,
    pub extra: &'static [u32],
    pub fields: &'static [(u32, i32)],
    pub fix: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Site {
    pub rva: usize,
    pub old: &'static [u8],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CallSite {
    pub rva: usize,
    pub bytes: [u8; 5],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    Call,
    Copy,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Built {
    pub call: CallSite,
    pub stride: usize,
    pub by: By,
    pub act: Act,
    pub rows: &'static [isize],
    pub into: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SlotViewports {
    pub table: usize,
    pub create: usize,
    pub refresh: usize,
    pub allocate: usize,
    pub size: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AsyncQueue {
    pub alloc: Site,
    pub free: Site,
    pub size: usize,
    pub construct: CallSite,
    pub events_at: usize,
    pub event_create: usize,
    pub rings_at: usize,
    pub ring_count_at: usize,
    pub allocate: usize,
    pub release: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ContextIds {
    pub init: Site,
    pub alloc: Site,
    pub release: Site,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AsyncSlots {
    pub init: Site,
    pub alloc: Site,
    pub free: Site,
    pub fence_ranges: [Site; 2],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TrackRecord {
    pub alloc_scale: Site,
    pub alloc_base_a: Site,
    pub alloc_base_b: Site,
    pub shift_sites: [Site; 6],
    pub epoch_sites: [Site; 6],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Particles {
    pub alloc: Site,
    pub free: Site,
    pub size: usize,
    pub constructor: usize,
    pub arrays: [(usize, usize, u8); 3],
    pub uses: &'static [(usize, usize)],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Subrender {
    pub tables: &'static [Table],
    pub wait_semaphores: usize,
    pub semaphore_create: usize,
    pub replay: &'static [(usize, u32)],
    pub dirty_words: usize,
    pub run_phases: usize,
    pub count: Site,
    pub worker_affinity: Site,
    pub index_store: Site,
    pub tag_index: Site,
    pub rank_bounds: [Site; 3],
    pub async_compute: Site,
    pub async_queue: AsyncQueue,
    pub context_slots: Site,
    pub context_ids: ContextIds,
    pub async_slots: AsyncSlots,
    pub track_record: TrackRecord,
    pub track_slots: [Site; 6],
    pub shadow_views: [Site; 2],
    pub track_made: CallSite,
    pub built: &'static [Built],
    pub slot_viewports: SlotViewports,
    pub grown: &'static [(Site, u32)],
    pub reset: (usize, usize),
    pub particles: Particles,
    pub flag_at: usize,
    pub index_at: usize,
    pub added: &'static [u8],
}

include!("recording_threads_table.rs");

pub(crate) const SUBRENDER_1_0_2_1: Subrender = Subrender {
    tables: TABLES,
    wait_semaphores: SEMAPHORE_TABLE,
    semaphore_create: 0x166_2430,
    replay: REPLAY,
    dirty_words: DIRTY_TABLE,
    run_phases: 0x43C_38A0,
    count: Site {
        rva: 0x43C_38DC,
        old: &[0xC7, 0x05, 0x7A, 0x9D, 0x87, 0x05, 0x05, 0x00, 0x00, 0x00],
    },
    worker_affinity: Site {
        rva: 0x43C_3977,
        old: &[0xC7, 0x44, 0x24, 0x20, 0x00, 0x1F, 0x00, 0x00],
    },
    index_store: Site {
        rva: 0x43C_41DB,
        old: &[0xC6, 0x80, 0x10, 0x11, 0x00, 0x00, 0x01],
    },
    tag_index: Site {
        rva: 0x3_7A5D,
        old: &[0x44, 0x0F, 0xB6, 0x90, 0x94, 0x12, 0x00, 0x00],
    },
    rank_bounds: [
        Site {
            rva: 0x55C_C060,
            old: &[0x41, 0x83, 0xF9, 0x04],
        },
        Site {
            rva: 0x55C_C066,
            old: &[0x41, 0x83, 0xFA, 0x04],
        },
        Site {
            rva: 0x4DE_B657,
            old: &[0x48, 0x83, 0xF8, 0x04],
        },
    ],
    async_compute: Site {
        rva: 0x19F_4F78,
        old: &[0xC6, 0x05, 0xDA, 0xE9, 0xF4, 0x08, 0x01],
    },
    context_slots: Site {
        rva: 0x247_0CE4,
        old: &[0xC6, 0x05, 0x91, 0xCE, 0x16, 0x05, 0x1F],
    },
    context_ids: ContextIds {
        init: Site {
            rva: 0x247_116E,
            old: &[0x66, 0xC7, 0x05, 0x41, 0x6D, 0x17, 0x05, 0xFF, 0x0F],
        },
        alloc: Site {
            rva: 0x5EB_21B0,
            old: &[
                0x66, 0x8B, 0x15, 0x01, 0x5D, 0x73, 0x01, 0xC4, 0xE2, 0x38, 0xF3, 0xDA, 0x41, 0x89,
            ],
        },
        release: Site {
            rva: 0x247_51C0,
            old: &[
                0x8A, 0x81, 0x90, 0x21, 0x01, 0x00, 0xBA, 0x01, 0x00, 0x00, 0x00, 0xC4, 0xE2, 0x79,
            ],
        },
    },
    async_slots: AsyncSlots {
        init: Site {
            rva: 0x247_1140,
            old: &[0xC6, 0x05, 0xCE, 0x6A, 0x17, 0x05, 0x3F],
        },
        alloc: Site {
            rva: 0x1C2_B7B1,
            old: &[
                0x8A, 0x0D, 0x5E, 0xC4, 0x9B, 0x05, 0x89, 0xCA, 0x41, 0x89, 0xC8, 0x89, 0xC8, 0xF6,
                0xDA, 0x20, 0xCA, 0x41, 0x28, 0xD0, 0xF0, 0x44, 0x0F, 0xB0, 0x05, 0x47, 0xC4, 0x9B,
                0x05, 0x38, 0xC1, 0x89, 0xC1, 0x75, 0xE3, 0x48, 0x85, 0xF6, 0x0F, 0xB6, 0xC2, 0xB2,
                0x0C, 0x48, 0x8D, 0x8E, 0x00, 0x23, 0x01, 0x00, 0x0F, 0x94, 0xC3, 0xF3, 0x0F, 0xBD,
                0xC0, 0x83, 0xC0, 0xE8, 0x28, 0xC2,
            ],
        },
        free: Site {
            rva: 0x247_53BE,
            old: &[
                0x8A, 0x86, 0x00, 0x23, 0x01, 0x00, 0x04, 0xFB, 0xC4, 0xE2, 0x79, 0xF7, 0xC2, 0xF0,
                0x08, 0x05, 0x43, 0x28, 0x17, 0x05,
            ],
        },
        fence_ranges: [
            Site {
                rva: 0x4DA_D00A,
                old: &[0x8D, 0x48, 0xF5, 0x83, 0xF9, 0xF9],
            },
            Site {
                rva: 0x4FB_0A5D,
                old: &[0x8D, 0x48, 0xF5, 0x83, 0xF9, 0xF9],
            },
        ],
    },
    track_record: TrackRecord {
        alloc_scale: Site {
            rva: 0x48_D845,
            old: &[0x8D, 0x04, 0xBD, 0x00, 0x00, 0x00, 0x00],
        },
        alloc_base_a: Site {
            rva: 0x48_D84F,
            old: &[0x48, 0x8D, 0x14, 0xC5, 0x84, 0x00, 0x00, 0x00],
        },
        alloc_base_b: Site {
            rva: 0x48_D857,
            old: &[0x48, 0x8D, 0x04, 0xC5, 0x87, 0x00, 0x00, 0x00],
        },
        shift_sites: [
            Site {
                rva: 0x48_D9BB,
                old: &[0xC1, 0xE2, 0x05],
            },
            Site {
                rva: 0x16_4EA7,
                old: &[0xC1, 0xE2, 0x05],
            },
            Site {
                rva: 0x193_E0A9,
                old: &[0xC1, 0xE1, 0x05],
            },
            Site {
                rva: 0x193_E0DE,
                old: &[0xC1, 0xE1, 0x05],
            },
            Site {
                rva: 0x50A_62BE,
                old: &[0xC1, 0xE1, 0x05],
            },
            Site {
                rva: 0x50A_646C,
                old: &[0xC1, 0xE1, 0x05],
            },
        ],
        epoch_sites: [
            Site {
                rva: 0x4DB_D748,
                old: &[0x41, 0x8B, 0x5C, 0xAD, 0x50],
            },
            Site {
                rva: 0x4DB_D7F2,
                old: &[0x41, 0x89, 0x74, 0xAD, 0x50],
            },
            Site {
                rva: 0x4DB_E4EA,
                old: &[0x47, 0x8B, 0x6C, 0xBE, 0x50],
            },
            Site {
                rva: 0x4DB_E584,
                old: &[0x43, 0x89, 0x6C, 0xBE, 0x50],
            },
            Site {
                rva: 0x153_31EE,
                old: &[0x41, 0x89, 0x54, 0x82, 0x50],
            },
            Site {
                rva: 0x153_3215,
                old: &[0x41, 0x89, 0x54, 0x80, 0x50],
            },
        ],
    },
    track_slots: [
        Site {
            rva: 0x4DB_D74D,
            old: &[0x4D, 0x8B, 0x64, 0xFD, 0x00],
        },
        Site {
            rva: 0x4DB_D7E0,
            old: &[0x4D, 0x89, 0x64, 0xFD, 0x00],
        },
        Site {
            rva: 0x4DB_D7E9,
            old: &[0x49, 0xC7, 0x44, 0xFD, 0x28, 0x00, 0x00, 0x00, 0x00],
        },
        Site {
            rva: 0x4DB_E4EF,
            old: &[0x4B, 0x8B, 0x5C, 0xE6, 0x28],
        },
        Site {
            rva: 0x4DB_E572,
            old: &[0x4B, 0x89, 0x5C, 0xE6, 0x28],
        },
        Site {
            rva: 0x4DB_E57C,
            old: &[0x4B, 0xC7, 0x04, 0xE6, 0x00, 0x00, 0x00, 0x00],
        },
    ],
    shadow_views: [
        Site {
            rva: 0x106_4B45,
            old: &[0x48, 0x8B, 0x04, 0x10, 0x4C, 0x8B, 0x24, 0xC8],
        },
        Site {
            rva: 0x106_5347,
            old: &[0x48, 0x8B, 0x04, 0x10, 0x4C, 0x8B, 0x3C, 0xC8],
        },
    ],
    track_made: CallSite {
        rva: 0x48_D881,
        bytes: [0xE8, 0xFA, 0x2C, 0xAB, 0x05],
    },
    async_queue: AsyncQueue {
        alloc: Site {
            rva: 0x247_89AC,
            old: &[0xB9, 0x60, 0x08, 0x00, 0x00],
        },
        free: Site {
            rva: 0x248_B607,
            old: &[0xBA, 0x60, 0x08, 0x00, 0x00],
        },
        size: 0x860,
        construct: CallSite {
            rva: 0x247_89C8,
            bytes: [0xE8, 0xA3, 0x1C, 0x00, 0x00],
        },
        events_at: 0x830,
        event_create: 0x19E_CD00,
        rings_at: 0x18,
        ring_count_at: 0x24,
        allocate: 0x4F9_7130,
        release: 0x4D9_C130,
    },
    built: &[
        Built {
            call: CallSite {
                rva: 0x325_219D,
                bytes: [0xE8, 0xFE, 0xF5, 0xF7, 0x01],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x32B_2E09,
                bytes: [0xE8, 0x92, 0xE9, 0xF1, 0x01],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x32B_439B,
                bytes: [0xE8, 0x00, 0xD4, 0xF1, 0x01],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x106_5E98,
                bytes: [0xE8, 0x03, 0xB9, 0x16, 0x04],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x354_C846,
                bytes: [0xE8, 0x55, 0x4F, 0xC8, 0x01],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x106_5707,
                bytes: [0xE8, 0x54, 0xAE, 0xED, 0x04],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x1D_C3DE,
                bytes: [0xE8, 0x5D, 0x57, 0xFF, 0x04],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x5D4_48D7,
                bytes: [0xE8, 0xC4, 0xCE, 0x48, 0xFF],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x32B_5CB1,
                bytes: [0xE8, 0xEA, 0xBA, 0xF1, 0x01],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x1D1_8650,
                bytes: [0xE8, 0x0B, 0x7F, 0x22, 0x04],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x5C0_C668,
                bytes: [0xE8, 0x33, 0x51, 0x5C, 0xFF],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x5C0_C6A4,
                bytes: [0xE8, 0xF7, 0x50, 0x5C, 0xFF],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x5C0_C6E0,
                bytes: [0xE8, 0xBB, 0x50, 0x5C, 0xFF],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x200_EC63,
                bytes: [0xE8, 0xE8, 0x6B, 0x34, 0x03],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x557_74CC,
                bytes: [0xE8, 0x7F, 0xE3, 0xDD, 0xFF],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0xCD_FE4D,
                bytes: [0xE8, 0x0E, 0x07, 0x26, 0x05],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x65_4996,
                bytes: [0xE8, 0xA5, 0xD1, 0xB7, 0x04],
            },
            stride: 0x730,
            by: By::Worker,
            act: Act::Copy,
            rows: &[-0x23F0, 0, 0x23F0],
            into: None,
        },
        Built {
            call: CallSite {
                rva: 0x247_92E5,
                bytes: [0xE8, 0x76, 0x4B, 0xBF, 0xFD],
            },
            stride: 8,
            by: By::Slot,
            act: Act::Call,
            rows: &[0],
            into: Some(STAGING_TABLE),
        },
    ],
    slot_viewports: SlotViewports {
        table: VIEWPORT_POINTERS_TABLE,
        create: 0x580_45B0,
        refresh: 0x249_3310,
        allocate: 0x4F9_7130,
        size: 0x730,
    },
    grown: &[
        (
            Site {
                rva: 0x1D8_86E7,
                old: &[0xB9, 0x90, 0x2B, 0x00, 0x00],
            },
            0xC260,
        ),
        (
            Site {
                rva: 0x32B_0B04,
                old: &[0xBA, 0x90, 0x2B, 0x00, 0x00],
            },
            0xC260,
        ),
        (
            Site {
                rva: 0x1D8_8669,
                old: &[0xB9, 0xE0, 0x2B, 0x00, 0x00],
            },
            0xC2A0,
        ),
        (
            Site {
                rva: 0x32B_9E34,
                old: &[0xBA, 0xE0, 0x2B, 0x00, 0x00],
            },
            0xC2A0,
        ),
        (
            Site {
                rva: 0x1D8_85FF,
                old: &[0xB9, 0x60, 0x99, 0x00, 0x00],
            },
            0xC290,
        ),
        (
            Site {
                rva: 0x329_B604,
                old: &[0xBA, 0x60, 0x99, 0x00, 0x00],
            },
            0xC290,
        ),
        (
            Site {
                rva: 0x1D8_81A5,
                old: &[0xB9, 0xC0, 0x73, 0x00, 0x00],
            },
            0x1_1510,
        ),
        (
            Site {
                rva: 0x329_6154,
                old: &[0xBA, 0xC0, 0x73, 0x00, 0x00],
            },
            0x1_1510,
        ),
    ],
    reset: (0x51_1AF0, RESET_TABLE),
    particles: Particles {
        alloc: Site {
            rva: 0x15E_08D1,
            old: &[0xB9, 0xB0, 0xB7, 0x02, 0x00],
        },
        free: Site {
            rva: 0x4AD_E444,
            old: &[0xBA, 0xB0, 0xB7, 0x02, 0x00],
        },
        size: 0x2_B7B0,
        constructor: 0x58A_4210,
        arrays: [(0x2_95E8, 4, 0xFF), (0x2_95FC, 4, 0xFF), (0x2_9610, 1, 0)],
        uses: PARTICLE_USES,
    },
    flag_at: 0x1110,
    index_at: 0x1294,
    added: &[21, 22, 23, 24, 25],
};

pub(crate) fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => usize::from(index) + 1,
        By::Worker => usize::from(index),
        By::Thread | By::Rank => BUILT + k,
        By::ContextId => BUILT_CONTEXT_IDS + k,
        By::AsyncSlot => BUILT_ASYNC_FENCE_SLOTS + k,
    }
}

pub(crate) fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, usize::from(highest) + 2),
        By::Worker => (BUILT, usize::from(highest) + 1),
        By::Thread | By::Rank => (BUILT, 16),
        By::ContextId => (BUILT_CONTEXT_IDS, CONTEXT_IDS),
        By::AsyncSlot => (BUILT_ASYNC_FENCE_SLOTS, ASYNC_FENCE_SLOTS),
    }
}

pub(crate) fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

pub(crate) fn worker_affinity_mask(threads: usize) -> u32 {
    debug_assert!((BUILT..=8).contains(&threads));
    ((1u32 << threads) - 1) << 8
}

#[cfg(test)]
pub(crate) fn track_record_alloc_size(subres: usize, has_fast_clear: bool) -> usize {
    let states_bytes = CONTEXT_IDS * subres * 8;
    let base_a = states_bytes + 0xC4;
    if has_fast_clear {
        ((states_bytes + 0xC7) & 0x7_FFFF_FFE4) | 0x10
    } else {
        base_a
    }
}

/// Byte offset inside an extended `ResourceTrackRecord` of `epoch_by_id[id]`
/// for `id >= 12` (`12..24`), matching the inline asm stubs (`192 * subres + 0x64 + id * 4`).
#[cfg(test)]
pub(crate) fn track_record_ext_epoch_offset(subres: usize, id: usize) -> usize {
    debug_assert!((BUILT_CONTEXT_IDS..CONTEXT_IDS).contains(&id));
    subres * 3 * 64 + 0x64 + id * 4
}

#[cfg(test)]
pub(crate) fn is_async_fence_tag(tag: u8) -> bool {
    tag.wrapping_sub(ASYNC_SLOT_BASE + ASYNC_SLOTS as u8) as i8 as u32
        > (-(ASYNC_SLOTS as i32) - 1) as u32
}

pub(crate) fn alloc_bit_u32(mask: &std::sync::atomic::AtomicU32) -> u32 {
    use std::sync::atomic::Ordering;
    loop {
        let cur = mask.load(Ordering::Acquire);
        if cur == 0 {
            return u32::MAX;
        }
        let bit = cur.trailing_zeros();
        if mask
            .compare_exchange_weak(
                cur,
                cur & !(1u32 << bit),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return bit;
        }
    }
}

pub(crate) fn release_bit_u32(mask: &std::sync::atomic::AtomicU32, id: u8) {
    use std::sync::atomic::Ordering;
    if usize::from(id) < CONTEXT_IDS {
        mask.fetch_or(1u32 << id, Ordering::Release);
    }
}

pub(crate) fn alloc_async_slot_from(mask: &std::sync::atomic::AtomicU16) -> u8 {
    use std::sync::atomic::Ordering;
    loop {
        let cur = mask.load(Ordering::Acquire);
        if cur == 0 {
            return ASYNC_SLOT_BASE - 1;
        }
        let bit = cur.trailing_zeros() as u8;
        if mask
            .compare_exchange_weak(
                cur,
                cur & !(1u16 << bit),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return ASYNC_SLOT_BASE + bit;
        }
    }
}

pub(crate) fn release_async_slot_to(mask: &std::sync::atomic::AtomicU16, slot: u8) {
    use std::sync::atomic::Ordering;
    if let Some(bit) = slot.checked_sub(ASYNC_SLOT_BASE)
        && usize::from(bit) < ASYNC_SLOTS
    {
        mask.fetch_or(1u16 << bit, Ordering::Release);
    }
}

pub fn asked_threads(configured: Option<u32>, most: usize) -> Option<usize> {
    let n = usize::try_from(configured?).ok()?;
    (BUILT + 1..=most).contains(&n).then_some(n)
}

pub(crate) fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = usize::from(*s.added.iter().max().unwrap_or(&0)) + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

pub(crate) fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (usize::from(*s.added.iter().max().unwrap_or(&0)) + 2) * 8)
        .next_multiple_of(16)
}

pub(crate) fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index_at], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

pub(crate) fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

pub(crate) fn for_build(blake3_hex: &str) -> Option<&'static Subrender> {
    blake3_hex
        .eq_ignore_ascii_case(RETAIL_1_0_2_1_BLAKE3)
        .then_some(&SUBRENDER_1_0_2_1)
}

/// Records original `.text` bytes (and detour trampoline `AtomicUsize` slots) before each patch
/// in `place()` so a mid-sequence failure rolls back every earlier write in LIFO order.
struct PatchJournal {
    bytes: Vec<(usize, Vec<u8>)>,
    originals: Vec<&'static std::sync::atomic::AtomicUsize>,
}

impl PatchJournal {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            originals: Vec::new(),
        }
    }

    fn record_bytes(&mut self, addr: usize, original: &[u8]) {
        self.bytes.push((addr, original.to_vec()));
    }

    fn record_original(&mut self, slot: &'static std::sync::atomic::AtomicUsize) {
        self.originals.push(slot);
    }

    fn run<T, E>(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<T, E>,
        mut restore: impl FnMut(usize, &[u8]),
    ) -> Result<T, E> {
        match step(self) {
            Ok(val) => Ok(val),
            Err(err) => {
                self.rollback(&mut restore);
                Err(err)
            }
        }
    }

    fn rollback(&mut self, mut restore: impl FnMut(usize, &[u8])) {
        for (addr, original) in self.bytes.drain(..).rev() {
            restore(addr, &original);
        }
        for slot in self.originals.drain(..).rev() {
            slot.store(0, std::sync::atomic::Ordering::Release);
        }
    }
}

mod runtime {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{OnceLock, RwLock};

    use super::*;

    /// Widened 24-bit unified context-ID free mask (`0..24`), replacing the
    /// title's 12-bit `0x0FFF` word at `0x075E7EB8`.
    static CONTEXT_ID_MASK: AtomicU32 = AtomicU32::new((1u32 << CONTEXT_IDS) - 1);

    /// Widened 10-bit async-compute slot free mask (`5..=14`), replacing the
    /// title's 6-bit `0x3F` byte at `0x075E7C15`.
    static ASYNC_SLOT_MASK: AtomicU16 = AtomicU16::new((1u16 << ASYNC_SLOTS) - 1);

    extern "win64" fn alloc_context_id(ctx: usize) {
        let id = alloc_bit_u32(&CONTEXT_ID_MASK);
        // SAFETY: `ctx + 0x12190` is the title context's u32 ID field.
        unsafe { ((ctx + 0x12190) as *mut u32).write(id) };
    }

    extern "win64" fn release_context_id(ctx: usize) {
        // SAFETY: `ctx + 0x12190` is the title context's u32 ID field.
        unsafe {
            let id = ((ctx + 0x12190) as *const u8).read();
            release_bit_u32(&CONTEXT_ID_MASK, id);
            ((ctx + 0x12190) as *mut u32).write(0x8080_8080);
        }
    }

    extern "win64" fn alloc_async_slot() -> u8 {
        alloc_async_slot_from(&ASYNC_SLOT_MASK)
    }

    extern "win64" fn free_async_slot(slot: u8) {
        release_async_slot_to(&ASYNC_SLOT_MASK, slot);
    }

    struct Live {
        table: &'static Subrender,
        base: usize,
        homes: Vec<usize>,
        added: &'static [u8],
    }

    static LIVE: OnceLock<Live> = OnceLock::new();

    impl Live {
        fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
            let t = &self.table.tables[i];
            let (built, all) = elements(t.by, 0);
            for &row in t.rows {
                let first = self.homes[i] + row;
                match t.by {
                    By::ContextId | By::AsyncSlot => {
                        for elem in built..all {
                            each(first + elem * t.stride, first + (built - 1) * t.stride);
                        }
                    }
                    By::Slot | By::Worker | By::Thread | By::Rank => {
                        for (k, &index) in self.added.iter().enumerate() {
                            each(
                                first + element(t.by, k, index) * t.stride,
                                first + (built - 1) * t.stride,
                            );
                        }
                    }
                }
            }
        }
    }

    static TRACK: RwLock<Option<HashMap<usize, &'static [AtomicU64; 6]>>> = RwLock::new(None);

    /// A multiply hasher for `NEAR`'s keys (entry addresses of ours): SipHash's protection buys
    /// nothing there.
    #[derive(Default)]
    struct EntryHasher(u64);

    impl std::hash::Hasher for EntryHasher {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
            }
        }
        fn write_usize(&mut self, i: usize) {
            self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    type NearMap = HashMap<usize, &'static [AtomicU64; 6], std::hash::BuildHasherDefault<EntryHasher>>;

    thread_local! {
        /// The cells this thread has already looked up. The stubs call `track_cell` on every
        /// access of a slot past the console's, and taking `TRACK`'s read lock and a SipHash
        /// lookup each time made the lock's reader count bounce between the recording threads
        /// (#755 P98). Cells are leaked and only ever reset (`track_made`), never removed, so a
        /// remembered pointer stays valid, and this map holds no more entries than `TRACK`.
        static NEAR: std::cell::RefCell<NearMap> = std::cell::RefCell::new(NearMap::default());
    }

    extern "win64" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const AtomicU64 {
        let at = ((slot - BUILT) * 2 + kind).min(5);
        if let Some(cells) = NEAR.with(|near| near.borrow().get(&entry).copied()) {
            return &cells[at];
        }
        let known = TRACK
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|map| map.get(&entry).copied());
        let cells = known.unwrap_or_else(|| {
            let mut map = TRACK.write().unwrap_or_else(|e| e.into_inner());
            *map.get_or_insert_with(Default::default)
                .entry(entry)
                .or_insert_with(|| Box::leak(Box::new([const { AtomicU64::new(0) }; 6])))
        });
        NEAR.with(|near| near.borrow_mut().insert(entry, cells));
        &cells[at]
    }

    fn track_made(entry: usize, _: usize) {
        if let Some(cells) = TRACK
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|map| map.get(&entry))
        {
            for cell in cells.iter() {
                cell.store(0, Ordering::Relaxed);
            }
        }
    }

    #[repr(C, align(16))]
    struct View([u8; 32]);

    static SHADOW_VIEWS: RwLock<Option<HashMap<(usize, usize, usize), usize>>> = RwLock::new(None);

    extern "win64" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
        let key = (row, scaled >> 4, index);
        let known = SHADOW_VIEWS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|map| map.get(&key).copied());
        let view = known.unwrap_or_else(|| {
            let mut map = SHADOW_VIEWS.write().unwrap_or_else(|e| e.into_inner());
            *map.get_or_insert_with(Default::default)
                .entry(key)
                .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
        });
        // SAFETY: copies the 32-byte view of the first worker for this target.
        unsafe {
            let first = *((*(row as *const usize) + index * 8) as *const usize);
            std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
        }
        view
    }

    unsafe extern "C" {
        fn victory_shadow_view_r12();
        fn victory_shadow_view_r15();
        fn victory_track_load_first();
        fn victory_track_store_first();
        fn victory_track_clear_second();
        fn victory_track_load_second();
        fn victory_track_store_second();
        fn victory_track_clear_first();
        fn victory_track_epoch_load_1();
        fn victory_track_epoch_store_1();
        fn victory_track_epoch_load_2();
        fn victory_track_epoch_store_2();
        fn victory_track_epoch_store_3();
        fn victory_track_epoch_store_4();
        fn victory_async_slot_alloc();
        fn victory_async_slot_free();
    }

    std::arch::global_asm!(
        "
        .globl victory_track_cell
    victory_track_cell:
        pushfq
        push rbp
        mov rbp, rsp
        push rcx
        push rdx
        push r8
        push r9
        push r10
        push r11
        lea rsp, [rsp - 0x80]
        and rsp, -16
        movups [rsp + 0x20], xmm0
        movups [rsp + 0x30], xmm1
        movups [rsp + 0x40], xmm2
        movups [rsp + 0x50], xmm3
        movups [rsp + 0x60], xmm4
        movups [rsp + 0x70], xmm5
        mov rcx, [rbp + 40]
        mov rdx, [rbp + 32]
        mov r8, [rbp + 24]
        call {cell}
        movups xmm0, [rsp + 0x20]
        movups xmm1, [rsp + 0x30]
        movups xmm2, [rsp + 0x40]
        movups xmm3, [rsp + 0x50]
        movups xmm4, [rsp + 0x60]
        movups xmm5, [rsp + 0x70]
        lea rsp, [rbp - 48]
        pop r11
        pop r10
        pop r9
        pop r8
        pop rdx
        pop rcx
        pop rbp
        popfq
        ret

        .globl victory_shadow_view
    victory_shadow_view:
        pushfq
        push rbp
        mov rbp, rsp
        push rcx
        push rdx
        push r8
        push r9
        push r10
        push r11
        lea rsp, [rsp - 0x80]
        and rsp, -16
        movups [rsp + 0x20], xmm0
        movups [rsp + 0x30], xmm1
        movups [rsp + 0x40], xmm2
        movups [rsp + 0x50], xmm3
        movups [rsp + 0x60], xmm4
        movups [rsp + 0x70], xmm5
        mov rcx, [rbp + 40]
        mov rdx, [rbp + 32]
        mov r8, [rbp + 24]
        call {view}
        movups xmm0, [rsp + 0x20]
        movups xmm1, [rsp + 0x30]
        movups xmm2, [rsp + 0x40]
        movups xmm3, [rsp + 0x50]
        movups xmm4, [rsp + 0x60]
        movups xmm5, [rsp + 0x70]
        lea rsp, [rbp - 48]
        pop r11
        pop r10
        pop r9
        pop r8
        pop rdx
        pop rcx
        pop rbp
        popfq
        ret

        .globl victory_shadow_view_r12
    victory_shadow_view_r12:
        pushfq
        cmp eax, 80
        jae 1f
        mov rax, [rax + rdx]
        mov r12, [rax + rcx*8]
        popfq
        ret
    1:  push rdx
        push rax
        push rcx
        call victory_shadow_view
        lea rsp, [rsp + 24]
        mov r12, rax
        popfq
        ret

        .globl victory_shadow_view_r15
    victory_shadow_view_r15:
        pushfq
        cmp eax, 80
        jae 1f
        mov rax, [rax + rdx]
        mov r15, [rax + rcx*8]
        popfq
        ret
    1:  push rdx
        push rax
        push rcx
        call victory_shadow_view
        lea rsp, [rsp + 24]
        mov r15, rax
        popfq
        ret

        .globl victory_track_load_first
    victory_track_load_first:
        cmp edi, 5
        jae 1f
        mov r12, [r13 + rdi*8]
        ret
    1:  push rax
        push r13
        push rdi
        push 0
        call victory_track_cell
        lea rsp, [rsp + 24]
        mov r12, [rax]
        pop rax
        ret

        .globl victory_track_store_first
    victory_track_store_first:
        cmp edi, 5
        jae 1f
        mov [r13 + rdi*8], r12
        ret
    1:  push rax
        push r13
        push rdi
        push 0
        call victory_track_cell
        lea rsp, [rsp + 24]
        mov [rax], r12
        pop rax
        ret

        .globl victory_track_clear_second
    victory_track_clear_second:
        pushfq
        cmp edi, 5
        jae 1f
        mov qword ptr [r13 + rdi*8 + 0x28], 0
        popfq
        ret
    1:  push rax
        push r13
        push rdi
        push 1
        call victory_track_cell
        lea rsp, [rsp + 24]
        mov qword ptr [rax], 0
        pop rax
        popfq
        ret

        .globl victory_track_load_second
    victory_track_load_second:
        cmp r12d, 5
        jae 1f
        mov rbx, [r14 + r12*8 + 0x28]
        ret
    1:  push rax
        push r14
        push r12
        push 1
        call victory_track_cell
        lea rsp, [rsp + 24]
        mov rbx, [rax]
        pop rax
        ret

        .globl victory_track_store_second
    victory_track_store_second:
        cmp r12d, 5
        jae 1f
        mov [r14 + r12*8 + 0x28], rbx
        ret
    1:  push rax
        push r14
        push r12
        push 1
        call victory_track_cell
        lea rsp, [rsp + 24]
        mov [rax], rbx
        pop rax
        ret

        .globl victory_track_clear_first
    victory_track_clear_first:
        pushfq
        cmp r12d, 5
        jae 1f
        mov qword ptr [r14 + r12*8], 0
        popfq
        ret
    1:  push rax
        push r14
        push r12
        push 0
        call victory_track_cell
        lea rsp, [rsp + 24]
        mov qword ptr [rax], 0
        pop rax
        popfq
        ret

        .globl victory_track_epoch_load_1
    victory_track_epoch_load_1:
        pushfq
        cmp ebp, 12
        jae 1f
        mov ebx, dword ptr [r13 + rbp*4 + 0x50]
        popfq
        ret
    1:  push rcx
        movzx ecx, word ptr [r13 + 0x80]
        lea rcx, [rcx + rcx*2]
        shl rcx, 6
        lea rcx, [r13 + rcx + 0x64]
        mov ebx, dword ptr [rcx + rbp*4]
        pop rcx
        popfq
        ret

        .globl victory_track_epoch_store_1
    victory_track_epoch_store_1:
        pushfq
        cmp ebp, 12
        jae 1f
        mov dword ptr [r13 + rbp*4 + 0x50], esi
        popfq
        ret
    1:  push rcx
        movzx ecx, word ptr [r13 + 0x80]
        lea rcx, [rcx + rcx*2]
        shl rcx, 6
        lea rcx, [r13 + rcx + 0x64]
        mov dword ptr [rcx + rbp*4], esi
        pop rcx
        popfq
        ret

        .globl victory_track_epoch_load_2
    victory_track_epoch_load_2:
        pushfq
        cmp r15d, 12
        jae 1f
        mov r13d, dword ptr [r14 + r15*4 + 0x50]
        popfq
        ret
    1:  push rcx
        movzx ecx, word ptr [r14 + 0x80]
        lea rcx, [rcx + rcx*2]
        shl rcx, 6
        lea rcx, [r14 + rcx + 0x64]
        mov r13d, dword ptr [rcx + r15*4]
        pop rcx
        popfq
        ret

        .globl victory_track_epoch_store_2
    victory_track_epoch_store_2:
        pushfq
        cmp r15d, 12
        jae 1f
        mov dword ptr [r14 + r15*4 + 0x50], ebp
        popfq
        ret
    1:  push rcx
        movzx ecx, word ptr [r14 + 0x80]
        lea rcx, [rcx + rcx*2]
        shl rcx, 6
        lea rcx, [r14 + rcx + 0x64]
        mov dword ptr [rcx + r15*4], ebp
        pop rcx
        popfq
        ret

        .globl victory_track_epoch_store_3
    victory_track_epoch_store_3:
        pushfq
        cmp eax, 12
        jae 1f
        mov dword ptr [r10 + rax*4 + 0x50], edx
        popfq
        ret
    1:  push rcx
        movzx ecx, word ptr [r10 + 0x80]
        lea rcx, [rcx + rcx*2]
        shl rcx, 6
        lea rcx, [r10 + rcx + 0x64]
        mov dword ptr [rcx + rax*4], edx
        pop rcx
        popfq
        ret

        .globl victory_track_epoch_store_4
    victory_track_epoch_store_4:
        pushfq
        cmp eax, 12
        jae 1f
        mov dword ptr [r8 + rax*4 + 0x50], edx
        popfq
        ret
    1:  push rcx
        movzx ecx, word ptr [r8 + 0x80]
        lea rcx, [rcx + rcx*2]
        shl rcx, 6
        lea rcx, [r8 + rcx + 0x64]
        mov dword ptr [rcx + rax*4], edx
        pop rcx
        popfq
        ret

        .globl victory_async_slot_alloc
    victory_async_slot_alloc:
        sub rsp, 0x28
        call {alloc_async}
        add rsp, 0x28
        movzx edx, al
        test rsi, rsi
        sete bl
        lea rcx, [rsi + 0x12300]
        ret

        .globl victory_async_slot_free
    victory_async_slot_free:
        push rcx
        sub rsp, 0x20
        movzx ecx, byte ptr [rsi + 0x12300]
        call {free_async}
        add rsp, 0x20
        pop rcx
        ret
        ",
        cell = sym track_cell,
        view = sym shadow_view,
        alloc_async = sym alloc_async_slot,
        free_async = sym free_async_slot,
    );

    static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

    extern "win64" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            let Some(live) = LIVE.get() else { return };
            let s = live.table;
            for (i, t) in s.tables.iter().enumerate() {
                if t.fill == Fill::Copy {
                    // SAFETY: elements in our relocated block; no added thread has started yet.
                    live.added_elements(i, |element, last| unsafe {
                        std::ptr::copy_nonoverlapping(
                            last as *const u8,
                            element as *mut u8,
                            t.stride,
                        );
                        for &at in t.fix {
                            let pointer = (element + at) as *mut usize;
                            if let Some(inside) = pointer
                                .read()
                                .checked_sub(last)
                                .filter(|&inside| inside < t.stride)
                            {
                                pointer.write(element + inside);
                            }
                        }
                    });
                }
            }
            // SAFETY: title's semaphore creator called on the render thread; table is ours.
            let create: extern "win64" fn(u32) -> usize =
                unsafe { std::mem::transmute(live.base + s.semaphore_create) };
            live.added_elements(s.wait_semaphores, |element, _| {
                // SAFETY: wait semaphore handle slot in our relocated table.
                unsafe { (element as *mut usize).write(create(0)) }
            });
            crate::replay::replay_for(live.added);
        });
        // SAFETY: original prologue trampoline stored by detour_found.
        let original: extern "win64" fn(usize, usize, usize, usize) -> u64 =
            unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
        original(list, b, c, d)
    }

    static RESET: AtomicUsize = AtomicUsize::new(0);

    extern "win64" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
        // SAFETY: original prologue trampoline stored by detour_found.
        let original: extern "win64" fn(usize, usize, usize, usize) -> u64 =
            unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
        let result = original(a, b, c, d);
        if let Some(live) = LIVE.get() {
            let i = live.table.reset.1;
            let stride = live.table.tables[i].stride;
            // SAFETY: relocated table owned by us.
            live.added_elements(i, |element, _| unsafe {
                std::ptr::write_bytes(element as *mut u8, 0xFF, stride)
            });
        }
        result
    }

    fn built(first: usize, k: usize) {
        let Some(live) = LIVE.get() else { return };
        let built = &live.table.built[k];
        let (count, _) = elements(built.by, 0);
        let rel = i32::from_le_bytes([
            built.call.bytes[1],
            built.call.bytes[2],
            built.call.bytes[3],
            built.call.bytes[4],
        ]);
        let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
        for &row in built.rows {
            let last = first.wrapping_add_signed(row);
            for (k, &index) in live.added.iter().enumerate() {
                let added = match built.into {
                    Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                    None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
                };
                // SAFETY: relocated table or grown object; callee takes the element pointer.
                unsafe {
                    match built.act {
                        Act::Call => {
                            let call: extern "win64" fn(usize) -> usize =
                                std::mem::transmute(callee);
                            call(added);
                        }
                        Act::Copy => std::ptr::copy_nonoverlapping(
                            last as *const u8,
                            added as *mut u8,
                            built.stride,
                        ),
                    }
                }
            }
        }
    }

    static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
    static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

    fn slot_viewports() {
        let Some(live) = LIVE.get() else { return };
        let v = &live.table.slot_viewports;
        let table = live.homes[v.table] as *mut usize;
        // SAFETY: relocated viewport pointer table and title allocator on a title thread.
        unsafe {
            let last = table.add(BUILT + 1).read();
            if last == 0 {
                return;
            }
            let allocate: extern "win64" fn(usize) -> usize =
                std::mem::transmute(live.base + v.allocate);
            for &index in live.added {
                for entry in [usize::from(index) + 1, usize::from(index) + 2] {
                    let mut viewport = table.add(entry).read();
                    if viewport == 0 {
                        viewport = allocate(v.size);
                        if viewport == 0 {
                            continue;
                        }
                    }
                    std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                    table.add(entry).write(viewport);
                }
            }
        }
    }

    extern "win64" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
        // SAFETY: original prologue trampoline stored by detour_found.
        let original: extern "win64" fn(usize, usize, usize, usize) -> u64 =
            unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
        let result = original(a, b, c, d);
        slot_viewports();
        result
    }

    extern "win64" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
        // SAFETY: original prologue trampoline stored by detour_found.
        let original: extern "win64" fn(usize, usize, usize, usize) -> u64 =
            unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
        let result = original(a, b, c, d);
        slot_viewports();
        result
    }

    static PARTICLES: AtomicUsize = AtomicUsize::new(0);

    extern "win64" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
        // SAFETY: original prologue trampoline stored by detour_found.
        let original: extern "win64" fn(usize, usize, usize, usize) -> usize =
            unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
        let result = original(this, b, c, d);
        if let Some(live) = LIVE.get() {
            for (at, bytes, fill) in particle_arrays(live.table).0 {
                // SAFETY: particle manager allocation was grown to include these tail arrays.
                unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
            }
        }
        result
    }

    extern "win64" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
        let Some(live) = LIVE.get() else { return 0 };
        let q = &live.table.async_queue;
        let rel = i32::from_le_bytes([
            q.construct.bytes[1],
            q.construct.bytes[2],
            q.construct.bytes[3],
            q.construct.bytes[4],
        ]);
        let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
        // SAFETY: calls original async queue constructor, populates extended event slots,
        // and replaces the 6-ring array at `[this + 0x18]` with an `ASYNC_SLOTS`-ring array.
        unsafe {
            let constructor: extern "win64" fn(usize, usize, usize, usize) -> usize =
                std::mem::transmute(target);
            let result = constructor(this, b, c, d);
            let create: extern "win64" fn() -> usize =
                std::mem::transmute(live.base + q.event_create);
            for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
                ((this + q.events_at + slot * 8) as *mut usize).write(create());
            }
            let allocate: extern "win64" fn(usize) -> usize =
                std::mem::transmute(live.base + q.allocate);
            let release: extern "win64" fn(usize) = std::mem::transmute(live.base + q.release);
            let rings = allocate(ASYNC_SLOTS * ASYNC_RING_STRIDE);
            if rings == 0 {
                // The original six rings cannot serve the extra workers.
                std::alloc::handle_alloc_error(std::alloc::Layout::new::<[u8; ASYNC_SLOTS * ASYNC_RING_STRIDE]>());
            }
            for r in 0..ASYNC_SLOTS {
                let ring = rings + r * ASYNC_RING_STRIDE;
                for i in 0..64 {
                    ((ring + i * 8) as *mut u64).write(ASYNC_RING_SENTINEL);
                }
                ((ring + 0x200) as *mut u64).write(u64::MAX);
                ((ring + 0x208) as *mut u64).write(0);
            }
            let old = ((this + q.rings_at) as *const usize).read();
            ((this + q.rings_at) as *mut usize).write(rings);
            ((this + q.ring_count_at) as *mut u32).write(ASYNC_SLOTS as u32);
            if old != 0 {
                release(old);
            }
            result
        }
    }

    /// Applies `[dev] recording_threads` (`5..=8`; unset or `5` is a no-op so the title keeps its
    /// built-in 5 recording threads) and `[dev] recording_async_compute` (default `true`) to the
    /// mapped main title image at `base`. Must be called after `tls::redirect` and before any
    /// other title-code patch or detour.
    ///
    /// # Safety
    /// `base` is the mapped title image whose original BLAKE3 hex is `blake3_hex`;
    /// no title code has run and no other hook has modified `.text` yet.
    pub unsafe fn apply_asked(blake3_hex: &str, base: usize) -> Result<(), String> {
        let settings = crate::settings::settings();
        let most = (BUILT + SUBRENDER_1_0_2_1.added.len().min(crate::replay::MAX_ADDED)).min(8);
        if settings.recording_threads.unwrap_or(BUILT as u32) == BUILT as u32 {
            return Ok(());
        }
        let threads = asked_threads(settings.recording_threads, most)
            .ok_or_else(|| format!("recording threads: expected {BUILT} to {most} workers"))?;
        let s = for_build(blake3_hex).ok_or("recording threads: unsupported title build")?;
        let async_compute = settings.recording_async_compute;
        let added = &s.added[..threads - BUILT];
        let tls = crate::title_tls::index().ok_or("recording threads: the title's TLS index is not known")?;
        let highest = *s.added.iter().max().unwrap_or(&0);

        // 1. Relocate static per-thread tables before placing any detours.
        let moved: Vec<crate::relocate::Moved> = s
            .tables
            .iter()
            .map(|t| crate::relocate::Moved {
                rva: t.rva as u32,
                len: t.len as u32,
                room: room(t, highest) as u32,
                sites: t.sites,
                extra: t.extra,
                fields: t.fields,
            })
            .collect();
        // SAFETY: exact build verified by BLAKE3; no title code or hooks run yet.
        let homes = unsafe { crate::relocate::move_data(base, &moved) }
            .map_err(|e| format!("recording threads: could not move the title's arrays: {e}"))?;
        let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
        tracing::debug!(
            "recording threads: {} arrays moved, {sites} instructions aimed at them",
            s.tables.len()
        );
        let live = LIVE.get_or_init(|| Live {
            table: s,
            base,
            homes,
            added,
        });
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Ones {
                // SAFETY: relocated table owned by us.
                live.added_elements(i, |element, _| unsafe {
                    std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride)
                });
            }
        }

        // SAFETY: forwarded from caller.
        let replayed = unsafe { place(s, base, tls, threads, async_compute) }
            .map_err(|e| format!("recording threads: {e}"))?;
        let async_label = match async_compute {
            AsyncCompute::Keep => "async compute kept",
            AsyncCompute::Off => "async compute off (dev.recording_async_compute = false)",
        };
        tracing::info!(
            "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; {async_label}"
        );
        Ok(())
    }

    /// Maximum prologue bytes displaced by `crate::detour::detour` (`MAX_DISPLACED = 19`).
    const DETOUR_MAX_DISPLACED: usize = 19;

    struct Patcher<'a> {
        base: usize,
        journal: &'a mut PatchJournal,
    }

    impl<'a> Patcher<'a> {
        unsafe fn snapshot(&mut self, addr: usize, len: usize) {
            if len == 0 {
                return;
            }
            // SAFETY: caller guarantees `[addr, addr + len)` is mapped `.text`.
            let orig = unsafe { std::slice::from_raw_parts(addr as *const u8, len) };
            self.journal.record_bytes(addr, orig);
        }

        fn ends(&self, starts: &[usize]) -> Result<Vec<(usize, usize)>, String> {
            let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
            // SAFETY: mapped PE32+ image at `self.base`.
            unsafe { crate::relocate::function_ends(self.base, &rvas) }
                .iter()
                .zip(starts)
                .map(|(end, &start)| {
                    end.map(|end| (self.base + start, self.base + end as usize))
                        .ok_or_else(|| format!("title+{start:#x} is no function of the image"))
                })
                .collect()
        }

        unsafe fn patch(
            &mut self,
            what: &str,
            rva: usize,
            old: &[u8],
            new: &[u8],
        ) -> Result<(), String> {
            let addr = self.base + rva;
            // SAFETY: verified build mapped at `self.base`, no title code runs yet.
            unsafe { self.snapshot(addr, old.len()) };
            unsafe { crate::detour::patch(addr, old, new) }
                .map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
        }

        unsafe fn detour(
            &mut self,
            what: &str,
            rva: usize,
            hook: usize,
            original: &'static AtomicUsize,
        ) -> Result<(), String> {
            let (start, end) = self.ends(&[rva])?[0];
            // SAFETY: verified function bounds; no title code runs yet.
            unsafe { self.snapshot(start, (end - start).min(DETOUR_MAX_DISPLACED)) };
            self.journal.record_original(original);
            unsafe { crate::replay::detour_found(start, end, hook, original) }
                .map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
        }

        unsafe fn call_site(
            &mut self,
            what: &str,
            rva: usize,
            old: &[u8; 5],
            hook: usize,
        ) -> Result<(), String> {
            let addr = self.base + rva;
            // SAFETY: verified call site, no title code runs yet.
            unsafe { self.snapshot(addr, old.len()) };
            unsafe { crate::detour::call_site(addr, old, hook) }
                .map_err(|e| format!("{what} not replaced: {e}"))
        }

        unsafe fn call_after(
            &mut self,
            what: &str,
            rva: usize,
            old: &[u8; 5],
            after: fn(usize, usize),
            cookie: usize,
        ) -> Result<(), String> {
            let addr = self.base + rva;
            // SAFETY: verified call site, no title code runs yet.
            unsafe { self.snapshot(addr, old.len()) };
            unsafe { crate::after::call_after(addr, old, after, cookie) }
                .map_err(|e| format!("{what} at title+{rva:#x} not replaced: {e}"))
        }

        unsafe fn call_stub(
            &mut self,
            what: &str,
            rva: usize,
            old: &[u8],
            stub: &[u8],
        ) -> Result<(), String> {
            let addr = self.base + rva;
            // SAFETY: verified site, no title code runs yet.
            unsafe { self.snapshot(addr, old.len()) };
            unsafe { crate::detour::call_stub(addr, old, stub) }
                .map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
        }
    }

    unsafe fn place(
        s: &'static Subrender,
        base: usize,
        tls: u32,
        threads: usize,
        async_compute: AsyncCompute,
    ) -> Result<usize, String> {
        let mut journal = PatchJournal::new();
        journal.run(
            |journal| {
                // SAFETY: forwarded from caller.
                unsafe { place_with_journal(journal, s, base, tls, threads, async_compute) }
            },
            |addr, original| {
                // SAFETY: `addr` and `original` were snapshotted from mapped `.text` before
                // patching and no title code has run yet.
                if let Err(e) = unsafe { crate::detour::restore_bytes(addr, original) } {
                    tracing::error!(
                        "recording threads: rollback at {addr:#x} ({} bytes) failed: {e}",
                        original.len()
                    );
                }
            },
        )
    }

    unsafe fn place_with_journal(
        journal: &mut PatchJournal,
        s: &'static Subrender,
        base: usize,
        tls: u32,
        threads: usize,
        async_compute: AsyncCompute,
    ) -> Result<usize, String> {
        let mut patcher = Patcher { base, journal };
        let with_last = |site: &Site, last: &[u8]| -> Vec<u8> {
            let mut new = site.old.to_vec();
            let at = new.len() - last.len();
            new[at..].copy_from_slice(last);
            new
        };

        // 2. Setter replay detours.
        crate::replay::replay_bytes(tls, s.flag_at, s.index_at);
        let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
        crate::replay::replay_dirty(std::array::from_fn(|row| {
            dirty + s.tables[s.dirty_words].rows[row]
        }));
        let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
        let functions: Vec<(usize, usize, u32)> = patcher
            .ends(&starts)?
            .iter()
            .zip(s.replay)
            .map(|(&(start, end), &(_, dirty))| (start, end, dirty))
            .collect();
        for &(start, end, _) in &functions {
            // SAFETY: verified whole function inside mapped `.text`.
            unsafe { patcher.snapshot(start, (end - start).min(DETOUR_MAX_DISPLACED)) };
        }
        // SAFETY: verified whole functions, no title code runs yet.
        let failed = unsafe { crate::replay::replay_install(&functions) };
        if let Some((at, e)) = failed.first() {
            return Err(format!(
                "{} of {} setters not detoured, the first at {at:#x}: {e}",
                failed.len(),
                s.replay.len()
            ));
        }

        // 3. Embedded object arrays and unrolled element constructors.
        let p = &s.particles;
        let (arrays, size) = particle_arrays(s);
        // SAFETY: verified build mapped at `base`, no title code runs yet.
        unsafe {
            patcher.patch(
                "the particle manager's size",
                p.alloc.rva,
                p.alloc.old,
                &with_last(&p.alloc, &(size as u32).to_le_bytes()),
            )?;
            patcher.patch(
                "the particle manager's size",
                p.free.rva,
                p.free.old,
                &with_last(&p.free, &(size as u32).to_le_bytes()),
            )?;
            patcher.detour(
                "the particle manager's constructor",
                p.constructor,
                particles as *const () as usize,
                &PARTICLES,
            )?;
            for &(rva, array) in p.uses {
                patcher.patch(
                    "a particle array's offset",
                    rva,
                    &(p.arrays[array].0 as u32).to_le_bytes(),
                    &(arrays[array].0 as u32).to_le_bytes(),
                )?;
            }
            let q = &s.async_queue;
            let size = (async_queue_size(s) as u32).to_le_bytes();
            patcher.patch(
                "the async queue's size",
                q.alloc.rva,
                q.alloc.old,
                &with_last(&q.alloc, &size),
            )?;
            patcher.patch(
                "the async queue's size",
                q.free.rva,
                q.free.old,
                &with_last(&q.free, &size),
            )?;
            patcher.call_site(
                "the async queue's constructor call",
                q.construct.rva,
                &q.construct.bytes,
                async_queue as *const () as usize,
            )?;
            for (k, b) in s.built.iter().enumerate() {
                patcher.call_after("the call", b.call.rva, &b.call.bytes, built, k)?;
            }
            for (site, size) in s.grown {
                patcher.patch(
                    "an object's size",
                    site.rva,
                    site.old,
                    &with_last(site, &size.to_le_bytes()),
                )?;
            }
            patcher.detour(
                "the slot viewports' maker",
                s.slot_viewports.create,
                viewports_create as *const () as usize,
                &VIEWPORTS_CREATE,
            )?;
            patcher.detour(
                "the slot viewports' refresh",
                s.slot_viewports.refresh,
                viewports_refresh as *const () as usize,
                &VIEWPORTS_REFRESH,
            )?;
            patcher.detour(
                "the reset of an array",
                s.reset.0,
                reset as *const () as usize,
                &RESET,
            )?;

            // 4. Thread-encoded tags, index bytes, rank bounds, state-record slots, shadow views.
            patcher.call_stub(
                "the waiter's tag",
                s.tag_index.rva,
                s.tag_index.old,
                &tag_stub(s),
            )?;
            patcher.call_stub(
                "the index byte's store",
                s.index_store.rva,
                s.index_store.old,
                &index_store_stub(s),
            )?;
            for bound in &s.rank_bounds {
                patcher.patch(
                    "a rank bound",
                    bound.rva,
                    bound.old,
                    &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]),
                )?;
            }
            let routines: [unsafe extern "C" fn(); 6] = [
                victory_track_load_first,
                victory_track_store_first,
                victory_track_clear_second,
                victory_track_load_second,
                victory_track_store_second,
                victory_track_clear_first,
            ];
            for (site, routine) in s.track_slots.iter().zip(routines) {
                let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
                stub.extend((routine as usize as u64).to_le_bytes());
                patcher.call_stub("a state record's slot", site.rva, site.old, &stub)?;
            }
            let views: [unsafe extern "C" fn(); 2] =
                [victory_shadow_view_r12, victory_shadow_view_r15];
            for (site, routine) in s.shadow_views.iter().zip(views) {
                let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
                stub.extend((routine as usize as u64).to_le_bytes());
                patcher.call_stub("a shadow map's view", site.rva, site.old, &stub)?;
            }
            patcher.call_after(
                "the state record's clearing",
                s.track_made.rva,
                &s.track_made.bytes,
                track_made,
                0,
            )?;
            patcher.patch(
                "the contexts' slot mask",
                s.context_slots.rva,
                s.context_slots.old,
                &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]),
            )?;

            // 4b. Unified 24-ID context pool, ResourceTrackRecord growth (12 -> 24),
            // and widened 10-slot async-compute pool + fence-tag range checks.
            let check_site = |what: &str, site: &Site| -> Result<(), String> {
                let there =
                    std::slice::from_raw_parts((base + site.rva) as *const u8, site.old.len());
                if there != site.old {
                    return Err(format!(
                        "{what} at title+{:#x} does not match expected bytes",
                        site.rva
                    ));
                }
                Ok(())
            };
            let jump_to = |target: usize| -> [u8; 14] {
                let mut code = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                code[6..14].copy_from_slice(&(target as u64).to_le_bytes());
                code
            };
            check_site("context ID bitmask init", &s.context_ids.init)?;
            patcher.patch(
                "context ID allocator",
                s.context_ids.alloc.rva,
                s.context_ids.alloc.old,
                &jump_to(alloc_context_id as *const () as usize),
            )?;
            patcher.patch(
                "context ID releaser",
                s.context_ids.release.rva,
                s.context_ids.release.old,
                &jump_to(release_context_id as *const () as usize),
            )?;

            let tr = &s.track_record;
            let mut scale_new = tr.alloc_scale.old.to_vec();
            scale_new[2] = 0xFD; // [rdi*4] -> [rdi*8] (12*subres -> 24*subres)
            patcher.patch(
                "state record's allocation scale",
                tr.alloc_scale.rva,
                tr.alloc_scale.old,
                &scale_new,
            )?;
            patcher.patch(
                "state record's allocation base",
                tr.alloc_base_a.rva,
                tr.alloc_base_a.old,
                &with_last(&tr.alloc_base_a, &0xC4u32.to_le_bytes()),
            )?;
            patcher.patch(
                "state record's fast-clear allocation base",
                tr.alloc_base_b.rva,
                tr.alloc_base_b.old,
                &with_last(&tr.alloc_base_b, &0xC7u32.to_le_bytes()),
            )?;
            for site in &tr.shift_sites {
                patcher.patch(
                    "state record's 24-ID shift",
                    site.rva,
                    site.old,
                    &with_last(site, &[6]),
                )?;
            }
            let epoch_routines: [unsafe extern "C" fn(); 6] = [
                victory_track_epoch_load_1,
                victory_track_epoch_store_1,
                victory_track_epoch_load_2,
                victory_track_epoch_store_2,
                victory_track_epoch_store_3,
                victory_track_epoch_store_4,
            ];
            for (site, routine) in tr.epoch_sites.iter().zip(epoch_routines) {
                let stub = jump_to(routine as usize);
                patcher.call_stub("a state record's epoch slot", site.rva, site.old, &stub)?;
            }

            check_site("async slot bitmask init", &s.async_slots.init)?;
            let async_alloc_stub = jump_to(victory_async_slot_alloc as *const () as usize);
            patcher.call_stub(
                "async slot allocator",
                s.async_slots.alloc.rva,
                s.async_slots.alloc.old,
                &async_alloc_stub,
            )?;
            let async_free_stub = jump_to(victory_async_slot_free as *const () as usize);
            patcher.call_stub(
                "async slot releaser",
                s.async_slots.free.rva,
                s.async_slots.free.old,
                &async_free_stub,
            )?;
            for site in &s.async_slots.fence_ranges {
                patcher.patch(
                    "async fence tag range",
                    site.rva,
                    site.old,
                    &EXPANDED_FENCE_RANGE,
                )?;
            }

            // Widen the recording workers' affinity mask (0x1F00 -> 1 bit per worker from CPU 8).
            patcher.patch(
                "recording worker affinity mask",
                s.worker_affinity.rva,
                s.worker_affinity.old,
                &with_last(
                    &s.worker_affinity,
                    &worker_affinity_mask(threads).to_le_bytes(),
                ),
            )?;

            patcher.detour(
                "frame_run_render_phases",
                s.run_phases,
                run_phases as *const () as usize,
                &RUN_PHASES,
            )?;

            // 5. Async compute: always validate the build's switch site; only
            // disable it when explicitly requested by dev.recording_async_compute = false.
            match async_compute {
                AsyncCompute::Keep => {
                    check_site("async compute's switch", &s.async_compute)?;
                }
                AsyncCompute::Off => {
                    patcher.patch(
                        "async compute's switch",
                        s.async_compute.rva,
                        s.async_compute.old,
                        &with_last(&s.async_compute, &[0]),
                    )?;
                }
            }

            // 6. Raise the title's recording thread count last.
            patcher.patch(
                "the count",
                s.count.rva,
                s.count.old,
                &with_last(&s.count, &(threads as u32).to_le_bytes()),
            )?;
        }
        Ok(s.replay.len())
    }
}

pub use runtime::apply_asked;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86_decode::{Flow, decode_insn};

    impl Subrender {
        fn staging_index(&self) -> usize {
            STAGING_TABLE
        }
    }

    #[test]
    fn bitmask_pools_track_record_and_fence_tag_math_are_exact() {
        use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};

        let id_mask = AtomicU32::new((1u32 << CONTEXT_IDS) - 1);
        for expected in 0..CONTEXT_IDS as u32 {
            assert_eq!(alloc_bit_u32(&id_mask), expected);
        }
        assert_eq!(alloc_bit_u32(&id_mask), u32::MAX);
        release_bit_u32(&id_mask, 0x80);
        release_bit_u32(&id_mask, 24);
        assert_eq!(id_mask.load(Ordering::Relaxed), 0);
        release_bit_u32(&id_mask, 17);
        release_bit_u32(&id_mask, 3);
        assert_eq!(alloc_bit_u32(&id_mask), 3);
        assert_eq!(alloc_bit_u32(&id_mask), 17);
        assert_eq!(alloc_bit_u32(&id_mask), u32::MAX);

        let async_mask = AtomicU16::new((1u16 << ASYNC_SLOTS) - 1);
        for i in 0..ASYNC_SLOTS as u8 {
            assert_eq!(alloc_async_slot_from(&async_mask), ASYNC_SLOT_BASE + i);
        }
        assert_eq!(alloc_async_slot_from(&async_mask), ASYNC_SLOT_BASE - 1);
        release_async_slot_to(&async_mask, 4);
        release_async_slot_to(&async_mask, 15);
        assert_eq!(async_mask.load(Ordering::Relaxed), 0);
        release_async_slot_to(&async_mask, 12);
        assert_eq!(alloc_async_slot_from(&async_mask), 12);
        assert_eq!(alloc_async_slot_from(&async_mask), ASYNC_SLOT_BASE - 1);

        for subres in [1usize, 2, 6, 12, 64, 256] {
            let states_end = 0x84 + CONTEXT_IDS * subres * 8;
            let trailer_start = states_end;
            let trailer_end = trailer_start + 0x10;
            let alloc_plain = track_record_alloc_size(subres, false);
            let alloc_fc = track_record_alloc_size(subres, true);
            assert!(alloc_fc >= alloc_plain);
            let first_ext = track_record_ext_epoch_offset(subres, BUILT_CONTEXT_IDS);
            let last_ext_end = track_record_ext_epoch_offset(subres, CONTEXT_IDS - 1) + 4;
            assert_eq!(first_ext, trailer_end);
            assert_eq!(first_ext % 4, 0);
            assert_eq!(last_ext_end, alloc_plain);
            assert!(last_ext_end <= alloc_fc);
        }

        for tag in 0u8..=255 {
            let expected = (ASYNC_SLOT_BASE..ASYNC_SLOT_BASE + ASYNC_SLOTS as u8).contains(&tag);
            assert_eq!(is_async_fence_tag(tag), expected, "tag={tag}");
        }

        assert_eq!(worker_affinity_mask(5), 0x1F00);
        assert_eq!(worker_affinity_mask(6), 0x3F00);
        assert_eq!(worker_affinity_mask(7), 0x7F00);
        assert_eq!(worker_affinity_mask(8), 0xFF00);
    }

    #[test]
    fn stubs_and_object_growth_are_valid() {
        let s = &SUBRENDER_1_0_2_1;
        for stub in [index_store_stub(s), tag_stub(s)] {
            let mut off = 0usize;
            let mut saw_ret = false;
            while off < stub.len() {
                let ins = decode_insn(&stub[off..], 0x1000 + off as u64)
                    .expect("stub instruction decodes");
                off += ins.len;
                if ins.flow == Flow::Return {
                    saw_ret = true;
                }
            }
            assert_eq!(off, stub.len());
            assert!(saw_ret);
        }

        let (arrays, total_particles) = particle_arrays(s);
        assert_eq!(total_particles % 16, 0);
        assert!(arrays[0].0 >= s.particles.size);
        assert!(arrays[0].0 + arrays[0].1 <= arrays[1].0);
        assert!(arrays[1].0 + arrays[1].1 <= arrays[2].0);
        assert!(arrays[2].0 + arrays[2].1 <= total_particles);

        let qsize = async_queue_size(s);
        assert_eq!(qsize % 16, 0);
        let highest = usize::from(*s.added.iter().max().unwrap());
        assert!(qsize >= s.async_queue.events_at + (highest + 2) * 8);
    }

    #[test]
    fn patch_journal_rolls_back_partial_writes_in_lifo_order_and_resets_trampolines() {
        use std::cell::RefCell;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
        let original_text: Vec<u8> = (0..64u8).collect();
        let text = RefCell::new(original_text.clone());
        let mut journal = PatchJournal::new();

        let err = journal.run(
            |journal| -> Result<(), &'static str> {
                let mut buf = text.borrow_mut();
                journal.record_bytes(4, &buf[4..10]);
                buf[4..10].copy_from_slice(&[0x90; 6]);

                journal.record_bytes(6, &buf[6..12]);
                buf[6..12].copy_from_slice(&[0xCC; 6]);

                journal.record_bytes(20, &buf[20..30]);
                journal.record_original(&TRAMPOLINE);
                buf[20..30].copy_from_slice(&[0xE9; 10]);
                TRAMPOLINE.store(0x1234_5678, Ordering::Release);

                Err("simulated patch mismatch")
            },
            |addr, orig| {
                text.borrow_mut()[addr..addr + orig.len()].copy_from_slice(orig);
            },
        );

        assert_eq!(err, Err("simulated patch mismatch"));
        assert_eq!(
            *text.borrow(),
            original_text,
            "all earlier writes (including overlapping ranges) must be rolled back in LIFO order"
        );
        assert_eq!(
            TRAMPOLINE.load(Ordering::Acquire),
            0,
            "recorded detour trampoline slot must be cleared on rollback"
        );

        let ok = journal.run(
            |journal| -> Result<usize, &'static str> {
                let mut buf = text.borrow_mut();
                journal.record_bytes(4, &buf[4..8]);
                journal.record_original(&TRAMPOLINE);
                buf[4..8].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
                TRAMPOLINE.store(0xCAFE_BABE, Ordering::Release);
                Ok(1)
            },
            |addr, orig| {
                text.borrow_mut()[addr..addr + orig.len()].copy_from_slice(orig);
            },
        );
        assert_eq!(ok, Ok(1));
        assert_eq!(&text.borrow()[4..8], &[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(TRAMPOLINE.load(Ordering::Acquire), 0xCAFE_BABE);
        TRAMPOLINE.store(0, Ordering::Release);
    }

    #[test]
    fn asked_threads_defaults_off_and_validates_bounds() {
        assert_eq!(asked_threads(None, 8), None);
        assert_eq!(asked_threads(Some(5), 8), None);
        assert_eq!(asked_threads(Some(6), 8), Some(6));
        assert_eq!(asked_threads(Some(7), 8), Some(7));
        assert_eq!(asked_threads(Some(8), 8), Some(8));
        assert_eq!(asked_threads(Some(4), 8), None);
        assert_eq!(asked_threads(Some(9), 8), None);
        assert_eq!(asked_threads(Some(8), 7), None);
        assert_eq!(AsyncCompute::default(), AsyncCompute::Keep);
    }
}
