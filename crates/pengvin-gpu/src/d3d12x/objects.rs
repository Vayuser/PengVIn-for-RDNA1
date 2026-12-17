use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

fn hash_spirv(hasher: &mut blake3::Hasher, words: &[u32]) {
    #[cfg(target_endian = "little")]
    {
        // SAFETY: u32 has no padding. The byte slice covers exactly the borrowed words
        // and is only read during this update.
        let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), size_of_val(words)) };
        hasher.update(bytes);
    }
    #[cfg(target_endian = "big")]
    for word in words {
        hasher.update(&word.to_le_bytes());
    }
}

pub(crate) fn spirv_object_key(
    words: &[u32],
    stage: u32,
    next_stage: u32,
    flags: u32,
    required_subgroup_size: Option<u32>,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"d33-spirv-object");
    hash_spirv(&mut hasher, words);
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

/// Serials of the driver's objects made, from 1: never one twice, where a driver's handle can be.
static SERIAL: AtomicU64 = AtomicU64::new(1);

/// One object the driver made, shared by every stage whose SPIR-V key it was made for: two
/// translation keys that translate to the same words for the same stage, next stage, flags and
/// subgroup size get one create, as #1806's store gives them one binary.
struct Compiled {
    shader: VkShaderEXT,
    spirv_key: Option<[u8; 32]>,
    serial: u64,
    registry: Arc<Registry>,
}

impl Drop for Compiled {
    fn drop(&mut self) {
        if let Some(spirv_key) = &self.spirv_key {
            self.registry.compiled.forget(spirv_key);
        }
        if self.shader != VK_NULL_HANDLE {
            (self.registry.retire)(self.shader);
        }
    }
}

pub(crate) struct StageObject {
    compiled: Arc<Compiled>,
    stage: u32,
    key: [u8; 32],
    unstored: AtomicBool,
    registry: Arc<Registry>,
}

impl StageObject {
    pub(crate) fn shader(&self) -> VkShaderEXT {
        self.compiled.shader
    }

    pub(crate) fn stage(&self) -> u32 {
        self.stage
    }

    pub(crate) fn key(&self) -> &[u8; 32] {
        &self.key
    }

    pub(crate) fn spirv_key(&self) -> Option<&[u8; 32]> {
        self.compiled.spirv_key.as_ref()
    }

    /// The store gave no binary under this stage's key that made it (none, unreadable or refused by
    /// the driver) and none was written since, so an entry there for the key is replaced.
    pub(crate) fn unstored(&self) -> bool {
        self.unstored.load(Ordering::Relaxed)
    }

    pub(crate) fn mark_stored(&self) {
        self.unstored.store(false, Ordering::Relaxed);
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
        self.registry.objects.forget(&self.key);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Made {
    /// This translation key's stage object was already made in this process.
    Registry,
    /// Translated here, with the driver object of a stage of another translation key whose
    /// SPIR-V key is the same: no driver create, and nothing stored under this key yet.
    Shared,
    Binary,
    DeltaBinary,
    Compiled,
}

enum Slot<T> {
    Making,
    Made(Weak<T>),
}

/// What is made under a key, made once however many ask for it at once: the others wait for
/// the one making it, and make it themselves if that one fails.
struct Slots<T> {
    slots: Mutex<HashMap<[u8; 32], Slot<T>>>,
    changed: Condvar,
}

struct Claim<'a, T> {
    slots: &'a Slots<T>,
    key: [u8; 32],
    held: bool,
}

impl<T> Drop for Claim<'_, T> {
    fn drop(&mut self) {
        if self.held {
            let mut slots = self.slots.slots.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(slots.get(&self.key), Some(Slot::Making)) {
                slots.remove(&self.key);
            }
            drop(slots);
            self.slots.changed.notify_all();
        }
    }
}

impl<T> Slots<T> {
    fn new() -> Self {
        Self { slots: Mutex::new(HashMap::new()), changed: Condvar::new() }
    }

    fn len(&self) -> usize {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn forget(&self, key: &[u8; 32]) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(slots.get(key), Some(Slot::Made(gone)) if gone.strong_count() == 0) {
            slots.remove(key);
        }
    }

    fn get_or_make(
        &self,
        key: [u8; 32],
        #[cfg_attr(not(test), allow(unused_variables))] registry: &Registry,
        make: impl FnOnce() -> Result<(Arc<T>, Made), String>,
    ) -> Result<(Arc<T>, Made), String> {
        {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match slots.get(&key) {
                    Some(Slot::Made(made)) => {
                        if let Some(made) = made.upgrade() {
                            return Ok((made, Made::Registry));
                        }
                        break;
                    }
                    Some(Slot::Making) => {
                        #[cfg(test)]
                        registry.waits(1);
                        slots = self.changed.wait(slots).unwrap_or_else(|e| e.into_inner());
                        #[cfg(test)]
                        registry.waits(-1);
                    }
                    None => break,
                }
            }
            slots.insert(key, Slot::Making);
        }
        let mut claim = Claim { slots: self, key, held: true };
        let (made, how) = make()?;
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).insert(key, Slot::Made(Arc::downgrade(&made)));
        claim.held = false;
        self.changed.notify_all();
        Ok((made, how))
    }
}

pub(crate) struct Registry {
    objects: Slots<StageObject>,
    compiled: Slots<Compiled>,
    retire: Box<dyn Fn(VkShaderEXT) + Send + Sync>,
    #[cfg(test)]
    waiting: std::sync::Mutex<usize>,
    #[cfg(test)]
    parked: std::sync::Condvar,
}

impl Registry {
    fn new(retire: Box<dyn Fn(VkShaderEXT) + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            objects: Slots::new(),
            compiled: Slots::new(),
            retire,
            #[cfg(test)]
            waiting: Default::default(),
            #[cfg(test)]
            parked: Default::default(),
        })
    }

    #[cfg(test)]
    fn waits(&self, by: isize) {
        let mut waiting = self.waiting.lock().unwrap();
        *waiting = waiting.checked_add_signed(by).unwrap();
        self.parked.notify_all();
    }

    #[cfg(test)]
    fn await_waiting(&self, at_least: usize) {
        let waiting = self.waiting.lock().unwrap();
        let (_waiting, waited) = self
            .parked
            .wait_timeout_while(waiting, std::time::Duration::from_secs(10), |waiting| *waiting < at_least)
            .unwrap();
        assert!(!waited.timed_out(), "{at_least} callers never waited for the object being made");
    }

    pub(crate) fn global() -> &'static Arc<Registry> {
        static REGISTRY: OnceLock<Arc<Registry>> = OnceLock::new();
        REGISTRY.get_or_init(|| Registry::new(Box::new(|shader| crate::d3d12x::sync::retire_submitted(Shader(shader)))))
    }

    pub(crate) fn len(&self) -> usize {
        self.objects.len()
    }

    pub(crate) fn has_stage(&self, key: &[u8; 32]) -> bool {
        let slots = self.objects.slots.lock().unwrap_or_else(|e| e.into_inner());
        matches!(slots.get(key), Some(Slot::Made(object)) if object.strong_count() != 0)
    }

    fn compiled(self: &Arc<Self>, shader: VkShaderEXT, spirv_key: Option<[u8; 32]>) -> Arc<Compiled> {
        Arc::new(Compiled { shader, spirv_key, serial: SERIAL.fetch_add(1, Ordering::Relaxed), registry: self.clone() })
    }

    fn get_or_make(
        self: &Arc<Self>,
        key: [u8; 32],
        stage: u32,
        make: impl FnOnce(&mut bool) -> Result<(Arc<Compiled>, Made), String>,
    ) -> Result<(Arc<StageObject>, Made), String> {
        self.objects.get_or_make(key, self, || {
            let mut unstored = false;
            let (compiled, how) = make(&mut unstored)?;
            Ok((Arc::new(StageObject { compiled, stage, key, unstored: AtomicBool::new(unstored), registry: self.clone() }), how))
        })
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
    let key = input.key();
    registry.get_or_make(key, input.stage, |unstored| {
        *unstored = true;
        if let Some(binary) = stored(&key) {
            match maker.create(&input.desc(ShaderCode::Binary(&binary))) {
                Ok(shader) => {
                    *unstored = false;
                    return Ok((registry.compiled(shader, None), Made::Binary));
                }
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
        let made = registry.compiled.get_or_make(spirv_key, registry, || {
            if let Some(binary) = stored_spirv(&spirv_key) {
                match maker.create(&input.desc(ShaderCode::Binary(&binary))) {
                    Ok(shader) => return Ok((registry.compiled(shader, Some(spirv_key)), Made::DeltaBinary)),
                    Err(err) => {
                        if first_refusal(&spirv_key) {
                            tracing::warn!(%err, stage = input.stage, object = crate::d3d12x::precompile::hex(&spirv_key), "a spirv-keyed stored binary made no stage object: compiling instead");
                        }
                    }
                }
            }
            maker
                .create(&input.desc(ShaderCode::Spirv(words)))
                .map(|shader| (registry.compiled(shader, Some(spirv_key)), Made::Compiled))
        });
        made.map(|(compiled, how)| (compiled, if how == Made::Registry { Made::Shared } else { how }))
    })
}

pub(crate) fn internal_compute(vk: &backend::VkBackend, words: &[u32]) -> Result<Arc<Bound>, String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"internal-compute");
    hash_spirv(&mut hasher, words);
    let input = StageInput {
        translation: *hasher.finalize().as_bytes(),
        stage: VK_SHADER_STAGE_COMPUTE_BIT,
        link: Link::default(),
        subgroups: vk.shader_object_subgroups(VK_SHADER_STAGE_COMPUTE_BIT, false),
    };
    let (object, _) = stage(vk, &input, &|_| None, &|_| None, &|| Arc::new(Ok(words.to_vec())))?;
    Bound::compute(object).map(Arc::new)
}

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
    #[inline]
    pub(crate) fn bind_start(&self, previous: Option<&Self>) -> Option<usize> {
        const SPLIT: usize = 4;
        match previous {
            Some(old) if old.0[..SPLIT] == self.0[..SPLIT] => (old.0[SPLIT..] != self.0[SPLIT..]).then_some(SPLIT),
            _ => Some(0),
        }
    }

    /// The id as one word of 63 bits, for a log to name a bind by: the stages' serials folded,
    /// so two binds may share one.
    pub(crate) fn word(&self) -> u64 {
        self.0.iter().fold(0u64, |word, serial| word.rotate_left(9) ^ serial) >> 1
    }
}

pub(crate) struct Bound {
    bits: [u32; GRAPHICS_STAGES.len()],
    shaders: [VkShaderEXT; GRAPHICS_STAGES.len()],
    len: usize,
    id: BoundId,
    variant: Option<u32>,
    programs: [u32; 4],
    _objects: Box<[Arc<StageObject>]>,
}

impl Bound {
    pub(crate) fn graphics(set: &StageSet, objects: Vec<Arc<StageObject>>) -> Result<Self, String> {
        Self::over(set.bits(), objects)
    }

    pub(crate) fn compute(object: Arc<StageObject>) -> Result<Self, String> {
        Self::over(&[VK_SHADER_STAGE_COMPUTE_BIT], vec![object])
    }

    /// A merged compute object run as program `variant` ([`pengvin_shader::spirv::VARIANT`]).
    pub(crate) fn merged(object: Arc<StageObject>, variant: u32) -> Result<Self, String> {
        Ok(Self { variant: Some(variant), ..Self::compute(object)? })
    }

    /// The program of a merged object this bind runs, pushed with each dispatch.
    pub(crate) fn variant(&self) -> Option<u32> {
        self.variant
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
            (shaders[slot], serials[slot]) = (object.compiled.shader, object.compiled.serial);
        }
        Ok(Self { bits, shaders, len: set.len(), id: BoundId(serials), variant: None, programs: [0; 4], _objects: objects.into() })
    }

    pub(crate) fn of_programs(self, programs: [u32; 4]) -> Self {
        Self { programs, ..self }
    }

    pub(crate) fn programs(&self) -> [u32; 4] {
        self.programs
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

    #[inline]
    pub(crate) fn bind(&self, vk: &backend::VkBackend, cmd: VkCommandBuffer) {
        self.bind_from(vk, cmd, 0);
    }

    #[inline]
    pub(crate) fn bind_from(&self, vk: &backend::VkBackend, cmd: VkCommandBuffer, first: usize) {
        vk.cmd_bind_shaders(cmd, &self.stages()[first..], &self.shaders()[first..]);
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
        let by_translation = |code: u8, stage, next_stage, flags, size| object_key(&[code; 32], stage, next_stage, flags, size);
        let by_spirv = |code: u8, stage, next_stage, flags, size| spirv_object_key(&[0x0723_0203, u32::from(code)], stage, next_stage, flags, size);
        let encoded = b"d33-spirv-object\x03\x02\x23\x07\x07\0\0\0\x01\0\0\0\x10\0\0\0\0\0\0\0\0\0\0\0";
        assert_eq!(by_spirv(7, VS, PS, 0, None), *blake3::hash(encoded).as_bytes());
        type Key<'a> = &'a dyn Fn(u8, u32, u32, u32, Option<u32>) -> [u8; 32];
        let keys: [Key<'_>; 2] = [&by_translation, &by_spirv];
        for (k, key) in keys.into_iter().enumerate() {
            let base = key(7, VS, PS, 0, None);
            assert_eq!(base, key(7, VS, PS, 0, None), "{k}");
            let others = [
                key(8, VS, PS, 0, None),
                key(7, MS, PS, 0, None),
                key(7, VS, GS, 0, None),
                key(7, VS, PS, NO_TASK, None),
                key(7, VS, PS, 0, Some(32)),
                key(7, VS, PS, 0, Some(64)),
                key(7, PS, VS, 0, None),
                key(7, VS, PS, 32, None),
            ];
            for (i, a) in others.iter().enumerate() {
                assert_ne!(*a, base, "{k} {i}");
                for b in &others[i + 1..] {
                    assert_ne!(a, b, "{k} {i}");
                }
            }
        }
    }

    #[derive(Default)]
    struct Fake {
        from_spirv: AtomicUsize,
        from_binary: AtomicUsize,
        refuse_binaries: bool,
        fail_first_spirv: bool,
        spirv_asked: AtomicUsize,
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
                    let first = self.spirv_asked.fetch_add(1, Ordering::SeqCst) == 0;
                    if first && let Some((registry, waiters)) = &self.compile_after_waiters {
                        registry.await_waiting(*waiters);
                    }
                    if first && self.fail_first_spirv {
                        return Err("vkCreateShadersEXT failed (-3)".into());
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
    fn translation_keys_with_one_spirv_output_share_one_driver_object_until_the_last_is_dropped() {
        let retired = Arc::new(Mutex::new(Vec::new()));
        let registry = Registry::new(Box::new({
            let retired = retired.clone();
            move |shader| retired.lock().unwrap().push(shader)
        }));
        let fake = Fake::default();
        let none = |_: &[u8; 32]| None;
        let make = |input: StageInput| stage_in(&registry, &fake, &input, &none, &none, &spirv).unwrap();

        let (a, made_a) = make(input(1, PS, 0));
        let (b, made_b) = make(input(2, PS, 0));
        assert_eq!((made_a, made_b), (Made::Compiled, Made::Shared));
        assert_eq!(fake.from_spirv.load(Ordering::SeqCst), 1);
        assert_eq!(a.shader(), b.shader());
        assert_ne!(a.key(), b.key());
        assert_eq!(a.spirv_key(), b.spirv_key());
        assert_eq!(registry.len(), 2);

        // The same words compiled for another stage link are another driver object.
        let (other, made) = make(input(3, VS, PS));
        assert_eq!(made, Made::Compiled);
        assert_ne!(other.shader(), a.shader());

        let shared = a.shader();
        drop(a);
        assert!(retired.lock().unwrap().is_empty(), "the object retired while a stage still used it");
        drop(b);
        assert_eq!(*retired.lock().unwrap(), [shared]);
        let (_again, made) = make(input(1, PS, 0));
        assert_eq!(made, Made::Compiled);
        assert_eq!(fake.from_spirv.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn threads_asking_for_distinct_keys_of_one_spirv_output_at_once_get_one_driver_create() {
        let registry = registry();
        let fake = Fake { compile_after_waiters: Some((registry.clone(), 7)), ..Default::default() };
        let got: Vec<(Arc<StageObject>, Made)> = std::thread::scope(|s| {
            let threads: Vec<_> = (1..=8u8)
                .map(|translation| {
                    let (registry, fake) = (&registry, &fake);
                    s.spawn(move || {
                        let none = |_: &[u8; 32]| None;
                        stage_in(registry, fake, &input(translation, PS, 0), &none, &none, &spirv).unwrap()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(fake.from_spirv.load(Ordering::SeqCst), 1);
        assert_eq!(got.iter().filter(|(_, how)| *how == Made::Compiled).count(), 1);
        assert_eq!(got.iter().filter(|(_, how)| *how == Made::Shared).count(), 7);
        assert!(got.iter().all(|(object, _)| object.shader() == got[0].0.shader()));
        assert_eq!(registry.len(), 8);
    }

    #[test]
    fn a_failed_driver_create_leaves_nothing_behind_and_its_waiters_make_the_object_themselves() {
        let registry = registry();
        let fake = Fake { compile_after_waiters: Some((registry.clone(), 2)), fail_first_spirv: true, ..Default::default() };
        let none = |_: &[u8; 32]| None;
        // Two ask for one translation key and one for another of the same SPIR-V: whichever
        // creates first, one waits on its stage slot and one on its SPIR-V slot.
        let got: Vec<Result<(Arc<StageObject>, Made), String>> = std::thread::scope(|s| {
            let threads: Vec<_> = [1u8, 1, 2]
                .into_iter()
                .map(|translation| {
                    let (registry, fake) = (&registry, &fake);
                    s.spawn(move || stage_in(registry, fake, &input(translation, PS, 0), &none, &none, &spirv))
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(got.iter().filter(|made| made.is_err()).count(), 1);
        let made: Vec<_> = got.into_iter().flatten().collect();
        assert_eq!(made.iter().filter(|(_, how)| *how == Made::Compiled).count(), 1);
        assert!(made.iter().all(|(object, _)| object.shader() == made[0].0.shader()));
        assert_eq!((fake.spirv_asked.load(Ordering::SeqCst), fake.from_spirv.load(Ordering::SeqCst)), (2, 1));

        // The failed key's slots were cleared, not left making: asking again shares what was made.
        for translation in [1, 2] {
            let (object, _) = stage_in(&registry, &fake, &input(translation, PS, 0), &none, &none, &spirv).unwrap();
            assert_eq!(object.shader(), made[0].0.shader());
        }
        assert_eq!(fake.spirv_asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_stage_the_store_gave_no_usable_binary_for_says_so_until_it_is_stored() {
        let registry = registry();
        let fake = Fake { refuse_binaries: true, ..Default::default() };
        let none = |_: &[u8; 32]| None;
        let stale = |_: &[u8; 32]| Some(vec![0xde, 0xad]);
        let (first, made) = stage_in(&registry, &fake, &input(1, PS, 0), &none, &none, &spirv).unwrap();
        assert_eq!(made, Made::Compiled);
        assert!(first.unstored());

        let (refused, made) = stage_in(&registry, &fake, &input(2, PS, 0), &stale, &none, &spirv).unwrap();
        assert_eq!(made, Made::Shared);
        assert_eq!(refused.shader(), first.shader());
        assert!(refused.unstored(), "the refused entry under this key would never be replaced");
        assert_eq!(fake.from_spirv.load(Ordering::SeqCst), 1);

        let (unreadable, made) = stage_in(&registry, &fake, &input(3, PS, 0), &none, &none, &spirv).unwrap();
        assert_eq!(made, Made::Shared);
        assert!(unreadable.unstored(), "an unreadable entry under this key would never be replaced");

        refused.mark_stored();
        let (again, made) = stage_in(&registry, &fake, &input(2, PS, 0), &stale, &none, &spirv).unwrap();
        assert_eq!(made, Made::Registry);
        assert!(!again.unstored(), "a repaired entry would be rewritten at every later hit");

        let loaded = Fake::default();
        let good = |_: &[u8; 32]| Some(vec![1]);
        let (from_binary, made) = stage_in(&self::registry(), &loaded, &input(4, PS, 0), &good, &none, &spirv).unwrap();
        assert_eq!(made, Made::Binary);
        assert!(!from_binary.unstored());
    }
}
