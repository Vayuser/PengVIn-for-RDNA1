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
    #[allow(dead_code)]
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

#[cfg(test)]
struct PatchJournal {
    bytes: Vec<(usize, Vec<u8>)>,
    originals: Vec<&'static std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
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
}
