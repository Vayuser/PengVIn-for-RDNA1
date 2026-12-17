use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::route::Route;
use crate::script_hook::{Cells, Native, Natives};
use crate::settings::Settings;

const DIAGNOSTIC_SCHEMA: u32 = 1;
const LEDGER_SCHEMA: u32 = 2;
const FOCUS_STATE: usize = 0xab5_6f20;
const FOCUS_POSITION: usize = 0xab5_6f30;
const CANDIDATE_MASK: u32 = 1;
const CANDIDATE_OPTIONS: u64 = 0;
const POLL_LIMIT: Duration = Duration::from_secs(2);
const FOCUS_TOLERANCE_M: f32 = 0.25;
const FINGERPRINT: &str = "96d0ac0c977222d49b476e4ff513658168229ec4b569955a3f23aaddf67e74ad";
const FINGERPRINT_RANGES: &[(usize, usize)] = &[
    (0x44631e0, 0x4463266),
    (0x4463270, 0x44632ff),
    (0x445f320, 0x445f388),
    (0x56c3330, 0x56c34f9),
    (0x447d2d0, 0x447d5fe),
    (0x4483120, 0x4483244),
    (0x1aba2a0, 0x1aba314),
    (0x56c3500, 0x56c35c6),
    (0x275ff60, 0x275ff83),
    (0x4a9130, 0x4a9315),
    (0x0d0610, 0x0d08e0),
    (0x0ea220, 0x0ea3ed),
    (0x4f67d00, 0x4f67f44),
    (0x5258bf0, 0x5258e30),
    (0x411110, 0x411760),
    (0x540d1f0, 0x540d222),
    (0x540d230, 0x540d265),
    (0x50bb7f0, 0x50bb866),
    (0x3c0ce60, 0x3c0cebd),
    (0x2084750, 0x20847c1),
    (0x5254e00, 0x52558a5),
];

pub(crate) const CANDIDATES: [(Native, &str, u64, usize); 3] = [
    (
        Native::ProbeRay,
        "PROBE_RAY_CANDIDATE",
        0xC22B_06F1_8116_0A27,
        0x446_31e0,
    ),
    (
        Native::ProbeSweep,
        "PROBE_SWEEP_CANDIDATE",
        0xF608_CDCF_55A4_837C,
        0x446_3270,
    ),
    (
        Native::ProbeResult,
        "PROBE_RESULT_CANDIDATE",
        0xCB8B_C037_6085_ADD5,
        0x445_f320,
    ),
];

pub(crate) fn matches_candidate_build(
    bytes: &[u8],
    text: &std::ops::Range<usize>,
    info: &pengvin_pe::ImageInfo,
) -> bool {
    let guid = info
        .codeview
        .as_ref()
        .map(pengvin_pe::CodeViewInfo::symbol_key);
    if guid.as_deref() != Some("2A6912BAEB4F427F4C4C44205044422E1")
        || info.size_of_image != 0x0b06_d000
    {
        return false;
    }
    let mut hasher = blake3::Hasher::new();
    for &(start, end) in FINGERPRINT_RANGES {
        if start < text.start || end > text.end {
            return false;
        }
        let Some(code) = bytes.get(start..end) else {
            return false;
        };
        hasher.update(code);
    }
    hasher.finalize().to_hex().as_str() == FINGERPRINT
}

pub(crate) use trace::install as install_traces;

mod trace {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use anyhow::Result;
    use serde::Serialize;

    use super::Volume;

    const RESULT_CALL: usize = 0x4483164;
    const RESULT: usize = 0x1aba2a0;
    const REGISTRY: usize = 0xabbf348;
    const SCHEDULE_CALL: usize = 0x4a9215;
    const SCHEDULE: usize = 0x0d0610;
    const EXECUTOR: usize = 0x5258cd0;
    const EXECUTOR_TABLE: usize = 0x6768418;
    const SPATIAL_CONTEXT: usize = 0xaad3e50;
    const MAX_CANDIDATES: usize = 65_536;

    static BASE: AtomicUsize = AtomicUsize::new(0);
    static ORIGINAL_EXECUTOR: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE_RESULT_LINK: AtomicUsize = AtomicUsize::new(0);
    static DISPATCH: Mutex<Option<Dispatch>> = Mutex::new(None);

    thread_local! {
        static SUBMITTING: Cell<bool> = const { Cell::new(false) };
        static POLLING: Cell<Option<u32>> = const { Cell::new(None) };
        static RESULT_TRACE: Cell<Option<RawResult>> = const { Cell::new(None) };
    }

    fn call_to(site: usize, target: usize) -> [u8; 5] {
        let [a, b, c, d] = i32::try_from(target as i64 - site as i64 - 5)
            .expect("rel32")
            .to_le_bytes();
        [0xe8, a, b, c, d]
    }

    pub(crate) unsafe fn install(base: usize, image: &[u8]) -> Result<()> {
        let result_call = call_to(RESULT_CALL, RESULT);
        let executor: [u8; 7] = word(image, EXECUTOR);
        let schedule_call = call_to(SCHEDULE_CALL, SCHEDULE);
        BASE.store(base, Ordering::Release);
        let mut installed = 0;
        // SAFETY: startup owns the code and the caller verified all three sites on this build.
        let outcome = unsafe {
            (|| {
                crate::detour::call_site(
                    base + RESULT_CALL,
                    &result_call,
                    capture_result as *const () as usize,
                )?;
                installed += 1;
                crate::detour::detour(
                    base + EXECUTOR,
                    &executor,
                    &[],
                    capture_execution as *const () as usize,
                    &ORIGINAL_EXECUTOR,
                )?;
                installed += 1;
                crate::detour::call_site(
                    base + SCHEDULE_CALL,
                    &schedule_call,
                    capture_schedule as *const () as usize,
                )
            })()
        };
        if outcome.is_err() {
            let restore: [(usize, &[u8]); 2] = [(RESULT_CALL, &result_call), (EXECUTOR, &executor)];
            for (rva, bytes) in restore.into_iter().take(installed).rev() {
                // SAFETY: these are the installed sites and startup still owns the code.
                if let Err(error) = unsafe { crate::detour::restore_bytes(base + rva, bytes) } {
                    tracing::warn!(
                        "geometry probe: could not restore trace site +{rva:#x}: {error}"
                    );
                }
            }
        }
        Ok(outcome?)
    }

    pub(super) fn submit(call: impl FnOnce() -> u32) -> u32 {
        SUBMITTING.set(true);
        let handle = call();
        SUBMITTING.set(false);
        handle
    }

    pub(super) fn poll(handle: u32, call: impl FnOnce() -> u32) -> (u32, Option<RawResult>) {
        RESULT_TRACE.take();
        POLLING.set(Some(handle));
        let status = call();
        POLLING.set(None);
        (status, RESULT_TRACE.take())
    }

    pub(super) fn finish_dispatch() -> Option<Dispatch> {
        ACTIVE_RESULT_LINK.store(0, Ordering::Release);
        DISPATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    fn read<const N: usize>(base: usize, offset: usize) -> Option<[u8; N]> {
        let at = base.checked_add(offset)?;
        at.checked_add(N)?.checked_add(15)?;
        let mut bytes = [0; N];
        (base != 0 && pengvin_linux::fault::read(at, &mut bytes)).then_some(bytes)
    }

    fn word<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
        bytes[offset..offset + N]
            .try_into()
            .expect("field fits its record")
    }

    fn pointer(base: usize, offset: usize) -> Option<usize> {
        let value = usize::from_le_bytes(read(base, offset)?);
        (value != 0).then_some(value)
    }

    #[derive(Serialize)]
    pub(super) struct RawResult {
        status: u32,
        request_state: Option<u32>,
        copy_words: Option<[u32; 16]>,
        collider_reference: Option<u32>,
        registry: Option<Registry>,
    }

    impl RawResult {
        fn decode(status: u32, completed_copy: Option<[u8; 64]>, base: usize) -> Self {
            let copy_words = completed_copy
                .map(|bytes| std::array::from_fn(|i| u32::from_le_bytes(word(&bytes, i * 4))));
            let collider_reference = copy_words.map(|words| words[8]);
            Self {
                status,
                request_state: match status {
                    1 => Some(3),
                    2 => Some(4),
                    _ => None,
                },
                copy_words,
                collider_reference,
                registry: collider_reference.and_then(|handle| Registry::read(base, handle)),
            }
        }
    }

    #[derive(Serialize)]
    struct Registry {
        slot_generation: u16,
        generation_matches: bool,
        slot_has_object: bool,
        category_inputs: Option<CategoryInputs>,
    }

    #[derive(Serialize)]
    struct CategoryInputs {
        object_vtable_rva: Option<usize>,
        vtable_method_18_rva: Option<usize>,
        word_98: Option<u64>,
        flags_154: Option<u8>,
        entity_link_48_present: Option<bool>,
    }

    impl Registry {
        fn read(base: usize, handle: u32) -> Option<Self> {
            if handle == u32::MAX {
                return None;
            }
            let slots = pointer(pointer(base, REGISTRY)?, 0x28)?;
            let slot = read::<16>(slots, usize::from(handle as u16) * 16)?;
            let slot_generation = u16::from_le_bytes(word(&slot, 8));
            let generation_matches = slot_generation == (handle >> 16) as u16;
            let object = usize::from_le_bytes(word(&slot, 0));
            let category_inputs = (generation_matches && object != 0).then(|| {
                let vtable = pointer(object, 0);
                let relative =
                    |address: usize| address.checked_sub(base).filter(|rva| *rva < 0x0b06_d000);
                CategoryInputs {
                    object_vtable_rva: vtable.and_then(relative),
                    vtable_method_18_rva: vtable
                        .and_then(|vtable| pointer(vtable, 0x18))
                        .and_then(relative),
                    word_98: read(object, 0x98).map(u64::from_le_bytes),
                    flags_154: read(object, 0x154).map(|[value]| value),
                    entity_link_48_present: read(object, 0x48)
                        .map(|bytes| usize::from_le_bytes(bytes) != 0),
                }
            });
            Some(Self {
                slot_generation,
                generation_matches,
                slot_has_object: object != 0,
                category_inputs,
            })
        }
    }

    unsafe extern "win64" fn capture_result(handle: u32, output: *const [u8; 64]) -> u32 {
        let base = BASE.load(Ordering::Acquire);
        // SAFETY: the patched call site passes ECX and RDX and consumes EAX.
        let original: unsafe extern "win64" fn(u32, *const [u8; 64]) -> u32 =
            unsafe { std::mem::transmute(base + RESULT) };
        // SAFETY: the original receives its original arguments and fully writes output on status 2.
        let status = unsafe { original(handle, output) };
        if POLLING.get() == Some(handle) {
            // SAFETY: status 2 is the path that copies both 32-byte blocks.
            let copy = (status == 2).then(|| unsafe { output.read_unaligned() });
            RESULT_TRACE.set(Some(RawResult::decode(status, copy, base)));
        }
        status
    }

    #[derive(Serialize)]
    pub(super) struct Dispatch {
        submitted: Shape,
        executed: Option<Execution>,
    }

    #[derive(Serialize)]
    struct Execution {
        #[serde(flatten)]
        shape: Shape,
        dispatch_stub_rva: Option<usize>,
    }

    #[derive(Serialize)]
    struct Shape {
        shape_type: u8,
        internal_mask: u64,
        start_xyz: [f32; 3],
        end_xyz: [f32; 3],
        radius_m: Option<f32>,
    }

    impl Shape {
        fn read(descriptor: usize, shape: usize) -> Option<Self> {
            let [shape_type] = read(shape, 0x1e)?;
            let endpoints = read::<32>(shape, 0x30)?;
            Some(Self {
                shape_type,
                internal_mask: u64::from_le_bytes(read(descriptor, 0x470)?),
                start_xyz: xyz(&endpoints, 0),
                end_xyz: xyz(&endpoints, 16),
                radius_m: (shape_type == 6)
                    .then(|| read(shape, 0x50).map(f32::from_le_bytes))
                    .flatten(),
            })
        }
    }

    fn dispatch_stub_rva(base: usize, shape_type: u8) -> Option<usize> {
        if shape_type > 12 {
            return None;
        }
        let relative =
            i32::from_le_bytes(read(base, EXECUTOR_TABLE + usize::from(shape_type) * 4)?);
        EXECUTOR_TABLE.checked_add_signed(relative as isize)
    }

    unsafe extern "win64" fn capture_schedule(descriptor: usize, async_mode: u32) -> u32 {
        if SUBMITTING.get()
            && let Some(shape) = pointer(descriptor, 0)
            && let Some(link) = pointer(shape, 0x10)
            && let Some(submitted) = Shape::read(descriptor, shape)
        {
            *DISPATCH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Dispatch {
                submitted,
                executed: None,
            });
            ACTIVE_RESULT_LINK.store(link, Ordering::Release);
        }
        let base = BASE.load(Ordering::Acquire);
        // SAFETY: the patched call site passes RCX and EDX and consumes EAX.
        let original: unsafe extern "win64" fn(usize, u32) -> u32 =
            unsafe { std::mem::transmute(base + SCHEDULE) };
        unsafe { original(descriptor, async_mode) }
    }

    unsafe extern "win64" fn capture_execution(descriptor: *const usize) -> u32 {
        let active = ACTIVE_RESULT_LINK.load(Ordering::Acquire);
        if active != 0 {
            // SAFETY: the selector dereferences this descriptor and the shape it points to.
            let shape = unsafe { descriptor.read_unaligned() };
            let link = unsafe { ((shape + 0x10) as *const usize).read_unaligned() };
            if link == active
                && let Some(executed) = Shape::read(descriptor as usize, shape)
            {
                let mut trace = DISPATCH
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if ACTIVE_RESULT_LINK.load(Ordering::Acquire) == link
                    && let Some(trace) = trace.as_mut()
                {
                    trace.executed = Some(Execution {
                        dispatch_stub_rva: dispatch_stub_rva(
                            BASE.load(Ordering::Acquire),
                            executed.shape_type,
                        ),
                        shape: executed,
                    });
                }
            }
        }
        // SAFETY: the selector takes RCX and returns its selected handler's EAX.
        let original: unsafe extern "win64" fn(*const usize) -> u32 =
            unsafe { std::mem::transmute(ORIGINAL_EXECUTOR.load(Ordering::Acquire)) };
        unsafe { original(descriptor) }
    }

    fn xyz(bytes: &[u8], offset: usize) -> [f32; 3] {
        std::array::from_fn(|axis| f32::from_le_bytes(word(bytes, offset + axis * 4)))
    }

    #[derive(Clone, Copy, Serialize)]
    struct Bounds {
        min_xyz: [f32; 3],
        max_xyz: [f32; 3],
    }

    impl Bounds {
        fn intersects(self, other: Self) -> bool {
            (0..3).all(|axis| {
                self.min_xyz[axis] <= other.max_xyz[axis]
                    && other.min_xyz[axis] <= self.max_xyz[axis]
            })
        }
    }

    #[derive(Serialize)]
    pub(super) struct Spatial {
        queried_bounds: Bounds,
        directory_mask: u16,
        directory_count: u32,
        cells: Vec<CellCandidate>,
        skipped_entries: usize,
    }

    #[derive(Serialize)]
    struct CellCandidate {
        packed_id: u32,
        index: usize,
        bounds: Bounds,
        state_word: u16,
    }

    fn spatial_cell(context: &[u8], packed_id: u32) -> Option<CellCandidate> {
        let index = (packed_id & 0x3f_ffff) as usize;
        if index >= u32::from_le_bytes(word(context, 0x4c)) as usize || index == 0x3f_ffff {
            return None;
        }
        let table = |offset| usize::from_le_bytes(word(context, offset));
        let coordinate = |offset| read(table(offset), index * 4).map(f32::from_le_bytes);
        // The title skips the coordinate planes when the scalar at +0x80 is the -1 sentinel.
        if coordinate(0x80)? == -1.0 {
            return None;
        }
        let origin = [coordinate(0x50)?, coordinate(0x60)?, coordinate(0x70)?];
        let bounds = if context[0x24] == 1 {
            let packed = u32::from_le_bytes(read(table(0x30), index * 4)?);
            let extents = [
                (packed & 0x7ff) as f32,
                ((packed >> 11) & 0x7ff) as f32,
                (packed >> 22) as f32,
            ];
            Bounds {
                min_xyz: std::array::from_fn(|axis| origin[axis] - extents[axis]),
                max_xyz: std::array::from_fn(|axis| origin[axis] + extents[axis]),
            }
        } else {
            let offsets = read::<12>(table(0x40), index * 12)?;
            let min_xyz = std::array::from_fn(|axis| {
                origin[axis] + f32::from(i16::from_le_bytes(word(&offsets, axis * 4)))
            });
            Bounds {
                min_xyz,
                max_xyz: std::array::from_fn(|axis| {
                    min_xyz[axis] + f32::from(u16::from_le_bytes(word(&offsets, axis * 4 + 2)))
                }),
            }
        };
        let state_word = u16::from_le_bytes(read(table(0x18), index * 2)?);
        Some(CellCandidate {
            packed_id,
            index,
            bounds,
            state_word,
        })
    }

    pub(super) fn spatial(base: usize, volume: &Volume) -> Option<Spatial> {
        let context = read::<0x10a>(base, SPATIAL_CONTEXT)?;
        let queried_bounds = Bounds {
            min_xyz: std::array::from_fn(|axis| {
                volume.start_xyz[axis].min(volume.end_xyz[axis]) - volume.radius_m
            }),
            max_xyz: std::array::from_fn(|axis| {
                volume.start_xyz[axis].max(volume.end_xyz[axis]) + volume.radius_m
            }),
        };
        let directory_count = u32::from_le_bytes(word(&context, 0x8c));
        let count = directory_count as usize;
        if count > MAX_CANDIDATES {
            return None;
        }
        let ids = usize::from_le_bytes(word(&context, 0x90));
        let mut packed = vec![0; count * 4];
        if count != 0
            && (ids == 0
                || ids.checked_add(packed.len() + 15).is_none()
                || !pengvin_linux::fault::read(ids, &mut packed))
        {
            return None;
        }
        let mut cells = Vec::new();
        let mut skipped_entries = 0;
        for &id in packed.as_chunks::<4>().0 {
            match spatial_cell(&context, u32::from_le_bytes(id)) {
                Some(cell) if cell.bounds.intersects(queried_bounds) => cells.push(cell),
                Some(_) => (),
                None => skipped_entries += 1,
            }
        }
        if read::<0x10a>(base, SPATIAL_CONTEXT)? != context {
            return None;
        }
        Some(Spatial {
            queried_bounds,
            directory_mask: u16::from_le_bytes(word(&context, 0x108)),
            directory_count,
            cells,
            skipped_entries,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn completed_result_preserves_pre_registry_vector_and_reference_words() {
            let mut record = [0; 64];
            record[..4].copy_from_slice(&12.0_f32.to_le_bytes());
            record[0x18..0x1c].copy_from_slice(&(-1.0_f32).to_le_bytes());
            record[0x20..0x24].copy_from_slice(&0x0201_7788_u32.to_le_bytes());
            let result = RawResult::decode(2, Some(record), 0);
            assert_eq!(result.request_state, Some(4));
            let words = result.copy_words.unwrap();
            assert_eq!(f32::from_bits(words[0]), 12.0);
            assert_eq!(f32::from_bits(words[6]), -1.0);
            assert_eq!(result.collider_reference, Some(0x0201_7788));
            assert!(result.registry.is_none());
            let pending = RawResult::decode(1, None, 0);
            assert_eq!(pending.request_state, Some(3));
            assert!(pending.copy_words.is_none());
        }

        #[test]
        fn collision_directory_decode_keeps_bounds_and_raw_state_in_both_modes() {
            let mut context = [0; 0x10a];
            context[0x4c..0x50].copy_from_slice(&1_u32.to_le_bytes());
            let x = [20.0_f32];
            let y = [30.0_f32];
            let z = [40.0_f32];
            let valid = [0.0_f32];
            let states = [0x380_u16];
            let packed_extents = [2_u32 | (3 << 11) | (4 << 22)];
            let offsets = [-5_i16, 8, -2, 6, 9, 4];
            for (offset, address) in [
                (0x18, states.as_ptr() as usize),
                (0x30, packed_extents.as_ptr() as usize),
                (0x40, offsets.as_ptr() as usize),
                (0x50, x.as_ptr() as usize),
                (0x60, y.as_ptr() as usize),
                (0x70, z.as_ptr() as usize),
                (0x80, valid.as_ptr() as usize),
            ] {
                context[offset..offset + 8].copy_from_slice(&address.to_le_bytes());
            }
            context[0x24] = 1;
            let cell = spatial_cell(&context, 0x800000).unwrap();
            assert_eq!(cell.index, 0);
            assert_eq!(cell.packed_id, 0x800000);
            assert_eq!(cell.state_word, 0x380);
            assert_eq!(cell.bounds.min_xyz, [18.0, 27.0, 36.0]);
            assert_eq!(cell.bounds.max_xyz, [22.0, 33.0, 44.0]);
            assert!(!cell.bounds.intersects(Bounds {
                min_xyz: [18.0, 27.0, 45.0],
                max_xyz: [22.0, 33.0, 46.0]
            }));
            context[0x24] = 0;
            let cell = spatial_cell(&context, 0).unwrap();
            assert_eq!(cell.bounds.min_xyz, [15.0, 28.0, 49.0]);
            assert_eq!(cell.bounds.max_xyz, [23.0, 34.0, 53.0]);
            assert!(spatial_cell(&context, 1).is_none());
            assert!(spatial_cell(&context, 0x3f_ffff).is_none());
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    schema_version: u32,
    route_digest: String,
    settle_ms: u32,
    volumes: Vec<Volume>,
    #[serde(default)]
    diagnostic_volumes: Vec<Volume>,
    #[serde(default)]
    controls: Vec<Control>,
    #[serde(default)]
    tiles: Vec<Tile>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    leg: usize,
    from_u: f64,
    to_u: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ControlKind {
    Stack,
    OpenRoadFloor,
    ObstructedOverlap,
    EmptyOverlap,
    RadiusSweepHit,
    RadiusSweepMiss,
    ObstructedSweepStart,
    Unloaded,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ExpectedHit {
    xyz: [f64; 3],
    normal_xyz: [f64; 3],
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    id: u64,
    kind: ControlKind,
    probe_ids: Vec<u64>,
    expected_hits: Vec<ExpectedHit>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tile {
    id: u64,
    min_xy: [f64; 2],
    max_xy: [f64; 2],
    z_band_m: [f64; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Ray,
    Sweep,
    Overlap,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Volume {
    id: u64,
    kind: Kind,
    start_xyz: [f32; 3],
    end_xyz: [f32; 3],
    radius_m: f32,
    focus_xyz: [f32; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    segment: Option<Segment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_overlap_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filter_mask: Option<u32>,
}

impl Volume {
    fn filter_mask(&self) -> u32 {
        self.filter_mask.unwrap_or(CANDIDATE_MASK)
    }
}

impl Plan {
    fn queries(&self) -> impl Iterator<Item = &Volume> {
        self.diagnostic_volumes.iter().chain(&self.volumes)
    }

    fn route_volumes(&self) -> &[Volume] {
        if self.schema_version == LEDGER_SCHEMA {
            &self.volumes
        } else {
            &[]
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.schema_version, DIAGNOSTIC_SCHEMA | LEDGER_SCHEMA),
            "unsupported geometry probe schema"
        );
        ensure!(
            self.route_digest.len() == 64
                && self
                    .route_digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "expected the lowercase benchmark route digest",
        );
        ensure!(
            self.queries().next().is_some(),
            "the geometry probe has no volumes"
        );
        let mut ids = BTreeSet::new();
        for volume in self.queries() {
            ensure!(
                ids.insert(volume.id),
                "duplicate probe volume id {}",
                volume.id
            );
            let stationary = volume.start_xyz == volume.end_xyz;
            let valid_shape = match volume.kind {
                Kind::Ray => !stationary && volume.radius_m == 0.0,
                Kind::Sweep => !stationary && volume.radius_m > 0.0,
                Kind::Overlap => stationary && volume.radius_m > 0.0,
            };
            ensure!(
                valid_shape
                    && volume.radius_m.is_finite()
                    && volume
                        .start_xyz
                        .into_iter()
                        .chain(volume.end_xyz)
                        .chain(volume.focus_xyz)
                        .all(f32::is_finite),
                "invalid geometry probe volume {}",
                volume.id,
            );
            ensure!(
                (1..=3).contains(&volume.filter_mask()),
                "invalid filter mask on probe {}",
                volume.id
            );
        }
        if self.schema_version == DIAGNOSTIC_SCHEMA {
            ensure!(
                self.diagnostic_volumes.is_empty()
                    && self.controls.is_empty()
                    && self.tiles.is_empty(),
                "controls, diagnostic_volumes and tiles require manifest schema 2"
            );
            return Ok(());
        }
        let mut overlaps = BTreeMap::<u64, &Volume>::new();
        for volume in &self.volumes {
            ensure!(
                volume.filter_mask() == CANDIDATE_MASK,
                "route volume {} uses a diagnostic filter mask",
                volume.id
            );
            match volume.kind {
                Kind::Ray => anyhow::bail!("route volume {} is a diagnostic ray", volume.id),
                Kind::Overlap => {
                    ensure!(
                        volume.start_overlap_id.is_none(),
                        "overlap {} references a starting overlap",
                        volume.id
                    );
                    overlaps.insert(volume.id, volume);
                }
                Kind::Sweep => {
                    ensure!(
                        volume.segment.is_some()
                            && volume
                                .start_overlap_id
                                .and_then(|id| overlaps.get(&id))
                                .is_some_and(|start| start.start_xyz == volume.start_xyz
                                    && start.radius_m >= volume.radius_m),
                        "sweep {} needs a segment and a covering earlier starting overlap",
                        volume.id
                    );
                }
            }
            if let Some(segment) = &volume.segment {
                ensure!(
                    (0.0..segment.to_u).contains(&segment.from_u) && segment.to_u <= 1.0,
                    "invalid segment on route volume {}",
                    volume.id
                );
            }
        }
        let diagnostic = self
            .diagnostic_volumes
            .iter()
            .map(|volume| (volume.id, volume))
            .collect::<BTreeMap<_, _>>();
        let mut control_ids = BTreeSet::new();
        let mut control_kinds = BTreeSet::new();
        for control in &self.controls {
            control.validate(&diagnostic)?;
            ensure!(
                control_ids.insert(control.id),
                "duplicate control id {}",
                control.id
            );
            ensure!(
                control.kind == ControlKind::Stack || control_kinds.insert(control.kind),
                "duplicate control kind {:?}",
                control.kind
            );
        }
        let mut tile_ids = BTreeSet::new();
        for tile in &self.tiles {
            let [min_z, max_z] = tile.z_band_m;
            ensure!(
                tile_ids.insert(tile.id)
                    && tile
                        .min_xy
                        .into_iter()
                        .chain(tile.max_xy)
                        .chain(tile.z_band_m)
                        .all(f64::is_finite)
                    && tile
                        .min_xy
                        .into_iter()
                        .zip(tile.max_xy)
                        .all(|(min, max)| min < max)
                    && min_z < max_z,
                "duplicate or invalid tile {}",
                tile.id
            );
        }
        Ok(())
    }
}

impl Control {
    fn validate(&self, diagnostic: &BTreeMap<u64, &Volume>) -> Result<()> {
        use ControlKind::*;
        let (query_kind, count, hits) = match self.kind {
            Stack => (Some(Kind::Ray), 2, 2),
            OpenRoadFloor => (Some(Kind::Ray), 1, 1),
            ObstructedOverlap => (Some(Kind::Overlap), 1, 1),
            EmptyOverlap => (Some(Kind::Overlap), 1, 0),
            RadiusSweepHit | ObstructedSweepStart => (Some(Kind::Sweep), 1, 1),
            RadiusSweepMiss => (Some(Kind::Sweep), 1, 0),
            Unloaded => (None, 1, 0),
        };
        ensure!(
            self.probe_ids.len() == count
                && self
                    .probe_ids
                    .iter()
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .len()
                    == count
                && self.probe_ids.iter().all(|id| diagnostic
                    .get(id)
                    .is_some_and(|v| query_kind.is_none_or(|kind| v.kind == kind)))
                && self.expected_hits.len() == hits
                && self.expected_hits.iter().all(|hit| {
                    hit.xyz
                        .into_iter()
                        .chain(hit.normal_xyz)
                        .all(f64::is_finite)
                        && (0.99..=1.01).contains(
                            &hit.normal_xyz
                                .into_iter()
                                .map(|axis| axis * axis)
                                .sum::<f64>(),
                        )
                }),
            "invalid geometry control {}",
            self.id
        );
        Ok(())
    }
}

struct Pending {
    handle: u32,
    submitted_at: Instant,
    submitted_frame: u32,
    focus_xyz: [f32; 3],
    pending_polls: u32,
    spatial_at_submit: Option<trace::Spatial>,
    filter_mask: u32,
}

pub(crate) struct Probe {
    queries: Vec<Volume>,
    diagnostics: BufWriter<File>,
    settle_ms: u32,
    next: usize,
    focused_since: Option<Instant>,
    pending: Option<Pending>,
}

fn write_line(writer: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    Ok(())
}

fn write_unverified_volumes(
    writer: &mut impl Write,
    volumes: &[Volume],
    qualified: bool,
) -> Result<()> {
    for volume in volumes {
        let mut input = serde_json::to_value(volume)?;
        if qualified {
            let input = input.as_object_mut().expect("volume is an object");
            input.remove("focus_xyz");
            input.remove("filter_mask");
        }
        let mut row = json!({
            "event": "volume",
            "volume": input,
            "outcome": "unknown",
            "reason": "unverified_binding",
            "readiness": "unknown",
            "hit": null,
        });
        if qualified {
            row["tile_ids"] = json!([]);
        }
        write_line(writer, &row)?;
    }
    Ok(())
}

fn write_qualified_rows(writer: &mut impl Write, plan: &Plan) -> Result<()> {
    let queries = plan
        .diagnostic_volumes
        .iter()
        .map(|v| (v.id, v))
        .collect::<BTreeMap<_, _>>();
    for control in &plan.controls {
        use ControlKind::*;
        let (outcome, readiness) = match control.kind {
            Unloaded => ("unloaded", "unloaded"),
            EmptyOverlap | RadiusSweepMiss => ("miss", "verified"),
            _ => ("completed", "verified"),
        };
        let hits: Vec<_> = control.expected_hits.iter().map(|hit| {
            json!({"xyz": hit.xyz, "normal_xyz": hit.normal_xyz, "layer": "static_world"})
        }).collect();
        let mut row = json!({
            "event": "control",
            "id": control.id,
            "kind": control.kind,
            "expected": {"outcome": outcome, "readiness": readiness, "hits": hits},
            "observed": {"outcome": "unknown", "readiness": "unknown", "hits": []},
        });
        if matches!(control.kind, RadiusSweepHit | RadiusSweepMiss) {
            let query = queries[&control.probe_ids[0]];
            row["query"] = json!({
                "start_xyz": query.start_xyz, "end_xyz": query.end_xyz, "radius_m": query.radius_m,
            });
        }
        write_line(writer, &row)?;
    }
    for tile in &plan.tiles {
        write_line(
            writer,
            &json!({
                "event": "tile",
                "id": tile.id,
                "min_xy": tile.min_xy,
                "max_xy": tile.max_xy,
                "z_band_m": tile.z_band_m,
                "layer": "static_world",
                "complete": false,
            }),
        )?;
    }
    write_unverified_volumes(writer, plan.route_volumes(), true)
}

pub(crate) fn asked(settings: &Settings, info: &pengvin_pe::ImageInfo) -> Option<Probe> {
    let path = settings.geometry_probe.as_ref()?;
    match open(settings, path, info) {
        Ok(probe) => probe,
        Err(error) => {
            tracing::error!("geometry probe: {path}: {error:#}");
            None
        }
    }
}

fn open(settings: &Settings, path: &Path, info: &pengvin_pe::ImageInfo) -> Result<Option<Probe>> {
    let bytes = std::fs::read(path)?;
    let plan: Plan = serde_json::from_slice(&bytes)?;
    plan.validate()?;
    let configured_route_digest = match settings.script.as_ref().map(|script| &script.route) {
        Some(Route::Flight(route)) => match route.read() {
            Ok(text) => Some(crate::route::flight::benchmark_route_hash(text.as_bytes())),
            Err(error) => {
                tracing::warn!("geometry probe: could not read flight route {route}: {error}");
                None
            }
        },
        _ => None,
    };
    let candidate_requested = settings.geometry_probe_verify_candidates;
    let route_matches = configured_route_digest.as_deref() == Some(plan.route_digest.as_str());
    let output = path.with_extension("jsonl");
    let diagnostic_output = path.with_extension("diagnostics.jsonl");
    let mut ledger = create_ledger(&output)?;
    let title_build_id = format!(
        "pe-{:08x}-{:08x}-{}",
        info.timestamp,
        info.size_of_image,
        info.codeview.as_ref().map_or_else(
            || "no-codeview".to_owned(),
            pengvin_pe::CodeViewInfo::symbol_key
        )
    );
    let mut diagnostics = create_ledger(&diagnostic_output)?;
    write_line(
        &mut ledger,
        &json!({
            "event": "header",
            "schema_version": LEDGER_SCHEMA,
            "geometry_query_version": 1,
            "binding_state": "unverified_binding",
            "area_id": crate::flight_check::DENSE_CITY_AREA,
            "title_build_id": title_build_id,
            "route_digest": plan.route_digest,
            "configured_route_digest": configured_route_digest,
            "volume_count": plan.route_volumes().len(),
        }),
    )?;
    write_qualified_rows(&mut ledger, &plan)?;
    ledger.flush()?;
    write_line(
        &mut diagnostics,
        &json!({
            "event": "header",
            "schema_version": DIAGNOSTIC_SCHEMA,
            "geometry_query_version": 1,
            "area_id": crate::flight_check::DENSE_CITY_AREA,
            "title_build_id": title_build_id,
            "route_digest": plan.route_digest,
            "configured_route_digest": configured_route_digest,
            "plan_digest": blake3::hash(&bytes).to_hex().as_str(),
            "candidate_requested": candidate_requested,
            "volume_count": plan.queries().count(),
            "settle_ms": plan.settle_ms,
        }),
    )?;
    for query in plan.queries() {
        write_unverified_volumes(&mut diagnostics, std::slice::from_ref(query), false)?;
    }
    for control in &plan.controls {
        write_line(
            &mut diagnostics,
            &json!({
                "event": "control_probes", "control_id": control.id, "probe_ids": control.probe_ids,
            }),
        )?;
    }
    diagnostics.flush()?;
    tracing::info!(
        "geometry probe: wrote {} unknown route volumes to {} and {} diagnostic queries to {}",
        plan.route_volumes().len(),
        output.display(),
        plan.queries().count(),
        diagnostic_output.display()
    );
    if candidate_requested && !route_matches {
        tracing::warn!(
            "geometry probe: candidate calls require a flight matching the manifest route digest"
        );
    }
    let mut queries = plan.diagnostic_volumes;
    queries.extend(plan.volumes);
    Ok((candidate_requested && route_matches).then_some(Probe {
        queries,
        diagnostics,
        settle_ms: plan.settle_ms,
        next: 0,
        focused_since: None,
        pending: None,
    }))
}

fn create_ledger(path: &Path) -> Result<BufWriter<File>> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map(BufWriter::new)
        .with_context(|| format!("creating local ledger {}", path.display()))
}

impl Probe {
    pub(crate) fn tick(&mut self, frame: u32, natives: &Natives<'_>) {
        if let Err(error) = self.step(frame, natives) {
            tracing::error!("geometry probe: ending candidate observations: {error:#}");
            trace::finish_dispatch();
            self.next = self.queries.len();
        }
    }

    fn step(&mut self, frame: u32, natives: &Natives<'_>) -> Result<()> {
        let Some(volume) = self.queries.get(self.next) else {
            return Ok(());
        };
        let now = Instant::now();
        if let Some(pending) = &mut self.pending {
            let mut result = poll(natives, pending.handle);
            pending.pending_polls += u32::from(result.status == 1);
            let timed_out =
                result.status == 1 && now.duration_since(pending.submitted_at) >= POLL_LIMIT;
            if result.status == 1 && !timed_out {
                return Ok(());
            }
            result.dispatch = trace::finish_dispatch();
            result.spatial_at_poll = trace::spatial(natives.title_base(), volume);
            write_observation(
                &mut self.diagnostics,
                volume.id,
                frame,
                pending,
                result,
                timed_out,
            )?;
            self.pending = None;
            self.advance();
            if timed_out {
                self.next = self.queries.len();
            }
            return Ok(());
        }
        let Some(focus_xyz) = observed_focus(natives.title_base()).filter(|xyz| {
            xyz.iter()
                .zip(volume.focus_xyz)
                .all(|(&actual, planned)| (actual - planned).abs() <= FOCUS_TOLERANCE_M)
        }) else {
            self.focused_since = None;
            return Ok(());
        };
        let since = *self.focused_since.get_or_insert(now);
        if now.duration_since(since) < Duration::from_millis(u64::from(self.settle_ms)) {
            return Ok(());
        }
        let (native, mut args, argc) = candidate_args(volume);
        let spatial_at_submit = trace::spatial(natives.title_base(), volume);
        let handle = trace::submit(|| natives.call(native, &mut args, argc, 1).0[0] as u32);
        let pending = Pending {
            handle,
            submitted_at: now,
            submitted_frame: frame,
            focus_xyz,
            pending_polls: 0,
            spatial_at_submit,
            filter_mask: volume.filter_mask(),
        };
        if handle == 0 {
            write_observation(
                &mut self.diagnostics,
                volume.id,
                frame,
                &pending,
                Observation {
                    dispatch: trace::finish_dispatch(),
                    ..Observation::default()
                },
                false,
            )?;
            self.advance();
        } else {
            self.pending = Some(pending);
        }
        Ok(())
    }

    fn advance(&mut self) {
        self.next += 1;
        self.focused_since = None;
    }
}

fn observed_focus(base: usize) -> Option<[f32; 3]> {
    // SAFETY: the focus writer and the title image were fingerprinted before candidate calls were enabled.
    unsafe {
        (((base + FOCUS_STATE) as *const u32).read_volatile() == 2).then(|| {
            let position = (base + FOCUS_POSITION) as *const f32;
            std::array::from_fn(|i| position.add(i).read_volatile())
        })
    }
}

fn candidate_args(volume: &Volume) -> (Native, Cells, usize) {
    let pack_xy = |[x, y, _]: [f32; 3]| u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32);
    let mut cells = Cells([0; 16]);
    cells.0[..4].copy_from_slice(&[
        pack_xy(volume.start_xyz),
        u64::from(volume.start_xyz[2].to_bits()),
        pack_xy(volume.end_xyz),
        u64::from(volume.end_xyz[2].to_bits()),
    ]);
    match volume.kind {
        Kind::Ray => {
            cells.0[4] = u64::from(volume.filter_mask());
            cells.0[7] = CANDIDATE_OPTIONS;
            (Native::ProbeRay, cells, 8)
        }
        Kind::Sweep | Kind::Overlap => {
            cells.0[4] = u64::from(volume.radius_m.to_bits());
            cells.0[5] = u64::from(volume.filter_mask());
            cells.0[8] = CANDIDATE_OPTIONS;
            (Native::ProbeSweep, cells, 9)
        }
    }
}

#[derive(Default, Serialize)]
struct Observation {
    status: u32,
    raw_hit_flag: Option<bool>,
    xyz: Option<[f32; 3]>,
    normal_xyz: Option<[f32; 3]>,
    material: Option<u32>,
    collider: Option<[u64; 2]>,
    pre_registry: Option<trace::RawResult>,
    dispatch: Option<trace::Dispatch>,
    spatial_at_poll: Option<trace::Spatial>,
}

#[repr(C, align(16))]
struct Aligned<T>(T);

fn poll(natives: &Natives<'_>, handle: u32) -> Observation {
    let mut hit = u32::MAX;
    let mut xyz = Aligned([f32::NAN; 4]);
    let mut normal = Aligned([f32::NAN; 4]);
    let mut material = u32::MAX;
    let mut collider = Aligned([0u64; 2]);
    let mut args = Cells([0; 16]);
    args.0[..6].copy_from_slice(&[
        u64::from(handle),
        (&raw mut hit) as u64,
        (&raw mut xyz.0) as u64,
        (&raw mut normal.0) as u64,
        (&raw mut material) as u64,
        (&raw mut collider.0) as u64,
    ]);
    let (status, pre_registry) = trace::poll(handle, || {
        natives.call(Native::ProbeResult, &mut args, 6, 1).0[0] as u32
    });
    let finite_xyz = |[x, y, z, _]: [f32; 4]| {
        let xyz = [x, y, z];
        xyz.into_iter().all(f32::is_finite).then_some(xyz)
    };
    Observation {
        status,
        raw_hit_flag: match hit {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        xyz: finite_xyz(xyz.0),
        normal_xyz: finite_xyz(normal.0),
        material: (material != u32::MAX).then_some(material),
        collider: (collider.0 != [0; 2]).then_some(collider.0),
        pre_registry,
        ..Observation::default()
    }
}

fn write_observation(
    ledger: &mut impl Write,
    volume_id: u64,
    frame: u32,
    pending: &Pending,
    result: Observation,
    timed_out: bool,
) -> Result<()> {
    let state = match (timed_out, result.status) {
        (true, _) => "timeout",
        (false, 2) => "completed",
        (false, _) => "invalid",
    };
    write_line(
        ledger,
        &json!({
            "event": "candidate_observation",
            "volume_id": volume_id,
            "outcome": "unknown",
            "reason": "unverified_binding",
            "readiness": "unknown",
            "state": state,
            "frame_submitted": pending.submitted_frame,
            "frame_polled": frame,
            "pending_polls": pending.pending_polls,
            "observed_focus_xyz": pending.focus_xyz,
            "spatial_at_submit": pending.spatial_at_submit,
            "handle": pending.handle,
            "filter_mask": pending.filter_mask,
            "options": CANDIDATE_OPTIONS,
            "raw": result,
        }),
    )?;
    ledger.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(id: u64, kind: Kind) -> Volume {
        Volume {
            id,
            kind,
            start_xyz: [1.0, 2.0, 3.0],
            end_xyz: [4.0, 5.0, 6.0],
            radius_m: 0.0,
            focus_xyz: [1.0, 2.0, 3.0],
            segment: None,
            start_overlap_id: None,
            filter_mask: None,
        }
    }

    #[test]
    fn every_volume_without_a_verified_binding_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.json");
        let input = json!({
            "schema_version": 1,
            "route_digest": "0".repeat(64),
            "settle_ms": 500,
            "volumes": [volume(1, Kind::Ray), volume(2, Kind::Ray)],
        });
        std::fs::write(&path, input.to_string()).unwrap();
        let settings = Settings {
            geometry_probe: Some(pengvin_core::paths::Place::new(&path)),
            geometry_probe_verify_candidates: true,
            ..Settings::default()
        };
        let info = crate::teb_peb::tests::bare_info(Vec::new());
        assert!(asked(&settings, &info).is_none());
        let rows: Vec<Value> = std::fs::read_to_string(path.with_extension("diagnostics.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["volume_count"], 2);
        assert!(rows[0]["configured_route_digest"].is_null());
        for (row, id) in rows.iter().skip(1).zip([1, 2]) {
            assert_eq!(row["volume"]["id"], id);
            assert_eq!(row["outcome"], "unknown");
            assert_eq!(row["readiness"], "unknown");
            assert!(row["hit"].is_null());
        }
        let ledger: Value = serde_json::from_str(
            std::fs::read_to_string(path.with_extension("jsonl"))
                .unwrap()
                .trim(),
        )
        .unwrap();
        assert_eq!(ledger["schema_version"], 2);
        assert_eq!(ledger["binding_state"], "unverified_binding");
        assert_eq!(ledger["volume_count"], 0);
    }

    #[test]
    fn v2_ledger_keeps_control_queries_private_and_route_evidence_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.json");
        let route_path = dir.path().join("probe.flight");
        let route = "player 0 0 0\na 0 0 0 0 0 3\nb 20 0 0 0 0 20";
        std::fs::write(&route_path, route).unwrap();
        let mut start = volume(1, Kind::Overlap);
        start.end_xyz = start.start_xyz;
        start.radius_m = 4.0;
        let mut sweep = volume(2, Kind::Sweep);
        sweep.start_overlap_id = Some(1);
        sweep.radius_m = 3.5;
        sweep.segment = Some(Segment {
            leg: 0,
            from_u: 0.0,
            to_u: 1.0,
        });
        let mut control_sweep = volume(3, Kind::Sweep);
        control_sweep.radius_m = 0.5;
        let input = json!({
            "schema_version": 2,
            "route_digest": crate::route::flight::benchmark_route_hash(route.as_bytes()),
            "settle_ms": 500,
            "volumes": [start, sweep],
            "diagnostic_volumes": [control_sweep, volume(4, Kind::Ray)],
            "controls": [
                {"id": 10, "kind": "radius_sweep_miss", "probe_ids": [3], "expected_hits": []},
                {"id": 11, "kind": "unloaded", "probe_ids": [4], "expected_hits": []},
            ],
            "tiles": [{"id": 20, "min_xy": [0.0, 0.0], "max_xy": [10.0, 10.0], "z_band_m": [-5.0, 10.0]}],
        });
        std::fs::write(&path, input.to_string()).unwrap();
        let info = crate::teb_peb::tests::bare_info(Vec::new());
        assert!(open(&Settings::default(), &path, &info).unwrap().is_none());
        let ledger = path.with_extension("jsonl");
        let rows: Vec<Value> = std::fs::read_to_string(&ledger)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0]["volume_count"], 2);
        assert_eq!(rows[1]["query"]["radius_m"], 0.5);
        assert_eq!(rows[1]["expected"]["outcome"], "miss");
        assert_eq!(rows[2]["expected"]["readiness"], "unloaded");
        assert_eq!(rows[2]["observed"]["readiness"], "unknown");
        assert_eq!(rows[3]["layer"], "static_world");
        assert_eq!(rows[3]["complete"], false);
        assert_eq!(rows[4]["volume"]["id"], 1);
        assert_eq!(rows[5]["volume"]["segment"]["leg"], 0);
        assert_eq!(rows[5]["volume"]["start_overlap_id"], 1);
        assert_eq!(rows[5]["tile_ids"], json!([]));
        assert!(rows[5]["volume"].get("focus_xyz").is_none());
        let report = crate::flight_check::check_route(&route_path, Some(&ledger)).unwrap();
        assert!(matches!(
            report.clearance,
            crate::flight_check::ClearanceReport::NotShown {
                reason: crate::flight_check::ClearanceReason::IncompleteCoverage
            }
        ));
    }

    #[test]
    fn a_completed_candidate_cannot_become_a_certified_miss() {
        let mut bytes = Vec::new();
        let pending = Pending {
            handle: 42,
            submitted_at: Instant::now(),
            submitted_frame: 6,
            focus_xyz: [0.0; 3],
            pending_polls: 1,
            spatial_at_submit: None,
            filter_mask: CANDIDATE_MASK,
        };
        let observation = Observation {
            status: 2,
            raw_hit_flag: Some(false),
            ..Observation::default()
        };
        write_observation(&mut bytes, 1, 7, &pending, observation, false).unwrap();
        let row: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(row["outcome"], "unknown");
        assert_eq!(row["reason"], "unverified_binding");
        assert_eq!(row["state"], "completed");
        assert_eq!(row["pending_polls"], 1);
        assert_eq!(row["raw"]["raw_hit_flag"], false);
    }

    #[test]
    fn candidate_args_follow_the_disassembled_native_cells() {
        let mut volume = volume(1, Kind::Ray);
        let (native, ray, count) = candidate_args(&volume);
        assert_eq!(native, Native::ProbeRay);
        assert_eq!(count, 8);
        assert_eq!(
            ray.0[..8],
            [
                0x400000003f800000,
                0x40400000,
                0x40a0000040800000,
                0x40c00000,
                1,
                0,
                0,
                0
            ]
        );
        volume.kind = Kind::Sweep;
        volume.radius_m = 3.0;
        let (native, sweep, count) = candidate_args(&volume);
        assert_eq!(native, Native::ProbeSweep);
        assert_eq!(count, 9);
        assert_eq!(
            sweep.0[..9],
            [
                0x400000003f800000,
                0x40400000,
                0x40a0000040800000,
                0x40c00000,
                0x40400000,
                1,
                0,
                0,
                0
            ]
        );
    }
}
