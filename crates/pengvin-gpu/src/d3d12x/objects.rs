use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use std::sync::{Arc, OnceLock, Weak};
use pengvin_probe::{Condvar, Mutex};

use super::backend::{
    self, ShaderCode, ShaderObjectDesc, StageSubgroups, VK_NULL_HANDLE, VK_SHADER_STAGE_COMPUTE_BIT,
    VK_SHADER_STAGE_FRAGMENT_BIT, VK_SHADER_STAGE_GEOMETRY_BIT, VK_SHADER_STAGE_MESH_BIT_EXT,
    VK_SHADER_STAGE_TASK_BIT_EXT, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,
    VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT, VK_SHADER_STAGE_VERTEX_BIT,
};
use crate::vk::ffi::{VK_SHADER_CREATE_NO_TASK_SHADER_BIT_EXT, VkCommandBuffer, VkShaderEXT};

const GRAPHICS_STAGES: [u32; 7] = [
    VK_SHADER_STAGE_VERTEX_BIT,
    VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,
    VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT,
    VK_SHADER_STAGE_GEOMETRY_BIT,
    VK_SHADER_STAGE_FRAGMENT_BIT,
    VK_SHADER_STAGE_TASK_BIT_EXT,
    VK_SHADER_STAGE_MESH_BIT_EXT,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Link {
    pub next_stage: u32,
    pub flags: u32,
}

/// A vertex stage names the stage that takes its output, since the driver compiles it for that
/// one: the tessellation control or geometry stage of the set, else the pixel stage, as does every
/// stage in front of the rasteriser with no pixel stage in the set. A task stage names the mesh
pub(crate) fn links(stages: &[u32]) -> Vec<Link> {
    let has = |bit: u32| stages.contains(&bit);
    let first_of = |later: &[u32]| later.iter().copied().find(|&b| has(b)).unwrap_or(VK_SHADER_STAGE_FRAGMENT_BIT);
    stages
        .iter()
        .map(|&stage| match stage {
            VK_SHADER_STAGE_VERTEX_BIT => Link {
                next_stage: first_of(&[VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT, VK_SHADER_STAGE_GEOMETRY_BIT]),
                flags: 0,
            },
            VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT => {
                Link { next_stage: VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT, flags: 0 }
            }
            VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT => {
                Link { next_stage: first_of(&[VK_SHADER_STAGE_GEOMETRY_BIT]), flags: 0 }
            }
            VK_SHADER_STAGE_GEOMETRY_BIT => Link { next_stage: VK_SHADER_STAGE_FRAGMENT_BIT, flags: 0 },
            VK_SHADER_STAGE_TASK_BIT_EXT => Link { next_stage: VK_SHADER_STAGE_MESH_BIT_EXT, flags: 0 },
            VK_SHADER_STAGE_MESH_BIT_EXT => Link {
                next_stage: VK_SHADER_STAGE_FRAGMENT_BIT,
                flags: if has(VK_SHADER_STAGE_TASK_BIT_EXT) { 0 } else { VK_SHADER_CREATE_NO_TASK_SHADER_BIT_EXT },
            },
            _ => Link::default(),
        })
        .collect()
}

pub(crate) fn object_key(
    translation: &[u8; 32],
    stage: u32,
    next_stage: u32,
    flags: u32,
    required_subgroup_size: Option<u32>,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"d33-object");
    hasher.update(translation);
    for word in [stage, next_stage, flags, required_subgroup_size.unwrap_or(0)] {
        hasher.update(&word.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

/// Translator epoch salted into the SPIR-V cache key: bump whenever
/// translator semantics change in a way that must not reuse stored
/// translations. Epoch 1 = post-b1278da exec-dst direct store; entries
/// keyed before the bump miss because their keys lack this salt.
pub(crate) const TRANSLATOR_EPOCH: u32 = 1;

pub(crate) fn spirv_object_key(
    words: &[u32],
    stage: u32,
    next_stage: u32,
    flags: u32,
    required_subgroup_size: Option<u32>,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"d33-spirv-object");
    hasher.update(&TRANSLATOR_EPOCH.to_le_bytes());
    for &word in words {
        hasher.update(&word.to_le_bytes());
    }
    for word in [stage, next_stage, flags, required_subgroup_size.unwrap_or(0)] {
        hasher.update(&word.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

/// The translation key of the geometry stage of ours that draws a rect list where the card has
/// none: it is generated from the vertex stage's SPIR-V and the pixel stage's reads, so it is
/// another stage for another of either. Its object's key is [`object_key`] of this.
pub(crate) fn rect_translation_key(vertex: &[u8; 32], pixel: &[u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"d33-rect");
    hasher.update(vertex);
    hasher.update(pixel);
    *hasher.finalize().as_bytes()
}

/// Serials of the objects made, from 1: never one twice, where a driver's handle can be.
static SERIAL: AtomicU64 = AtomicU64::new(1);

/// `PENGVIN_PSO_WAIT_TRACE=1`: one `pso_ask` line per stage-object ask, with monotonic
/// microsecond timestamps of the ask, its queueing for the producer, the producer's start and
/// the object's making, and the wait's release. Off by default: unset, none of this runs.
fn wait_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("PENGVIN_PSO_WAIT_TRACE").is_ok_and(|v| v.trim() == "1"))
}

/// Microseconds since the first traced event: monotonic, one clock for every thread.
fn trace_us() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// The traced asks, from 1.
static ASK_SERIAL: AtomicU64 = AtomicU64::new(1);

/// What an ask that waits on another thread's make reads once it is released.
struct Making {
    /// When the producer began making the object.
    dequeued_us: AtomicU64,
    /// When the object was ready (published, before the waiters were told).
    made_us: AtomicU64,
    /// The name of the thread that made it.
    thread: OnceLock<String>,
}

/// A segment between two traced instants: its length in microseconds, or `invalid`
/// where a timestamp was never recorded (0) or the two are out of order, so a
/// segment is never printed negative.
fn trace_segment(from: u64, to: u64) -> String {
    if from == 0 || to < from {
        "invalid".to_string()
    } else {
        (to - from).to_string()
    }
}

fn trace_ask(
    ask: u64,
    stage: u32,
    key: &[u8; 32],
    ask_us: u64,
    queued: &Option<(u64, Arc<Making>)>,
    own: Option<&Making>,
    signal_us: u64,
    outcome: &str,
) {
    let (queue_in_us, making) = match queued {
        Some((at, making)) => (*at, Some(making.as_ref())),
        None => (ask_us, own),
    };
    let (dequeue_us, made_us, producer) = making.map_or((0, 0, None), |m| {
        (m.dequeued_us.load(Ordering::Relaxed), m.made_us.load(Ordering::Relaxed), m.thread.get().cloned())
    });
    let program = key[..4].iter().fold(0u32, |word, &byte| word << 8 | byte as u32);
    tracing::info!(
        ask,
        stage = format_args!("{stage:#x}"),
        program = format_args!("{program:08x}"),
        ask_us,
        queue_in_us,
        dequeue_us,
        made_us,
        signal_us,
        enqueue_us = %queue_in_us.saturating_sub(ask_us),
        queueing_us = %trace_segment(queue_in_us, dequeue_us),
        publish_us = %trace_segment(dequeue_us, made_us),
        release_us = %trace_segment(made_us, signal_us),
        outcome,
        producer = ?producer,
        "pso_ask: a stage object asked"
    );
}

pub(crate) struct StageObject {
    shader: VkShaderEXT,
    stage: u32,
    key: [u8; 32],
    spirv_key: Option<[u8; 32]>,
    serial: u64,
    registry: Arc<Registry>,
}

impl StageObject {
    pub(crate) fn shader(&self) -> VkShaderEXT {
        self.shader
    }

    pub(crate) fn stage(&self) -> u32 {
        self.stage
    }

    pub(crate) fn key(&self) -> &[u8; 32] {
        &self.key
    }

    pub(crate) fn spirv_key(&self) -> Option<&[u8; 32]> {
        self.spirv_key.as_ref()
    }
}

struct Shader(VkShaderEXT);

impl Drop for Shader {
    fn drop(&mut self) {
        if let Some(vk) = backend::initialized() {
            vk.destroy_shader_object(self.0);
        }
    }
}

impl Drop for StageObject {
    fn drop(&mut self) {
        self.registry.forget(&self.key);
        if self.shader != VK_NULL_HANDLE {
            (self.registry.retire)(self.shader);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Made {
    Registry,
    Binary,
    DeltaBinary,
    Compiled,
}

/// A bounded wait (`get_or_make_until`) gave up before the object was made: the caller
/// (the title-thread hitch policy in `pipeline.rs`) drops this draw and retries next
/// frame. Distinct from a creation failure, which is final for the run.
pub(crate) const NOT_READY: &str = "not ready: frame wait budget exhausted";

pub(crate) fn is_not_ready(err: &str) -> bool {
    err == NOT_READY
}

enum Slot {
    Making(Arc<Making>),
    Made(Weak<StageObject>),
}

pub(crate) struct Registry {
    slots: Mutex<HashMap<[u8; 32], Slot>>,
    changed: Condvar,
    retire: Box<dyn Fn(VkShaderEXT) + Send + Sync>,
    #[cfg(test)]
    waiting: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    parked: Condvar,
}

struct Claim<'a> {
    registry: &'a Registry,
    key: [u8; 32],
    held: bool,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.held {
            let mut slots = self.registry.slots.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(slots.get(&self.key), Some(Slot::Making(_))) {
                slots.remove(&self.key);
            }
            drop(slots);
            self.registry.changed.notify_all();
        }
    }
}

impl Registry {
    fn new(retire: Box<dyn Fn(VkShaderEXT) + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            slots: Mutex::new(HashMap::new()),
            changed: Condvar::new(),
            retire,
            #[cfg(test)]
            waiting: Default::default(),
            #[cfg(test)]
            parked: Condvar::new(),
        })
    }

    #[cfg(test)]
    fn await_waiting(&self, at_least: usize) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let (_slots, waited) = self
            .parked
            .wait_timeout_while(slots, std::time::Duration::from_secs(10), |_| self.waiting.load(Ordering::SeqCst) < at_least)
            .unwrap_or_else(|e| e.into_inner());
        assert!(!waited.timed_out(), "{at_least} callers never waited for the object being made");
    }

    pub(crate) fn global() -> &'static Arc<Registry> {
        static REGISTRY: OnceLock<Arc<Registry>> = OnceLock::new();
        REGISTRY.get_or_init(|| Registry::new(Box::new(|shader| crate::d3d12x::sync::retire_submitted(Shader(shader)))))
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// The made object for `key`, if it is already made: never waits, never makes.
    pub(crate) fn peek(&self, key: &[u8; 32]) -> Option<Arc<StageObject>> {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        match slots.get(key) {
            Some(Slot::Made(object)) => object.upgrade(),
            _ => None,
        }
    }

    fn forget(&self, key: &[u8; 32]) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(slots.get(key), Some(Slot::Made(gone)) if gone.strong_count() == 0) {
            slots.remove(key);
        }
    }

    fn get_or_make(
        self: &Arc<Self>,
        key: [u8; 32],
        stage: u32,
        make: impl FnOnce() -> Result<(VkShaderEXT, Made, Option<[u8; 32]>), String>,
    ) -> Result<(Arc<StageObject>, Made), String> {
        self.get_or_make_until(key, stage, make, None)
    }

    /// `get_or_make` with an optional deadline on waiting for another maker: on
    /// expiry the waiter returns `NOT_READY` (the maker is unaffected and still
    /// publishes its object). The maker itself always runs to completion.
    fn get_or_make_until(
        self: &Arc<Self>,
        key: [u8; 32],
        stage: u32,
        make: impl FnOnce() -> Result<(VkShaderEXT, Made, Option<[u8; 32]>), String>,
        deadline: Option<Instant>,
    ) -> Result<(Arc<StageObject>, Made), String> {
        let traced = wait_trace();
        let ask = if traced { ASK_SERIAL.fetch_add(1, Ordering::Relaxed) } else { 0 };
        let ask_us = if traced { trace_us() } else { 0 };
        let mut queued: Option<(u64, Arc<Making>)> = None;
        let making = Arc::new(Making {
            dequeued_us: AtomicU64::new(0),
            made_us: AtomicU64::new(0),
            thread: OnceLock::new(),
        });
        {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match slots.get(&key) {
                    Some(Slot::Made(object)) => {
                        if let Some(object) = object.upgrade() {
                            if traced {
                                trace_ask(ask, stage, &key, ask_us, &queued, None, trace_us(), "hit");
                            }
                            return Ok((object, Made::Registry));
                        }
                        break;
                    }
                    Some(Slot::Making(making)) => {
                        #[cfg(test)]
                        {
                            self.waiting.fetch_add(1, Ordering::SeqCst);
                            self.parked.notify_all();
                        }
                        if queued.is_none() && traced {
                            queued = Some((trace_us(), Arc::clone(making)));
                        }
                        let expired = matches!(deadline, Some(d) if Instant::now() >= d);
                        if expired {
                            #[cfg(test)]
                            self.waiting.fetch_sub(1, Ordering::SeqCst);
                            if traced {
                                trace_ask(ask, stage, &key, ask_us, &queued, None, trace_us(), "expired");
                            }
                            return Err(NOT_READY.into());
                        }
                        slots = match deadline {
                            Some(d) => {
                                let remaining = d.saturating_duration_since(Instant::now());
                                let (waiting, _timed_out) = self
                                    .changed
                                    .wait_timeout(slots, remaining)
                                    .unwrap_or_else(|e| e.into_inner());
                                waiting
                            }
                            None => self.changed.wait(slots).unwrap_or_else(|e| e.into_inner()),
                        };
                        #[cfg(test)]
                        self.waiting.fetch_sub(1, Ordering::SeqCst);
                    }
                    None => break,
                }
            }
            slots.insert(key, Slot::Making(Arc::clone(&making)));
        }
        if let Some((at, _)) = queued.take() {
            queued = Some((at, Arc::clone(&making)));
        }
        if traced {
            making.dequeued_us.store(trace_us(), Ordering::Relaxed);
            let _ = making.thread.set(std::thread::current().name().unwrap_or("<unnamed>").to_string());
        }
        let mut claim = Claim { registry: self, key, held: true };
        let (shader, how, spirv_key) = match make() {
            Ok(made) => made,
            Err(why) => {
                if traced {
                    trace_ask(ask, stage, &key, ask_us, &queued, Some(&making), trace_us(), "failed");
                }
                return Err(why);
            }
        };
        let object = Arc::new(StageObject {
            shader,
            stage,
            key,
            spirv_key,
            serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            registry: self.clone(),
        });
        if traced {
            making.made_us.store(trace_us(), Ordering::Relaxed);
        }
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, Slot::Made(Arc::downgrade(&object)));
        claim.held = false;
        self.changed.notify_all();
        if traced {
            trace_ask(ask, stage, &key, ask_us, &queued, Some(&making), trace_us(), &format!("made:{how:?}"));
        }
        Ok((object, how))
    }
}

pub(crate) trait Maker {
    fn create(&self, desc: &ShaderObjectDesc) -> Result<VkShaderEXT, String>;
}

impl Maker for backend::VkBackend {
    fn create(&self, desc: &ShaderObjectDesc) -> Result<VkShaderEXT, String> {
        self.create_shader_object(desc)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StageInput {
    pub translation: [u8; 32],
    pub stage: u32,
    pub link: Link,
    pub subgroups: StageSubgroups,
}

impl StageInput {
    pub(crate) fn flags(&self) -> u32 {
        self.link.flags | self.subgroups.flags
    }

    pub(crate) fn key(&self) -> [u8; 32] {
        object_key(&self.translation, self.stage, self.link.next_stage, self.flags(), self.subgroups.required_size)
    }

    pub(crate) fn spirv_key(&self, words: &[u32]) -> [u8; 32] {
        spirv_object_key(words, self.stage, self.link.next_stage, self.flags(), self.subgroups.required_size)
    }

    fn desc<'a>(&self, code: ShaderCode<'a>) -> ShaderObjectDesc<'a> {
        ShaderObjectDesc {
            stage: self.stage,
            next_stage: self.link.next_stage,
            flags: self.flags(),
            required_subgroup_size: self.subgroups.required_size,
            code,
        }
    }
}

pub(crate) fn stage(
    vk: &backend::VkBackend,
    input: &StageInput,
    stored: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    stored_spirv: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    translate: &dyn Fn() -> Arc<Result<Vec<u32>, String>>,
) -> Result<(Arc<StageObject>, Made), String> {
    stage_in(Registry::global(), vk, input, stored, stored_spirv, translate)
}

/// `stage` with a deadline on waiting for another maker (`NOT_READY` on expiry):
/// only the title-thread hitch path passes one.
pub(crate) fn stage_bounded(
    vk: &backend::VkBackend,
    input: &StageInput,
    stored: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    stored_spirv: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    translate: &dyn Fn() -> Arc<Result<Vec<u32>, String>>,
    deadline: Option<Instant>,
) -> Result<(Arc<StageObject>, Made), String> {
    stage_in_until(Registry::global(), vk, input, stored, stored_spirv, translate, deadline)
}

fn first_refusal(key: &[u8; 32]) -> bool {
    static SAID: std::sync::LazyLock<pengvin_probe::Mutex<std::collections::HashSet<[u8; 32]>>> =
        std::sync::LazyLock::new(Default::default);
    SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(*key)
}

fn stage_in(
    registry: &Arc<Registry>,
    maker: &dyn Maker,
    input: &StageInput,
    stored: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    stored_spirv: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    translate: &dyn Fn() -> Arc<Result<Vec<u32>, String>>,
) -> Result<(Arc<StageObject>, Made), String> {
    stage_in_until(registry, maker, input, stored, stored_spirv, translate, None)
}

fn stage_in_until(
    registry: &Arc<Registry>,
    maker: &dyn Maker,
    input: &StageInput,
    stored: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    stored_spirv: &dyn Fn(&[u8; 32]) -> Option<Vec<u8>>,
    translate: &dyn Fn() -> Arc<Result<Vec<u32>, String>>,
    deadline: Option<Instant>,
) -> Result<(Arc<StageObject>, Made), String> {
    let key = input.key();
    registry.get_or_make_until(key, input.stage, || {
        if let Some(binary) = stored(&key) {
            match maker.create(&input.desc(ShaderCode::Binary(&binary))) {
                Ok(shader) => return Ok((shader, Made::Binary, None)),
                Err(err) => {
                    if first_refusal(&key) {
                        tracing::warn!(%err, stage = input.stage, object = crate::d3d12x::precompile::hex(&key), "a stored binary made no stage object: compiled instead, and the precompile stores a new one");
                    }
                }
            }
        }
        let spirv = translate();
        let words = (*spirv).as_ref().map_err(String::clone)?;
        let spirv_key = input.spirv_key(words);
        if let Some(binary) = stored_spirv(&spirv_key) {
            match maker.create(&input.desc(ShaderCode::Binary(&binary))) {
                Ok(shader) => return Ok((shader, Made::DeltaBinary, Some(spirv_key))),
                Err(err) => {
                    if first_refusal(&spirv_key) {
                        tracing::warn!(%err, stage = input.stage, object = crate::d3d12x::precompile::hex(&spirv_key), "a spirv-keyed stored binary made no stage object: compiling instead");
                    }
                }
            }
        }
        maker
            .create(&input.desc(ShaderCode::Spirv(words)))
            .map(|shader| (shader, Made::Compiled, Some(spirv_key)))
    }, deadline)
}

pub(crate) fn internal_compute(vk: &backend::VkBackend, words: &[u32]) -> Result<Arc<Bound>, String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"internal-compute");
    for word in words {
        hasher.update(&word.to_le_bytes());
    }
    let input = StageInput {
        translation: *hasher.finalize().as_bytes(),
        stage: VK_SHADER_STAGE_COMPUTE_BIT,
        link: Link::default(),
        subgroups: vk.shader_object_subgroups(VK_SHADER_STAGE_COMPUTE_BIT, false),
    };
    let (object, _) = stage(vk, &input, &|_| None, &|_| None, &|| Arc::new(Ok(words.to_vec())))?;
    Bound::compute(object).map(Arc::new)
}

/// The graphics stages this device binds, in a fixed order: a draw binds all of them at once,
/// so what the draw before it bound is replaced whatever that was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StageSet {
    bits: [u32; GRAPHICS_STAGES.len()],
    len: usize,
}

impl StageSet {
    /// The set of a device with these features enabled (`tessellationShader`, `geometryShader`,
    /// `taskShader`, `meshShader`): a stage of a feature that is off cannot be named in a bind,
    /// and one of a feature that is on has to be, if only to unbind it.
    pub(crate) fn graphics(tessellation: bool, geometry: bool, task: bool, mesh: bool) -> Self {
        let mut set = Self { bits: [0; GRAPHICS_STAGES.len()], len: 0 };
        for bit in GRAPHICS_STAGES {
            let on = match bit {
                VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT | VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT => tessellation,
                VK_SHADER_STAGE_GEOMETRY_BIT => geometry,
                VK_SHADER_STAGE_TASK_BIT_EXT => task,
                VK_SHADER_STAGE_MESH_BIT_EXT => mesh,
                _ => true,
            };
            if on {
                set.bits[set.len] = bit;
                set.len += 1;
            }
        }
        set
    }

    pub(crate) fn bits(&self) -> &[u32] {
        &self.bits[..self.len]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BoundId([u64; GRAPHICS_STAGES.len()]);

impl BoundId {
    /// The id as one word of 63 bits, for a log to name a bind by: the stages' serials folded,
    /// so two binds may share one.
    pub(crate) fn word(&self) -> u64 {
        self.0.iter().fold(0u64, |word, serial| word.rotate_left(9) ^ serial) >> 1
    }
}

pub(crate) struct MeshFallbackBound {
    pub compute: Arc<StageObject>,
    pub layout: pengvin_shader::spirv::mesh_fallback::MeshFallbackLayout,
}

pub(crate) struct Bound {
    bits: [u32; GRAPHICS_STAGES.len()],
    shaders: [VkShaderEXT; GRAPHICS_STAGES.len()],
    len: usize,
    id: BoundId,
    _objects: Box<[Arc<StageObject>]>,
    mesh_fallback: Option<MeshFallbackBound>,
}

impl Bound {
    pub(crate) fn graphics(set: &StageSet, objects: Vec<Arc<StageObject>>) -> Result<Self, String> {
        Self::over(set.bits(), objects)
    }

    pub(crate) fn compute(object: Arc<StageObject>) -> Result<Self, String> {
        Self::over(&[VK_SHADER_STAGE_COMPUTE_BIT], vec![object])
    }

    fn over(set: &[u32], objects: Vec<Arc<StageObject>>) -> Result<Self, String> {
        let mut bits = [0; GRAPHICS_STAGES.len()];
        bits[..set.len()].copy_from_slice(set);
        let mut shaders = [VK_NULL_HANDLE; GRAPHICS_STAGES.len()];
        let mut serials = [0u64; GRAPHICS_STAGES.len()];
        for object in &objects {
            let Some(slot) = set.iter().position(|&bit| bit == object.stage) else {
                return Err(format!("a stage {:#x} object where the bind has stages {set:#x?}", object.stage));
            };
            if serials[slot] != 0 {
                return Err(format!("two objects of stage {:#x} in one bind", object.stage));
            }
            (shaders[slot], serials[slot]) = (object.shader, object.serial);
        }
        Ok(Self { bits, shaders, len: set.len(), id: BoundId(serials), _objects: objects.into(), mesh_fallback: None })
    }

    pub(crate) fn stages(&self) -> &[u32] {
        &self.bits[..self.len]
    }

    pub(crate) fn shaders(&self) -> &[VkShaderEXT] {
        &self.shaders[..self.len]
    }

    pub(crate) fn id(&self) -> BoundId {
        self.id
    }

    pub(crate) fn with_mesh_fallback(mut self, mf: MeshFallbackBound) -> Self {
        self.mesh_fallback = Some(mf);
        self
    }

    pub(crate) fn mesh_fallback(&self) -> Option<&MeshFallbackBound> {
        self.mesh_fallback.as_ref()
    }

    #[inline]
    pub(crate) fn bind(&self, vk: &backend::VkBackend, cmd: VkCommandBuffer) {
        vk.cmd_bind_shaders(cmd, self.stages(), self.shaders());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const VS: u32 = VK_SHADER_STAGE_VERTEX_BIT;
    const GS: u32 = VK_SHADER_STAGE_GEOMETRY_BIT;
    const PS: u32 = VK_SHADER_STAGE_FRAGMENT_BIT;
    const MS: u32 = VK_SHADER_STAGE_MESH_BIT_EXT;
    const TS: u32 = VK_SHADER_STAGE_TASK_BIT_EXT;
    const NO_TASK: u32 = VK_SHADER_CREATE_NO_TASK_SHADER_BIT_EXT;

    fn link(next_stage: u32, flags: u32) -> Link {
        Link { next_stage, flags }
    }

    #[test]
    fn a_vertex_stage_names_the_pixel_stage_unless_a_geometry_stage_takes_its_output() {
        assert_eq!(links(&[VS]), [link(PS, 0)]);
        assert_eq!(links(&[VS, PS]), [link(PS, 0), link(0, 0)]);
        assert_eq!(links(&[VS, GS, PS]), [link(GS, 0), link(PS, 0), link(0, 0)]);
        // The rect stage of ours is put in where it is made, not in stage order.
        assert_eq!(links(&[VS, PS, GS]), [link(GS, 0), link(0, 0), link(PS, 0)]);
        assert_eq!(links(&[VS, GS]), [link(GS, 0), link(PS, 0)]);
    }

    #[test]
    fn a_mesh_stage_says_when_it_has_no_task_stage() {
        assert_eq!(links(&[MS, PS]), [link(PS, NO_TASK), link(0, 0)]);
        assert_eq!(links(&[TS, MS, PS]), [link(MS, 0), link(PS, 0), link(0, 0)]);
        assert_eq!(links(&[MS]), [link(PS, NO_TASK)]);
        assert_eq!(links(&[TS]), [link(MS, 0)]);
    }

    #[test]
    fn tessellation_stages_name_the_stage_after_them() {
        let (hs, ds) = (VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT, VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT);
        assert_eq!(links(&[VS, hs, ds, PS]), [link(hs, 0), link(ds, 0), link(PS, 0), link(0, 0)]);
        assert_eq!(links(&[VS, hs, ds, GS, PS])[..3], [link(hs, 0), link(ds, 0), link(GS, 0)]);
    }

    #[test]
    fn an_object_key_is_of_everything_the_driver_compiles_the_stage_for() {
        let t = [7u8; 32];
        let base = object_key(&t, VS, PS, 0, None);
        assert_eq!(base, object_key(&[7u8; 32], VS, PS, 0, None));
        let others = [
            object_key(&[8u8; 32], VS, PS, 0, None),
            object_key(&t, MS, PS, 0, None),
            object_key(&t, VS, GS, 0, None),
            object_key(&t, VS, PS, NO_TASK, None),
            object_key(&t, VS, PS, 0, Some(32)),
            object_key(&t, VS, PS, 0, Some(64)),
            object_key(&t, PS, VS, 0, None),
            object_key(&t, VS, PS, 32, None),
        ];
        for (i, a) in others.iter().enumerate() {
            assert_ne!(*a, base, "{i}");
            for b in &others[i + 1..] {
                assert_ne!(a, b, "{i}");
            }
        }
    }

    #[derive(Default)]
    struct Fake {
        from_spirv: AtomicUsize,
        from_binary: AtomicUsize,
        refuse_binaries: bool,
        compile_after_waiters: Option<(Arc<Registry>, usize)>,
        seen: Mutex<Vec<Asked>>,
    }

    #[derive(Debug, PartialEq)]
    struct Asked {
        stage: u32,
        next_stage: u32,
        flags: u32,
        subgroup_size: Option<u32>,
        len: usize,
    }

    impl Maker for Fake {
        fn create(&self, desc: &ShaderObjectDesc) -> Result<VkShaderEXT, String> {
            let (made, len) = match desc.code {
                ShaderCode::Binary(_) if self.refuse_binaries => {
                    return Err("vkCreateShadersEXT failed (1000482000)".into());
                }
                ShaderCode::Binary(b) => (self.from_binary.fetch_add(1, Ordering::SeqCst), b.len()),
                ShaderCode::Spirv(w) => {
                    if let Some((registry, waiters)) = &self.compile_after_waiters {
                        registry.await_waiting(*waiters);
                    }
                    (self.from_spirv.fetch_add(1, Ordering::SeqCst), w.len())
                }
            };
            self.seen.lock().unwrap().push(Asked { stage: desc.stage, next_stage: desc.next_stage, flags: desc.flags, subgroup_size: desc.required_subgroup_size, len });
            Ok(100 + made as u64 + if matches!(desc.code, ShaderCode::Binary(_)) { 1000 } else { 0 })
        }
    }

    fn registry() -> Arc<Registry> {
        Registry::new(Box::new(|_| {}))
    }

    fn input(translation: u8, stage: u32, next_stage: u32) -> StageInput {
        StageInput { translation: [translation; 32], stage, link: link(next_stage, 0), subgroups: StageSubgroups::default() }
    }

    fn spirv() -> Arc<Result<Vec<u32>, String>> {
        Arc::new(Ok(vec![0x0723_0203, 1, 2]))
    }

    #[test]
    fn threads_asking_for_one_key_at_once_get_one_object() {
        let registry = registry();
        let fake = Fake { compile_after_waiters: Some((registry.clone(), 7)), ..Default::default() };
        let got: Vec<(Arc<StageObject>, Made)> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        let none = |_: &[u8; 32]| None;
                        stage_in(&registry, &fake, &input(1, PS, 0), &none, &none, &spirv).unwrap()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(fake.from_spirv.load(Ordering::SeqCst), 1);
        assert_eq!(got.iter().filter(|(_, how)| *how == Made::Compiled).count(), 1);
        assert_eq!(got.iter().filter(|(_, how)| *how == Made::Registry).count(), 7);
        assert!(got.iter().all(|(object, _)| Arc::ptr_eq(object, &got[0].0)));
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn spirv_object_key_salts_the_translator_epoch() {
        // Same shader words + options: the key must not collide with either
        // neighbouring epoch, so entries stored before an epoch bump miss.
        let words: [u32; 4] = [0x0723_0203, 0x0001_0000, 0x0008_0000, 0x0000_0027];
        let keyed = |epoch: u32| {
            let mut hasher = blake3::Hasher::new();
            hasher.update(b"d33-spirv-object");
            hasher.update(&epoch.to_le_bytes());
            for &word in &words {
                hasher.update(&word.to_le_bytes());
            }
            for word in [VS, PS, 0, 0] {
                hasher.update(&word.to_le_bytes());
            }
            *hasher.finalize().as_bytes()
        };
        let actual = spirv_object_key(&words, VS, PS, 0, None);
        assert_eq!(actual, keyed(TRANSLATOR_EPOCH));
        assert_ne!(actual, keyed(TRANSLATOR_EPOCH.wrapping_add(1)));
        assert_ne!(actual, keyed(TRANSLATOR_EPOCH.wrapping_sub(1)));
    }
}
