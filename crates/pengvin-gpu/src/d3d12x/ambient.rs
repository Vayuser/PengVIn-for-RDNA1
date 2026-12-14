//! What the title's light buffers may hold, after the passes of the reference project (Leonida_v540,
//! `d3d12/crates/leonida-gpu/src/ambient.rs`).
//!
//! The title keeps the reflections of the frames before (`CS_UpdateHistory`), the light its air
//! scatters (`CS_AccumulateLocalLightInscatteringVolume`) and the light of its transparent surfaces
//! and particles (`CS_SpatialFilterAlpha`). A ray of its own that finds nothing leaves the sky's
//! light in them, so indoors a face's hair and eyes shine as if it stood outdoors and the dust of
//! the air is lit like snow. Right after each of those programs has run, its buffer is bounded by a
//! multiple of the light around: the mean of the light the visible surfaces send out
//! (`CS_CacheScreenSpaceRadiance`), kept in 64 x 36 cells. A reflection is pulled towards grey
//! first where one of its colours is more than twice as strong as its light (nothing the scene
//! lights does that; the sky of a miss and a stale history do).
//!
//! The diffuse light is the same story (`CS_ScreenProbes_TemporalResolve`): without good rays the
//! probes leave the sky's light indoors and, in tiles of the picture, what their memory held. Right
//! after that program the light is raised to an estimate, worked out from the frame: the cells' light
//! about every point, as a mean and a direction (first-order harmonics at 160 x 90 points), and what
//! the program left counts as far as it can be true: no more than a multiple of the estimate's light.
//!
//! The programs are known by their names in the title's shader containers, which a thread of our own
//! reads once (`start`); until it has, no dispatch is followed. The buffer of a role is the image at
//! the place of its program's descriptor table where the reference measured it: the title's own
//! record of the texture (a T#) as it lies in the heap, which the passes hand to the card as the
//! title's shaders do (`ambient::spv`).
//!
//! `PENGVIN_AMBIENT=<reflections>,<air>,<alpha>[,<light>[,<most>]]`: the first three, the caps as
//! multiples of the light around; the fourth, the share of the estimate the diffuse light is raised
//! to (0: the title's own; below zero: the light is only bounded by the estimate, its size the level);
//! the fifth, the most the title's own diffuse light may keep of the estimate's light (the
//! reference's launcher: `0.5,1.5,4,0.8,2`; with the title's rays finding something: `0.5,1.5,4,-1,2`). Unset, `off` or all `0`: nothing
//! runs.
//! `PENGVIN_AMBIENT_DUMP=<folder>`: a role's buffer is copied out at most every eight seconds, as
//! the title left it and as the passes left it, in files `ambient-<n>-<role>[-After]-<width>x<height>x
//! <depth>.f32` (three floats a texel) or `.u32` (a packed word a texel).

mod passes;
mod spv;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use crate::d3d12x::backend;
use crate::d3d12x::objects::{self, Bound};
use crate::d3d12x::shipped;
use passes::{gather, grab, green, guard, keep, mean, place, raise, volume};

/// Cells across, cells down, and at [`CELLS`] the slow mean of them all: the light around.
const CX: u32 = 64;
const CY: u32 = 36;
const CELLS: u32 = CX * CY;
const CELL_BYTES: usize = 4 << 20;
pub(crate) const CELLS_AT: usize = (1 << 37) - (128 << 20);
/// The points of the estimate of the diffuse light, in the cells' memory after them: 160 x 90, three
/// float4s a point.
const PX: u32 = 160;
const PY: u32 = 90;
pub(crate) const POINTS_AT: usize = CELLS_AT + (2 << 20);
/// Where a buffer is copied out: 48 MiB, three floats a texel of 1920 x 1080 and more. The second
/// half holds the copy made after the passes.
pub(crate) const GRAB_AT: usize = CELLS_AT + CELL_BYTES;
/// Run18b probe ring (env-gated): after GRAB block (48MiB), 4MiB, no overlap.
pub(crate) const R18B_RING_AT: usize = CELLS_AT + CELL_BYTES + (48 << 20);
pub(crate) const R18B_RING_BYTES: usize = 4 << 20;
pub(crate) const GRAB_HALF: usize = 24 << 20;
const GRAB_BYTES: usize = 2 * GRAB_HALF;
/// The share of the way the slow mean takes to the frame's (the reference's default: 25 frames).
pub(crate) const FOLLOW: f32 = 0.04;
const DUMP_EVERY: Duration = Duration::from_secs(8);
/// After a copy was recorded, this long passes before the card is waited for and the copy read.
const DUMP_SETTLE: Duration = Duration::from_millis(250);

/// A program of the title the passes follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Role {
    /// Keeps the light the visible surfaces send out.
    Radiance,
    /// Keeps the reflections of the frames before.
    Reflect,
    /// Adds the lamps' light to what the air scatters.
    Air,
    /// Filters the light of transparent surfaces and particles.
    Alpha,
    /// Resolves the diffuse light of the screen probes.
    Resolve,
}

/// How many roles there are.
pub(crate) const COUNT: usize = 5;

impl Role {
    /// The root parameter of the program's descriptor table, and the buffer's place in it, in dwords,
    /// where the reference measured them.
    pub(crate) fn at(self) -> (usize, u32) {
        match self {
            Role::Radiance => (1, 16),
            Role::Alpha => (1, 24),
            Role::Air => (1, 32),
            Role::Reflect => (1, 40),
            Role::Resolve => (1, 176),
        }
    }

    /// Whether the role's buffer is a volume of three dimensions (else an image of two).
    pub(crate) fn volume(self) -> bool {
        self == Role::Air || self == Role::Alpha
    }

    /// Whether the role's buffer keeps its light as packed 32-bit words (R9G9B9E5), as the title
    /// keeps the reflections and the diffuse light.
    pub(crate) fn packed(self) -> bool {
        self == Role::Reflect || self == Role::Resolve
    }

    /// The threads a side of a group of the role's pass.
    fn side(self) -> u32 {
        if self.volume() { 4 } else { 8 }
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// The reference's face programs by the hash of their source, as a pipeline of the title's is made
/// with it (`name_face_programs`, run 14): the face network's operations (matrix products and
/// reductions) and the two programs that rebuild a face's normals from its blend shapes. They use
/// shared memory past the size their header gives, so held to it ([`crate::d3d12x::pipeline`],
/// `options_for_stage`) their results are zeros: in the reference a cutscene's face drew only its
/// eyes and teeth. With `PENGVIN_FACE_LDS` set, theirs is left unbounded, as the reference's are.
const FACE_SOURCES: [&str; 25] = [
    "06f6413e4a4fc36742a4b37036177a0b", "c2aecd5a3f544e3474d689e30caeaeb1", "e3f2eef2226d49f2d6e3ea9d8a632000",
    "342b0d87cf95c4345ca7aa21827ba73a", "e09589d67725763f7606f63d24946090", "1abfe078c28bf8af0ffbab598d06402f",
    "7c8fd37f6a4f6c1b8194db7ff54d0f57", "b003d4e95a37df616f0b3357f93ddebb", "a13c8176c618675cfc08dbb53d80cf55",
    "ac791f92ac57d2c98f3daf138a9e1abc", "cd787dc0ed34755346f089b895693648", "7df1b41bdd0e16bdd0e5f5904a912aad",
    "3244fa8c958c832151b6ee4aedb5b8ac", "c21e112a2b8331266a6a9ad353b09853", "c7bf4447afa4ec06fd2d64e3c8cb01bd",
    "b233b514392e7522091f49c464217d93", "cdc6cf5898a331c7f700e708c0717d58", "6e8f35ae3f5b41777624845676707352",
    "162589577f766c88198a51392b5dbff5", "f901aef89548b45c03a9833eb1ef9964", "bc99d464bdd2c81f410163ea8c40f948",
    "7ad7eb4ef78abcdcab37e24ba8b5cb69", "c0ddde9a63b2ce3164f5b472272f2459", "85a0d61a4f2b58e43c34895c91785ae8",
    "c18c1a4262166eaa8024aa5c1c363781",
];

fn face_lds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_FACE_LDS").is_some())
}

thread_local! {
    /// The pipeline being made on this thread is one of theirs.
    static FACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the pipeline made from the shader of this source hash is to have its shared memory left
/// unbounded; said so until [`built`].
pub(crate) fn face(hash: Option<[u8; 16]>) -> bool {
    let found = face_lds() && hash.is_some_and(|hash| {
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        FACE_SOURCES.iter().any(|face| hex == *face)
    });
    FACE.with(|face| face.set(found));
    found
}

/// The pipeline is made: the next one is not one of theirs.
pub(crate) fn built() {
    FACE.with(|face| face.set(false));
}

/// Whether the pipeline being made is one of the face programs's.
pub(crate) fn face_now() -> bool {
    FACE.with(std::cell::Cell::get)
}

/// A role by its program's name in the container.
fn role_of_name(name: &str) -> Option<Role> {
    let has = |part: &str| name.contains(part);
    if has("CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has("CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has("CS_UpdateHistory") {
        Some(Role::Reflect)
    } else if has("CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if has("CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else {
        None
    }
}

/// The names looked for in the title's shader containers.
const WANTS: [&str; COUNT] = [
    "CS_CacheScreenSpaceRadiance",
    "CS_UpdateHistory",
    "CS_AccumulateLocalLightInscatteringVolume",
    "CS_SpatialFilterAlpha",
    "CS_ScreenProbes_TemporalResolve",
];

struct Set {
    reflect: f32,
    air: f32,
    alpha: f32,
    /// The share of the estimate the diffuse light is raised to (the reference's `LEONIDA_AMBIENT`).
    /// Below zero: the light is only bounded by the estimate, never raised to it (its size is the
    /// level): for a host where the title's own rays find something, and its own light is right
    /// where it is the lower.
    light: f32,
    /// The most the title's own diffuse light may keep of the estimate's light (`LEONIDA_AMBIENT_MOST`).
    most: f32,
    dump: Option<PathBuf>,
}

impl Set {
    fn cap(&self, role: Role) -> f32 {
        match role {
            Role::Reflect => self.reflect,
            Role::Air => self.air,
            Role::Alpha => self.alpha,
            Role::Radiance | Role::Resolve => 0.0,
        }
    }
}

fn set() -> Option<Arc<Set>> {
    static SET: OnceLock<Option<Arc<Set>>> = OnceLock::new();
    SET.get_or_init(|| {
        let raw = std::env::var("PENGVIN_AMBIENT").ok()?;
        let raw = raw.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("off") {
            return None;
        }
        let mut parts = raw.split([',', ' ']).map(str::trim).filter(|part| !part.is_empty());
        let mut value = |fallback: f32| {
            parts.next().and_then(|part| part.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(fallback)
        };
        let set = Set {
            reflect: value(0.5),
            air: value(1.5),
            alpha: value(4.0),
            light: value(0.8),
            most: value(2.0),
            dump: std::env::var_os("PENGVIN_AMBIENT_DUMP").map(Into::into),
        };
        (set.reflect > 0.0 || set.air > 0.0 || set.alpha > 0.0 || set.light != 0.0).then(|| Arc::new(set))
    })
    .clone()
}

static BROKEN: AtomicBool = AtomicBool::new(false);
/// Whether the light around was measured once: the estimate of the diffuse light has something to
/// begin with.
static KEPT: AtomicBool = AtomicBool::new(false);

/// The role's cap, as a multiple of the light around.
pub(crate) fn cap(role: Role) -> f32 {
    set().map_or(0.0, |set| set.cap(role))
}

/// The share of the estimate the diffuse light is raised to, and the most the title's own light may
/// keep of it.
pub(crate) fn light() -> (f32, f32) {
    set().map_or((0.0, 0.0), |set| (set.light.abs(), set.most))
}

/// The diffuse light is only bounded, never raised to the estimate.
pub(crate) fn bound_only() -> bool {
    set().is_some_and(|set| set.light < 0.0)
}

/// The light around was measured: from now on the diffuse light is raised.
pub(crate) fn kept_now() {
    KEPT.store(true, Ordering::Relaxed);
}

/// Whether the diffuse light is raised: asked for, and the light around measured once.
pub(crate) fn raising() -> bool {
    light().0 > 0.0 && KEPT.load(Ordering::Relaxed)
}

/// Whether the buffers are copied out as the title left them.
pub(crate) fn dumping() -> bool {
    set().is_some_and(|set| set.dump.is_some())
}

/// Diagnostic probe (Run 3): overwrite `CS_CacheScreenSpaceRadiance` with constant `(0, 2, 0)`.
pub(crate) fn green_radiance() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("PENGVIN_AMBIENT_GREEN_RADIANCE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes"))
    })
}

/// Diagnostic probe (Run 4): dump consecutive Resolve frames F0/F1 + history VA/CBVs + Resolve Srv inputs.
pub(crate) fn resolve_probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("PENGVIN_AMBIENT_RESOLVE_PROBE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "on" | "yes"))
    })
}

pub(crate) fn parse_record_raw(words: &[u32; 8]) -> Option<(View, u32)> {
    let (va, code, width, height, depth) = of_record(words)?;
    Some((View { va, width, height, depth, dxgi: dxgi_of(code) }, code))
}

/// The passes are on: asked for, and their memory could be made.
pub(crate) fn on() -> bool {
    set().is_some() && !BROKEN.load(Ordering::Relaxed)
}

fn lock<T>(held: &RwLock<Option<T>>) -> RwLockWriteGuard<'_, Option<T>> {
    held.write().unwrap_or_else(|e| e.into_inner())
}

fn read<T>(held: &RwLock<Option<T>>) -> RwLockReadGuard<'_, Option<T>> {
    held.read().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ProbeStage {
    Evaluate = 0,
    Inject = 1,
    Prefilter = 2,
    SpatialFilter = 3,
    Upscale = 4,
    Apply = 5,
}

impl ProbeStage {
    pub(crate) fn name(self) -> &'static str {
        match self {
            ProbeStage::Evaluate => "Evaluate",
            ProbeStage::Inject => "Inject",
            ProbeStage::Prefilter => "Prefilter",
            ProbeStage::SpatialFilter => "SpatialFilter",
            ProbeStage::Upscale => "Upscale",
            ProbeStage::Apply => "Apply",
        }
    }

    pub(crate) fn slots(self) -> &'static [u32] {
        match self {
            ProbeStage::Evaluate => &[64, 72, 40, 48, 56],
            ProbeStage::Inject => &[104, 112, 120, 640, 712, 744],
            ProbeStage::Prefilter => &[24, 32, 40, 48, 56, 64],
            ProbeStage::SpatialFilter => &[104, 112, 48, 56, 64, 72],
            ProbeStage::Upscale => &[80, 88, 96, 48, 56, 64, 72],
            ProbeStage::Apply => &[24, 32, 688, 752],
        }
    }
}

fn probe_stage_of_name(name: &str) -> Option<ProbeStage> {
    if name.contains("CS_ScreenProbes_EvaluateRayRequests") {
        Some(ProbeStage::Evaluate)
    } else if name.contains("CS_ScreenProbes_Inject") {
        Some(ProbeStage::Inject)
    } else if name.contains("CS_ScreenProbes_PrefilterRadianceMips") {
        Some(ProbeStage::Prefilter)
    } else if name.contains("CS_ScreenProbes_RadianceSpatialFilter") {
        Some(ProbeStage::SpatialFilter)
    } else if name.contains("CS_SpatialFilter") {
        Some(ProbeStage::SpatialFilter)
    } else if name.contains("CS_ScreenProbes_Upscale_") && !name.contains("PerProbeData") {
        Some(ProbeStage::Upscale)
    } else if name.contains("CS_ApplyProbeIrradiance") {
        Some(ProbeStage::Apply)
    } else {
        None
    }
}

const PROBE_WANTS: [&str; 7] = [
    "CS_ScreenProbes_EvaluateRayRequests",
    "CS_ScreenProbes_Inject",
    "CS_ScreenProbes_PrefilterRadianceMips",
    "CS_ScreenProbes_RadianceSpatialFilter",
    "CS_SpatialFilter",
    "CS_ScreenProbes_Upscale_",
    "CS_ApplyProbeIrradiance",
];

static ROLES: RwLock<Option<HashMap<u32, Role>>> = RwLock::new(None);
static PROBE_STAGES: RwLock<Option<HashMap<u32, ProbeStage>>> = RwLock::new(None);
static NAMES: RwLock<Option<HashMap<[u8; 16], String>>> = RwLock::new(None);
static WAITING: RwLock<Option<Vec<(u32, [u8; 16])>>> = RwLock::new(Some(Vec::new()));

pub(crate) fn probe_stage_of(program: u32) -> Option<ProbeStage> {
    read(&PROBE_STAGES).as_ref()?.get(&program).copied()
}

/// The role of the compute program of this id, if it keeps a light buffer and its name is known.
pub(crate) fn role_of(program: u32) -> Option<Role> {
    read(&ROLES).as_ref()?.get(&program).copied()
}

/// A compute pipeline of the title's database is made. Its program is named by the hash of its
/// shader's container, which the thread of [`start`] reads; until then the pair waits.
pub(crate) fn named(program: u32, hash: Option<[u8; 16]>) {
    let Some(hash) = hash else { return };
    if !on() {
        return;
    }
    if let Some(name) = read(&NAMES).as_ref().and_then(|names| names.get(&hash)).cloned() {
        if let Some(role) = role_of_name(&name) {
            static SAID: [std::sync::Once; COUNT] = [const { std::sync::Once::new() }; COUNT];
            SAID[role.index()].call_once(|| {
                tracing::info!(?role, program = format!("{program:08x}"), "AMBIENT: a program that keeps a light buffer is known by its source");
            });
            note_role(program, role);
        }
        if resolve_probe()
            && let Some(stage) = probe_stage_of_name(&name)
        {
            lock(&PROBE_STAGES).get_or_insert_with(Default::default).insert(program, stage);
        }
        return;
    }
    if let Some(waiting) = lock(&WAITING).as_mut() {
        waiting.push((program, hash));
    } else {
        static DROPPED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 100000 {
            tracing::info!(
                program = format!("{program:08x}"),
                hash = hash.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                "AMBIENT: a compute program created before start() is dropped by named()"
            );
        }
    }
}

fn note_role(program: u32, role: Role) {
    lock(&ROLES).get_or_insert_with(Default::default).insert(program, role);
}

/// Makes the passes' memory and starts the thread that finds the programs they follow.
pub(crate) fn start() {
    let Some(set) = set() else { return };
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let made =
            crate::um::own_at(CELLS_AT, CELL_BYTES).is_some() && crate::um::own_at(GRAB_AT, GRAB_BYTES).is_some();
            // Diagnostic (run83_r18b): probe ring alloc (env-gated).
            if std::env::var_os("PENGVIN_R18B_PROBE").is_some_and(|v| !v.is_empty() && v != "0") {
                let _ = crate::um::own_at(R18B_RING_AT, R18B_RING_BYTES);
                unsafe { std::ptr::write_bytes(R18B_RING_AT as *mut u8, 0, R18B_RING_BYTES) };
            }
        if !made {
            tracing::error!("AMBIENT: the memory of the light cells could not be made: the light buffers are not bounded");
            BROKEN.store(true, Ordering::Relaxed);
            return;
        }
        unsafe { std::ptr::write_bytes(CELLS_AT as *mut u8, 0, CELL_BYTES) };
        lock(&WAITING).get_or_insert_with(Default::default);
        tracing::info!(
            reflect = set.reflect,
            air = set.air,
            alpha = set.alpha,
            light = set.light,
            most = set.most,
            "AMBIENT: the light buffers are bounded after the title's programs"
        );
        if std::thread::Builder::new().name("ambient-scan".into()).spawn(scan).is_err() {
            tracing::warn!("AMBIENT: the thread that reads the shader containers could not start: no dispatch is followed");
            finish_scan(HashMap::new(), HashMap::new(), HashMap::new());
        }
    });
}

/// Reads the containers the roles' programs are named by, and their programs' ids.
fn scan() {
    let started = Instant::now();
    let mut names = HashMap::new();
    let mut roles = HashMap::<u32, Role>::new();
    let mut stages = HashMap::<u32, ProbeStage>::new();
    let mut found = Vec::new();
    let mut wants: Vec<&str> = WANTS.to_vec();
    if resolve_probe() {
        wants.extend_from_slice(&PROBE_WANTS);
    }
    let read = pengvin_core::paths::configured("game").map_or(Err("no game in config.toml".to_owned()), |game| {
        shipped::visit_named_containers_matching(&game, &wants, |name, container| {
            let Ok(container) = container else { return };
            if let Some(hash) = container
                .part(pengvin_shader::FourCC(*b"HASH"))
                .and_then(|part| part.data.get(4..20))
                .and_then(|hash| <[u8; 16]>::try_from(hash).ok())
            {
                names.entry(hash).or_insert_with(|| name.to_owned());
            }
            let role = role_of_name(name);
            let stage = if resolve_probe() { probe_stage_of_name(name) } else { None };
            if role.is_none() && stage.is_none() {
                return;
            }
            let Some(part) = pengvin_shader::selected_native_part(&container) else { return };
            let Ok(programs) = pengvin_shader::native_programs(part.data) else { return };
            for program in &programs {
                if program.stage == pengvin_shader::HwStage::Cs {
                    let id = pengvin_shader::spirv::program_id(&program.code);
                    if let Some(r) = role {
                        roles.insert(id, r);
                        found.push((r, id, program.code.len()));
                    }
                    if let Some(s) = stage {
                        stages.insert(id, s);
                    }
                }
            }
        })
    });
    found.sort_by_key(|(role, id, _)| (role.index(), *id));
    found.dedup();
    for (role, program, len) in found {
        tracing::info!(?role, program = format!("{program:08x}"), len, "AMBIENT: a program that keeps a light buffer is known by its code");
    }
    if resolve_probe() {
        // Production compute pipelines are built from fspx slices of the
        // shipped DB entries, whose program ids differ from the native
        // slices registered above; Upscale/Apply dispatches therefore
        // miss probe_stage_of and never capture. Register every slice
        // variant's id for stage containers (by source hash) as well.
        if let Some(game) = pengvin_core::paths::configured("game") {
            if let Ok(db) = shipped::Shipped::open(&game) {
                for k in 0..db.compute_count() {
                    let Ok(c) = db.compute(k) else { continue };
                    let Some(hash) = shipped::source_hash(c.meta) else { continue };
                    let Some(name) = names.get(&hash) else { continue };
                    let Some(stage) = probe_stage_of_name(name) else { continue };
                    for flags in [None, Some(0x0100_0000u32), Some(0x400), Some(0x800), Some(0xc00)] {
                        if let Ok(cs) = pengvin_shader::fspx_compute_slices(c.packet, c.hash, c.code, c.meta, flags) {
                            stages.insert(pengvin_shader::spirv::program_id(&cs.code), stage);
                        }
                    }
                }
            }
        }
    }
    match read {
        Ok(()) => tracing::info!(
            programs = roles.len(),
            ms = started.elapsed().as_millis() as u64,
            "AMBIENT: the programs that keep light buffers are known"
        ),
        Err(why) => {
            tracing::warn!(%why, "AMBIENT: the shader containers could not be read: no dispatch is followed")
        }
    }
    finish_scan(names, roles, stages);
    name_face_programs();
}

/// The reference's face programs (`shader_cache.rs` of Leonida_v540), by the first 16 hex of BLAKE3
/// of their containers: there their shared memory is left unbounded, for held to the size their
/// header gives, their results are zeros and a cutscene's face draws only its eyes and teeth.
const FACE_PROGRAMS: [&str; 25] = [
    "38a65783327c30b6", "60c4f9d76c3aed89", "3eed5349508763fb", "25c0eac2493ca478",
    "f8425d3c03df62a0", "44679bc29abcf17a", "d603b4c3b6505026", "3931481a3e2ff49f",
    "7031554d409c394f", "e72489e94f2e167a", "e52a6557e730c889", "c41ee78453b1eed8",
    "fcbb2e25040a325b", "24a83bd1f400880f", "6b1ec09dad51d662", "95efe597345a9e17",
    "e45172602f6280b6", "0709e8356abd9082", "e4576c6eca0f8ce3", "6831220e1ed5878f",
    "433e7b2c5496ceea", "7de0f9db96ddd295", "3d65925d7cd4a39a", "7ae4af7c4309b836",
    "e4a7e088c7780ce8",
];

/// With `PENGVIN_FACE_NAMES=<file>`: every container of the title's is digested as the reference
/// digests its shaders, and the face programs' are written there by name, with what this runtime
/// knows them by (the hash of their source, their programs' ids).
fn name_face_programs() {
    let Some(file) = std::env::var_os("PENGVIN_FACE_NAMES").map(PathBuf::from) else { return };
    let started = Instant::now();
    let mut rows = Vec::new();
    let mut seen = 0;
    let read = pengvin_core::paths::configured("game").map_or(Err("no game in config.toml".to_owned()), |game| {
        shipped::visit_containers_as_bytes(&game, "", None, &mut |name, bytes| {
            seen += 1;
            let digest = blake3::hash(bytes).to_hex();
            let Some(face) = FACE_PROGRAMS.iter().find(|face| digest.starts_with(*face)) else { return };
            let Ok(container) = pengvin_shader::Container::parse(bytes) else { return };
            let source = container
                .part(pengvin_shader::FourCC(*b"HASH"))
                .and_then(|part| part.data.get(4..20))
                .map(|hash| hash.iter().map(|b| format!("{b:02x}")).collect::<String>())
                .unwrap_or_default();
            let programs = pengvin_shader::selected_native_part(&container)
                .and_then(|part| pengvin_shader::native_programs(part.data).ok())
                .unwrap_or_default()
                .iter()
                .map(|program| format!("{:?}:{:08x}", program.stage, pengvin_shader::spirv::program_id(&program.code)))
                .collect::<Vec<_>>()
                .join(" ");
            rows.push(format!("{face}\t{name}\t{source}\t{programs}"));
        }, |_, _| ())
    });
    match read {
        Ok(()) => tracing::info!(
            containers = seen,
            faces = rows.len(),
            ms = started.elapsed().as_millis() as u64,
            "AMBIENT: the containers are digested as the reference digests its shaders"
        ),
        Err(why) => tracing::warn!(%why, "AMBIENT: the containers could not be digested"),
    }
    let _ = std::fs::write(&file, rows.join("\n") + "\n");
}

fn finish_scan(
    names: HashMap<[u8; 16], String>,
    roles: HashMap<u32, Role>,
    mut stages: HashMap<u32, ProbeStage>,
) {
    let waiting = lock(&WAITING).take().unwrap_or_default();
    let mut roles = roles;
    for (program, hash) in waiting {
        if let Some(name) = names.get(&hash) {
            if let Some(role) = role_of_name(name) {
                roles.insert(program, role);
            }
            if resolve_probe()
                && let Some(stage) = probe_stage_of_name(name)
            {
                stages.insert(program, stage);
            }
        }
    }
    *lock(&NAMES) = Some(names);
    lock(&ROLES).get_or_insert_with(Default::default).extend(roles);
    if resolve_probe() {
        lock(&PROBE_STAGES).get_or_insert_with(Default::default).extend(stages);
    }
}

/// A buffer a dispatch may write: the texture behind the record the title binds there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct View {
    /// The address of the texture (what the runtime tracks it by).
    pub va: u64,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The texture's format (DXGI).
    pub dxgi: u32,
}

/// A record of the title's, as the runtime's own encoder writes one (`descriptors::native::
/// encode_offline_image_tsharp`): the texture's address over the first two words, the width's low
/// bits and the format in the second, the width and the height in the third, the depth in the fifth.
/// The size the card takes the texture for, with the address and the format's code.
fn of_record(words: &[u32; 8]) -> Option<(u64, u32, u32, u32, u32)> {
    let width = (((words[2] & 0xFFF) << 2) | (words[1] >> 30)).checked_add(1)?;
    let height = ((words[2] >> 14) & 0x3FFF).checked_add(1)?;
    let depth = (words[4] & 0x1FFF).checked_add(1)?;
    let sane = (1..=16384).contains(&width) && (1..=16384).contains(&height) && (1..=8192).contains(&depth);
    sane.then(|| (u64::from(words[0]) << 8, (words[1] >> 20) & 0x1FF, width, height, depth))
}

/// The format (DXGI) the runtime's record names by `code`.
fn dxgi_of(code: u32) -> u32 {
    (1..=130u32).find(|&dxgi| crate::d3d12x::backend::dxgi_to_vk_format(dxgi) & 0x1FF == code).unwrap_or(0)
}

/// The buffer of a role behind a console descriptor of the title's (a T#, as it lies in the heap):
/// the size its record gives the texture. The record itself goes to the card in the passes, as the
/// title's programs give it.
pub(crate) fn tsharp_buffer(words: &[u32; 8], role: Role) -> Option<View> {
    static MISSED: [std::sync::Once; COUNT] = [const { std::sync::Once::new() }; COUNT];
    static REACHED: [std::sync::Once; COUNT] = [const { std::sync::Once::new() }; COUNT];
    let missed = |why: &str| {
        MISSED[role.index()].call_once(|| {
            tracing::warn!(
                ?role,
                words = words.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "),
                why,
                "AMBIENT: the texture behind one of the title's own descriptors is not reached: it is left as the title keeps it"
            );
        });
    };
    if words.iter().all(|&w| w == 0) {
        missed("the descriptor is empty");
        return None;
    }
    let Some((va, code, width, height, depth)) = of_record(words) else {
        missed("the size its record gives is not a texture's");
        return None;
    };
    let view = View { va, width, height, depth, dxgi: dxgi_of(code) };
    REACHED[role.index()].call_once(|| {
        // What the runtime keeps of the texture by this address, where it does: to compare with the record.
        let known = crate::d3d12x::textures::tracked_spanning(va).map(|(at, res)| {
            format!("{at:#x}: dxgi {} {}x{}x{}", res.format, res.width, res.height, res.depth_or_array_size)
        });
        tracing::info!(
            ?role,
            words = words.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "),
            va = format!("{va:#x}"),
            code,
            dxgi = view.dxgi,
            width,
            height,
            depth,
            known = known.unwrap_or_default(),
            "AMBIENT: the buffer is the texture behind one of the title's own descriptors"
        );
    });
    Some(view)
}

/// What a pass takes: its push constants.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Args {
    /// The texture's record, as the title's program binds it.
    pub sharp: [u32; 8],
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The cells.
    pub cells: u64,
    /// Where a copy of the buffer goes.
    pub out: u64,
    /// The cap, as a multiple of the light around.
    pub cap: f32,
    /// The share of the way the slow mean takes.
    pub follow: f32,
    /// The share of the estimate the diffuse light is raised to.
    pub level: f32,
    /// The most the title's own diffuse light may keep of the estimate's light.
    pub most: f32,
    /// The points of the estimate.
    pub points: u64,
}

/// The passes. Each is built once for every role it runs for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Pass {
    /// The radiance image to the cells.
    Keep,
    /// The cells' mean.
    Mean,
    /// The reflections bounded.
    Guard,
    /// A volume's light bounded.
    Volume,
    /// Where the cells lie.
    Place,
    /// The cells' light about the points.
    Gather,
    /// The diffuse light raised to the estimate and bounded.
    Raise,
    /// The diffuse light bounded by the estimate only.
    Bound,
    /// Overwrite radiance image with constant `(0, 2, 0)` for feedback probe.
    Green,
    /// The buffer copied out.
    Grab,
}

static PASSES: RwLock<Option<HashMap<(Pass, Role), Arc<Bound>>>> = RwLock::new(None);

/// The pass's stage object as it runs for the role.
pub(crate) fn bound(pass: Pass, role: Role) -> Option<Arc<Bound>> {
    let vk = backend::get()?;
    let key = (pass, role);
    if let Some(found) = read(&PASSES).as_ref().and_then(|passes| passes.get(&key)) {
        return Some(Arc::clone(found));
    }
    let code = words(pass, role);
    // With `PENGVIN_AMBIENT_SPV=<folder>`, the pass's SPIR-V is written there before the card takes it.
    if let Some(folder) = std::env::var_os("PENGVIN_AMBIENT_SPV") {
        let path = std::path::Path::new(&folder).join(format!("{pass:?}-{role:?}.spv"));
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let _ = std::fs::write(path, bytes);
    }
    let made = objects::internal_compute(vk, &code)
        .inspect_err(|why| tracing::error!(%why, ?pass, ?role, "AMBIENT: a pass's stage object could not be made"))
        .ok()?;
    lock(&PASSES).get_or_insert_with(Default::default).insert(key, Arc::clone(&made));
    Some(made)
}

/// The pass's SPIR-V as it runs for the role.
fn words(pass: Pass, role: Role) -> Vec<u32> {
    match pass {
        Pass::Keep => keep(),
        Pass::Mean => mean(),
        Pass::Guard => guard(),
        Pass::Volume => volume(),
        Pass::Place => place(),
        Pass::Gather => gather(),
        Pass::Raise => raise(false),
        Pass::Bound => raise(true),
        Pass::Green => green(),
        Pass::Grab => grab(role.volume(), role.packed()),
    }
}

/// The groups the role's pass runs in over the buffer.
pub(crate) fn groups(role: Role, view: &View) -> [u32; 3] {
    let side = role.side();
    let depth = if role.volume() { view.depth.div_ceil(side) } else { 1 };
    [view.width.div_ceil(side), view.height.div_ceil(side), depth.max(1)]
}

// A copied-out buffer: what it holds, and where it goes.
#[derive(Clone, Copy)]
struct Pending {
    role: Role,
    width: u32,
    height: u32,
    depth: u32,
    packed: bool,
    count: u32,
    at: Instant,
    srv_slot: Option<(&'static str, u32, u64)>,
}

#[derive(Clone, Copy)]
struct PairPending {
    seq: u32,
    width: u32,
    height: u32,
    packed: bool,
    stage: u8, // 1 = F0 grabbed, 2 = F1 grabbed
    at: Instant,
}

static PAIR_PENDING: RwLock<Option<PairPending>> = RwLock::new(None);
static PAIR_NEXT_MS: AtomicU64 = AtomicU64::new(0);
static PAIR_SEQ: AtomicU64 = AtomicU64::new(0);
static SRV_NEXT_MS: AtomicU64 = AtomicU64::new(0);
static SRV_CURSOR: AtomicU64 = AtomicU64::new(0);
static TURN_CURSOR: AtomicU64 = AtomicU64::new(0);
static STAGE_CURSORS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static RADIANCE_GRABBED_ONCE: AtomicBool = AtomicBool::new(false);
static STAGE_LOG_DORM: [AtomicBool; 6] = [const { AtomicBool::new(false) }; 6];
static STAGE_LOG_EARLY: [AtomicBool; 6] = [const { AtomicBool::new(false) }; 6];

pub(crate) fn probe_radiance_once_due() -> bool {
    if read(&PAIR_PENDING).is_some() || read(&PENDING).is_some() {
        return false;
    }
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if now < 10_000 {
        return false;
    }
    !RADIANCE_GRABBED_ONCE.swap(true, Ordering::Relaxed)
}

pub(crate) fn probe_log_due(stage: ProbeStage) -> Option<&'static str> {
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let idx = stage as usize;
    if now >= 115_000 {
        if !STAGE_LOG_DORM[idx].swap(true, Ordering::Relaxed) {
            return Some("dorm");
        }
    } else if now >= 12_000 && !STAGE_LOG_EARLY[idx].swap(true, Ordering::Relaxed) {
        return Some("early");
    }
    None
}

pub(crate) fn probe_stage_step(stage: ProbeStage) -> Option<usize> {
    if read(&PAIR_PENDING).is_some() || read(&PENDING).is_some() {
        return None;
    }
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let next_srv = SRV_NEXT_MS.load(Ordering::Relaxed);
    if now < 13_500 || now < next_srv {
        return None;
    }
    // 7-way turn rotation: 0..5 = ProbeStage, 6 = Resolve SRVs (focus slots)
    let turn = (TURN_CURSOR.load(Ordering::Relaxed) % 7) as usize;
    if turn != stage as usize {
        // Fallback: if Resolve/other stage isn't firing for >2.5s, allow advance
        if now < next_srv + 2_500 {
            return None;
        }
    }
    TURN_CURSOR.fetch_add(1, Ordering::Relaxed);
    SRV_NEXT_MS.store(now + 650, Ordering::Relaxed);
    let idx = STAGE_CURSORS[stage as usize].fetch_add(1, Ordering::Relaxed) as usize;
    Some(idx)
}

pub(crate) fn resolve_probe_step() -> (bool, bool, usize, u32) {
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let cur = *read(&PAIR_PENDING);
    if let Some(p) = cur {
        if p.stage == 1 {
            return (true, true, 0, p.seq);
        }
        return (false, false, 0, 0);
    }
    if read(&PENDING).is_some() {
        return (false, false, 0, 0);
    }
    let next_pair = PAIR_NEXT_MS.load(Ordering::Relaxed);
    if now >= next_pair && now >= 12_000 {
        let seq = PAIR_SEQ.fetch_add(1, Ordering::Relaxed) as u32 + 1;
        PAIR_NEXT_MS.store(now + 22_000, Ordering::Relaxed);
        return (true, false, 0, seq);
    }
    let next_srv = SRV_NEXT_MS.load(Ordering::Relaxed);
    if now >= next_srv && now >= 13_500 {
        let turn = (TURN_CURSOR.load(Ordering::Relaxed) % 7) as usize;
        if turn == 6 || now >= next_srv + 2_500 {
            TURN_CURSOR.fetch_add(1, Ordering::Relaxed);
            SRV_NEXT_MS.store(now + 650, Ordering::Relaxed);
            let idx = SRV_CURSOR.fetch_add(1, Ordering::Relaxed) as usize;
            return (false, false, idx + 1, 0);
        }
    }
    (false, false, 0, 0)
}

pub(crate) fn resolve_pair_f0(seq: u32, view: &View) {
    *lock(&PAIR_PENDING) = Some(PairPending {
        seq,
        width: view.width,
        height: view.height,
        packed: Role::Resolve.packed(),
        stage: 1,
        at: Instant::now(),
    });
}

pub(crate) fn resolve_pair_f1() {
    let mut g = lock(&PAIR_PENDING);
    if let Some(p) = g.as_mut() {
        p.stage = 2;
        p.at = Instant::now();
    }
}

pub(crate) fn resolve_srv_grabbed(tag: &'static str, slot_off: u32, va: u64, view: &View, packed: bool) {
    let count = GRABS.fetch_add(1, Ordering::Relaxed) + 1;
    *lock(&PENDING) = Some(Pending {
        role: Role::Resolve,
        width: view.width,
        height: view.height,
        depth: 1,
        packed,
        count: count as u32,
        at: Instant::now(),
        srv_slot: Some((tag, slot_off, va)),
    });
}

static START: OnceLock<Instant> = OnceLock::new();
static LAST_GRAB: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
static GRABS: AtomicU64 = AtomicU64::new(0);
static PENDING: RwLock<Option<Pending>> = RwLock::new(None);

/// Whether the role's buffer is copied out at this dispatch: at most every [`DUMP_EVERY`], each
/// role in its own stretch of that time (no copy lands over another before it is written out).
pub(crate) fn grab_due(role: Role) -> bool {
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let every = DUMP_EVERY.as_millis() as u64;
    let stretch = every / COUNT as u64;
    if stretch == 0 || now / stretch % COUNT as u64 != role.index() as u64 {
        return false;
    }
    let last = LAST_GRAB[role.index()].load(Ordering::Relaxed);
    if now.saturating_sub(last) < every {
        return false;
    }
    LAST_GRAB[role.index()].store(now, Ordering::Relaxed);
    true
}

/// A copy of the role's buffer was recorded; it is written out by [`report`].
pub(crate) fn grabbed(role: Role, view: &View) {
    let count = GRABS.fetch_add(1, Ordering::Relaxed) + 1;
    *lock(&PENDING) = Some(Pending {
        role,
        width: view.width,
        height: view.height,
        depth: view.depth,
        packed: role.packed(),
        count: count as u32,
        at: Instant::now(),
        srv_slot: None,
    });
}

/// Once a frame, at the present: the buffer copied out last is written to its file.
pub(crate) fn report() {
    let pair = {
        let mut g = lock(&PAIR_PENDING);
        match g.as_ref().filter(|p| p.stage == 2 && p.at.elapsed() >= DUMP_SETTLE) {
            Some(ready) => {
                let copy = *ready;
                *g = None;
                Some(copy)
            }
            None => None,
        }
    };
    if let Some(pair) = pair {
        if let Some(folder) = set().and_then(|set| set.dump.clone()) {
            if let Err(why) = crate::vk::VkContext::global().and_then(|ctx| ctx.wait_idle()) {
                tracing::warn!(?why, "AMBIENT: pair wait_idle failed");
            } else {
                let texel = if pair.packed { 4usize } else { 12 };
                let texels = pair.width as usize * pair.height as usize;
                if let Some(bytes) = texels.checked_mul(texel).filter(|b| *b <= GRAB_HALF) {
                    for (at, tag) in [(GRAB_AT, "F0"), (GRAB_AT + GRAB_HALF, "F1")] {
                        let path = folder.join(format!(
                            "resolve-pair-{:02}-{tag}-{}x{}x1.{}",
                            pair.seq, pair.width, pair.height, if pair.packed { "u32" } else { "f32" }
                        ));
                        let data = unsafe { std::slice::from_raw_parts(at as *const u8, bytes) };
                        let _ = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, data));
                        tracing::info!(path = %path.display(), bytes, "AMBIENT: a light buffer is copied out");
                    }
                }
            }
        }
    }
    let pending = {
        let pending = lock(&PENDING);
        match pending.as_ref().filter(|p| p.at.elapsed() >= DUMP_SETTLE) {
            Some(ready) => *ready,
            None => return,
        }
    };
    *lock(&PENDING) = None;
    let Some(folder) = set().and_then(|set| set.dump.clone()) else { return };
    if let Err(why) = crate::vk::VkContext::global().and_then(|ctx| ctx.wait_idle()) {
        tracing::warn!(?why, "AMBIENT: the card could not be waited for: a buffer is not copied out");
        return;
    }
    let texel = if pending.packed { 4usize } else { 12 };
    let texels = pending.width as usize * pending.height as usize * pending.depth as usize;
    let Some(bytes) = texels.checked_mul(texel).filter(|bytes| *bytes <= GRAB_HALF) else {
        tracing::warn!(role = ?pending.role, texels, "AMBIENT: a buffer is too large to copy out");
        return;
    };
    if let Some((tag, slot_off, va)) = pending.srv_slot {
        let path = folder.join(format!(
            "probe-{}-{:02}-slot{:03}-va{:x}-{}x{}x1.{}",
            tag,
            pending.count,
            slot_off,
            va,
            pending.width,
            pending.height,
            if pending.packed { "u32" } else { "f32" }
        ));
        let data = unsafe { std::slice::from_raw_parts(GRAB_AT as *const u8, bytes) };
        match std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, data)) {
            Ok(()) => tracing::info!(path = %path.display(), bytes, "AMBIENT: a light buffer is copied out"),
            Err(why) => tracing::warn!(%why, path = %path.display(), "AMBIENT: a light buffer could not be written"),
        }
        return;
    }
    // The buffer as the title left it, and as the passes left it.
    for (at, state) in [(GRAB_AT, ""), (GRAB_AT + GRAB_HALF, "After")] {
        let path = folder.join(format!(
            "ambient-{:02}-{:?}{state}-{}x{}x{}.{}",
            pending.count,
            pending.role,
            pending.width,
            pending.height,
            pending.depth,
            if pending.packed { "u32" } else { "f32" }
        ));
        let data = unsafe { std::slice::from_raw_parts(at as *const u8, bytes) };
        match std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, data)) {
            Ok(()) => tracing::info!(path = %path.display(), bytes, "AMBIENT: a light buffer is copied out"),
            Err(why) => tracing::warn!(%why, path = %path.display(), "AMBIENT: a light buffer could not be written"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pass's SPIR-V is written where `PENGVIN_AMBIENT_SPV` names, to be checked by `spirv-val`.
    #[test]
    #[ignore]
    fn writes_its_passes() {
        let Ok(folder) = std::env::var("PENGVIN_AMBIENT_SPV") else {
            return;
        };
        for (pass, role) in [
            (Pass::Keep, Role::Radiance),
            (Pass::Mean, Role::Radiance),
            (Pass::Guard, Role::Reflect),
            (Pass::Volume, Role::Air),
            (Pass::Volume, Role::Alpha),
            (Pass::Grab, Role::Radiance),
            (Pass::Grab, Role::Reflect),
            (Pass::Grab, Role::Resolve),
            (Pass::Grab, Role::Air),
            (Pass::Grab, Role::Alpha),
            (Pass::Place, Role::Resolve),
            (Pass::Gather, Role::Resolve),
            (Pass::Raise, Role::Resolve),
            (Pass::Bound, Role::Resolve),
            (Pass::Green, Role::Radiance),
        ] {
            let words = words(pass, role);
            let path = std::path::Path::new(&folder).join(format!("{pass:?}-{role:?}.spv"));
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            std::fs::write(&path, bytes).unwrap();
            println!("{} {:?} {:?} {} words", path.display(), pass, role, words.len());
        }
    }
}
