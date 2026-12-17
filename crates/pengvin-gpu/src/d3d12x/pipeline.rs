#![allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) const RECT_STAGE: u32 = 5;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use pengvin_probe::{Condvar, Mutex};

use pengvin_shader::native::{self, HwStage, NativeProgram, StageIo, header as nh, primitive_header as ph};
use pengvin_shader::linkage::InputElement;
use pengvin_shader::{Container, FourCC};

use crate::d3d12x::backend::{
    self, GraphicsPipelineDesc, ShaderCode, ShaderObjectDesc, SpirvTranslateOptions, StageSubgroups,
    VK_SHADER_STAGE_COMPUTE_BIT, VK_SHADER_STAGE_FRAGMENT_BIT, VK_SHADER_STAGE_GEOMETRY_BIT,
    VK_SHADER_STAGE_MESH_BIT_EXT, VK_SHADER_STAGE_TASK_BIT_EXT, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,
    VK_SHADER_STAGE_VERTEX_BIT,
    VkPipelineColorBlendAttachmentState, VkStencilOpState,
};
use crate::d3d12x::compiler::StageSize;
use crate::d3d12x::objects::{self, Bound, Made, StageInput, StageObject};
use crate::object::{
    self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid,
};
use crate::resource::PAGEABLE_IIDS;

pub(crate) mod manifest;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const STATE_OBJECT_IIDS: [Iid; 4] = [
    guid(
        0x47016943,
        0xfca8,
        0x4594,
        [0x93, 0xea, 0xaf, 0x25, 0x8b, 0x55, 0x34, 0x6d],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

type CachedSpirv = Arc<Result<Vec<u32>, String>>;

static SHADER_CACHE: OnceLock<Mutex<HashMap<[u8; 32], CachedSpirv>>> = OnceLock::new();

fn shader_cache() -> &'static Mutex<HashMap<[u8; 32], CachedSpirv>> {
    SHADER_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

struct Blake3Feed<'a>(&'a mut blake3::Hasher);

impl std::hash::Hasher for Blake3Feed<'_> {
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    fn finish(&self) -> u64 {
        0
    }
}

fn shader_hash(code: &[u8], opts: &SpirvTranslateOptions) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    std::hash::Hash::hash(
        &backend::shader_options_for_code(code, opts, false),
        &mut Blake3Feed(&mut hasher),
    );
    hasher.update(&(code.len() as u64).to_le_bytes());
    hasher.update(code);
    *hasher.finalize().as_bytes()
}

pub(crate) fn translate_cached(code: &[u8], opts: &SpirvTranslateOptions) -> CachedSpirv {
    let key = shader_hash(code, opts);
    {
        let cache = shader_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
    }
    let result = backend::translate_gfx10_to_spirv(code, opts);
    let arc = Arc::new(result);
    let mut cache = shader_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.entry(key).or_insert_with(|| arc.clone()).clone()
}

type CachedCompiled = Arc<Result<pengvin_shader::CompiledShader, String>>;

/// Not cached: the precompile's looks at stage sizes, largest first, would fill the cache's 256
/// entries with up to 3 GiB of SPIR-V cleared before the builds asked again (#1562). Unpatched:
/// a look only sizes, and must leave the literal sampler slots to the build.
fn translate_once(code: &[u8], opts: &SpirvTranslateOptions) -> CachedCompiled {
    Arc::new(backend::translate_gfx10_unpatched_compiled(code, opts))
}

fn stage_size(input: &StageInput, code: &[u8], opts: &SpirvTranslateOptions) -> Option<StageSize> {
    let compiled = translate_once(code, opts);
    let compiled = (*compiled).as_ref().ok()?;
    let spirv_key = compiled
        .literal_samplers
        .is_empty()
        .then(|| input.spirv_key(&compiled.words));
    Some(StageSize::with_spirv_key(&compiled.words, spirv_key))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DispatchArgs {
    pub threads: [u32; 3],
    pub user: StageUser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StageKind {
    /// A vertex shader of the console's vertex ABI: s[0:1] the vertex buffer table, s2 the
    /// vertex offset.
    Vertex,
    /// A merged geometry stage (NGG primitive): s0..s7 are system values.
    Geometry,
    Mesh,
    Amplification,
    Pixel,
    Compute,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StageUser {
    pub kind: StageKind,
    pub sgprs: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) struct Targets {
    pub colors: [u32; 8],
    pub count: u8,
    pub depth: u32,
    pub stencil: u32,
    pub samples: u32,
    pub topology_type: u32,
    /// Drawn as the console's rect list on a card without one: our geometry stage is bound behind
    /// the vertex stage, and `topology_type` is the triangle list it is drawn as.
    pub rect: bool,
    /// Drawn under a quad mask on a host whose pixel stages demote the pixels it hides: there a pixel
    /// stage that tests depth before the shader tests it after, so a hidden pixel writes no depth.
    pub masked: bool,
    pub mesh_statistics: bool,
    pub mesh_rows: bool,
}

/// `DB_SHADER_CONTROL.DEPTH_BEFORE_SHADER`.
const DEPTH_BEFORE_SHADER: u32 = 1 << 12;

enum CodeData {
    Raw(Box<[u8]>),
    Deflated(Box<[u8]>),
    Spilled { offset: u64, len: u32 },
}

struct CodeBytes {
    table_loads: [OnceLock<Box<[(u8, u32)]>>; 2],
    hash: [u8; 32],
    raw_len: usize,
    program_id: u32,
    interned: bool,
    data: CodeData,
}

const CODE_SPILL_BUF_CAP: usize = 256 << 10;
const SPILL_SLOW_US: u64 = 2_000;

struct SpillIoStats {
    reads: AtomicU64,
    lock_us: AtomicU64,
    read_us: AtomicU64,
    max_us: AtomicU64,
    slow_2ms: AtomicU64,
    title_reads: AtomicU64,
    title_us: AtomicU64,
    title_max_us: AtomicU64,
    title_slow_2ms: AtomicU64,
    appends: AtomicU64,
    append_us: AtomicU64,
}

static SPILL_IO: SpillIoStats = SpillIoStats::new();

impl SpillIoStats {
    const fn new() -> Self {
        Self {
            reads: AtomicU64::new(0),
            lock_us: AtomicU64::new(0),
            read_us: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
            slow_2ms: AtomicU64::new(0),
            title_reads: AtomicU64::new(0),
            title_us: AtomicU64::new(0),
            title_max_us: AtomicU64::new(0),
            title_slow_2ms: AtomicU64::new(0),
            appends: AtomicU64::new(0),
            append_us: AtomicU64::new(0),
        }
    }

    fn note_read(&self, title: bool, lock_wait_us: u64, read_us: u64) {
        let total = lock_wait_us.saturating_add(read_us);
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.lock_us.fetch_add(lock_wait_us, Ordering::Relaxed);
        self.read_us.fetch_add(read_us, Ordering::Relaxed);
        self.max_us.fetch_max(total, Ordering::Relaxed);
        if total >= SPILL_SLOW_US {
            self.slow_2ms.fetch_add(1, Ordering::Relaxed);
        }
        if title {
            self.title_reads.fetch_add(1, Ordering::Relaxed);
            self.title_us.fetch_add(total, Ordering::Relaxed);
            self.title_max_us.fetch_max(total, Ordering::Relaxed);
            if total >= SPILL_SLOW_US {
                self.title_slow_2ms.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn note_append(&self, us: u64) {
        self.appends.fetch_add(1, Ordering::Relaxed);
        self.append_us.fetch_add(us, Ordering::Relaxed);
    }

    fn any(&self) -> bool {
        self.reads.load(Ordering::Relaxed) > 0 || self.appends.load(Ordering::Relaxed) > 0
    }

    fn line(&self) -> String {
        format!(
            "spill_reads={} spill_lock_us={} spill_read_us={} spill_max_us={} spill_slow_2ms={} \
             spill_title_reads={} spill_title_us={} spill_title_max_us={} spill_title_slow_2ms={} \
             spill_appends={} spill_append_us={}",
            self.reads.load(Ordering::Relaxed),
            self.lock_us.load(Ordering::Relaxed),
            self.read_us.load(Ordering::Relaxed),
            self.max_us.load(Ordering::Relaxed),
            self.slow_2ms.load(Ordering::Relaxed),
            self.title_reads.load(Ordering::Relaxed),
            self.title_us.load(Ordering::Relaxed),
            self.title_max_us.load(Ordering::Relaxed),
            self.title_slow_2ms.load(Ordering::Relaxed),
            self.appends.load(Ordering::Relaxed),
            self.append_us.load(Ordering::Relaxed),
        )
    }
}

pub(crate) fn spill_io_stats() -> Option<String> {
    SPILL_IO.any().then(|| SPILL_IO.line())
}

struct CodeSpillWriter {
    buf: Vec<u8>,
    flushed: u64,
    len: u64,
    failed: bool,
}

struct CodeSpill {
    file: std::fs::File,
    /// Bytes `[0..flushed)` are already written to `file` via `pwrite` and never overwritten,
    /// so readers below `flushed` (`Ordering::Acquire`) can `pread` without taking `writer`.
    flushed: AtomicU64,
    writer: Mutex<CodeSpillWriter>,
}

impl CodeSpill {
    fn open_in(dir: &std::path::Path) -> Option<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir).ok()?;
        // Clean up any leftover spill files from processes that were SIGKILLed before close.
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.starts_with("code-blobs-")
                    && name.ends_with(".tmp")
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let pid = std::process::id();
        for _ in 0..16 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("code-blobs-{pid}-{seq}.tmp"));
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(true).create_new(true);
            match opts.open(&path) {
                Ok(file) => {
                    let _ = std::fs::remove_file(&path);
                    return Some(Self {
                        file,
                        flushed: AtomicU64::new(0),
                        writer: Mutex::new(CodeSpillWriter {
                            buf: Vec::with_capacity(CODE_SPILL_BUF_CAP),
                            flushed: 0,
                            len: 0,
                            failed: false,
                        }),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    fn flush_buf_locked(&self, w: &mut CodeSpillWriter) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt;
        if w.buf.is_empty() {
            return Ok(());
        }
        self.file.write_all_at(&w.buf, w.flushed)?;
        w.flushed += w.buf.len() as u64;
        w.buf.clear();
        self.flushed.store(w.flushed, Ordering::Release);
        Ok(())
    }

    fn append(&self, bytes: &[u8]) -> Option<(u64, u32)> {
        use std::os::unix::fs::FileExt;
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if w.failed {
            return None;
        }
        let len = u32::try_from(bytes.len()).ok()?;
        let offset = w.len;
        if w.buf.len() + bytes.len() > w.buf.capacity() {
            if self.flush_buf_locked(&mut w).is_err() {
                w.failed = true;
                return None;
            }
            if bytes.len() >= w.buf.capacity() {
                if self.file.write_all_at(bytes, w.flushed).is_err() {
                    w.failed = true;
                    return None;
                }
                w.flushed += bytes.len() as u64;
                w.len += bytes.len() as u64;
                self.flushed.store(w.flushed, Ordering::Release);
                return Some((offset, len));
            }
        }
        w.buf.extend_from_slice(bytes);
        w.len += bytes.len() as u64;
        Some((offset, len))
    }

    fn read_timed(&self, offset: u64, len: u32) -> std::io::Result<(Vec<u8>, u64)> {
        use std::os::unix::fs::FileExt;
        let end = offset + u64::from(len);
        if end <= self.flushed.load(Ordering::Acquire) {
            let mut out = vec![0u8; len as usize];
            self.file.read_exact_at(&mut out, offset)?;
            return Ok((out, 0));
        }
        let t_lock = pengvin_probe::ON.then(std::time::Instant::now);
        let lock_wait_us;
        {
            let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            lock_wait_us = t_lock.map_or(0, |t| t.elapsed().as_micros() as u64);
            if offset >= w.flushed {
                let lo = (offset - w.flushed) as usize;
                let hi = (end - w.flushed) as usize;
                return Ok((w.buf[lo..hi].to_vec(), lock_wait_us));
            }
            if end > w.flushed {
                self.flush_buf_locked(&mut w)?;
            }
        }
        let mut out = vec![0u8; len as usize];
        self.file.read_exact_at(&mut out, offset)?;
        Ok((out, lock_wait_us))
    }

}

static CODE_SPILL: OnceLock<Option<CodeSpill>> = OnceLock::new();

fn code_spill() -> Option<&'static CodeSpill> {
    CODE_SPILL
        .get_or_init(|| {
            CodeSpill::open_in(&super::object_store::shaders_dir())
                .or_else(|| CodeSpill::open_in(&std::env::temp_dir()))
        })
        .as_ref()
}

fn spill_code(bytes: &[u8]) -> Option<CodeData> {
    if bytes.len() <= 128 {
        return None;
    }
    let start = pengvin_probe::ON.then(std::time::Instant::now);
    let (offset, len) = code_spill()?.append(bytes)?;
    if let Some(start) = start {
        SPILL_IO.note_append(start.elapsed().as_micros() as u64);
    }
    Some(CodeData::Spilled { offset, len })
}

static CODE_STORE: OnceLock<Mutex<HashMap<[u8; 32], Weak<CodeBytes>>>> = OnceLock::new();

fn code_store() -> &'static Mutex<HashMap<[u8; 32], Weak<CodeBytes>>> {
    CODE_STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

impl Drop for CodeBytes {
    fn drop(&mut self) {
        if self.interned
            && let Some(store) = CODE_STORE.get()
            && let Ok(mut map) = store.lock()
            && map.get(&self.hash).is_some_and(|w| w.strong_count() == 0)
        {
            map.remove(&self.hash);
        }
    }
}

#[derive(Clone)]
pub(crate) struct CodeBlob(Arc<CodeBytes>);

impl CodeBlob {
    pub(super) fn table_loads(&self, wave64: bool) -> &[(u8, u32)] {
        self.0.table_loads[usize::from(wave64)].get_or_init(|| super::crumbs::stage_loads(&self.bytes(), wave64))
    }

    pub(crate) fn raw(code: Vec<u8>) -> Self {
        let raw_len = code.len();
        let program_id = pengvin_shader::spirv::program_id(&code);
        Self(Arc::new(CodeBytes {
            table_loads: Default::default(),
            hash: [0; 32],
            raw_len,
            program_id,
            interned: false,
            data: CodeData::Raw(code.into_boxed_slice()),
        }))
    }

    pub(crate) fn compact(code: Vec<u8>) -> Self {
        let hash = *blake3::hash(&code).as_bytes();
        if let Some(existing) = code_store()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&hash)
            .and_then(Weak::upgrade)
        {
            return Self(existing);
        }
        let raw_len = code.len();
        let program_id = pengvin_shader::spirv::program_id(&code);
        let data = spill_code(&code).unwrap_or_else(|| compress_code(code));
        let mut map = code_store().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&hash).and_then(Weak::upgrade) {
            return Self(existing);
        }
        let arc = Arc::new(CodeBytes {
            table_loads: Default::default(),
            hash,
            raw_len,
            program_id,
            interned: true,
            data,
        });
        map.insert(hash, Arc::downgrade(&arc));
        Self(arc)
    }

    pub(crate) fn program_id(&self) -> u32 {
        self.0.program_id
    }

    pub(crate) fn raw_len(&self) -> usize {
        self.0.raw_len
    }

    pub(crate) fn bytes(&self) -> Cow<'_, [u8]> {
        match &self.0.data {
            CodeData::Raw(bytes) => Cow::Borrowed(bytes),
            CodeData::Deflated(packed) => {
                let mut out = vec![0u8; self.0.raw_len];
                let (inflated, rc) = zlib_rs::decompress_slice(
                    &mut out,
                    packed,
                    zlib_rs::InflateConfig { window_bits: -15 },
                );
                debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
                debug_assert_eq!(inflated.len(), self.0.raw_len);
                Cow::Owned(out)
            }
            CodeData::Spilled { offset, len } => {
                let t0 = pengvin_probe::ON.then(std::time::Instant::now);
                let (out, lock_wait_us) = code_spill()
                    .expect("code spill file opened before Spilled CodeBlob was created")
                    .read_timed(*offset, *len)
                    .expect("reading spilled cold shader code");
                if let Some(t0) = t0 {
                    let total_us = t0.elapsed().as_micros() as u64;
                    SPILL_IO.note_read(
                        !super::compiler::on_worker(),
                        lock_wait_us,
                        total_us.saturating_sub(lock_wait_us),
                    );
                }
                debug_assert_eq!(out.len(), self.0.raw_len);
                Cow::Owned(out)
            }
        }
    }
}

fn compress_code(code: Vec<u8>) -> CodeData {
    if code.len() <= 128 {
        return CodeData::Raw(code.into_boxed_slice());
    }
    thread_local! {
        static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }
    const SCRATCH_CAP: usize = 256 << 10;
    let bound = zlib_rs::compress_bound(code.len());
    let config = zlib_rs::DeflateConfig {
        window_bits: -15,
        ..zlib_rs::DeflateConfig::new(1)
    };
    let packed = SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        if buf.len() < bound {
            buf.resize(bound, 0);
        }
        let (out, rc) = zlib_rs::compress_slice(&mut buf[..bound], &code, config);
        let kept = (rc == zlib_rs::ReturnCode::Ok && out.len() + 16 < code.len())
            .then(|| out.to_vec().into_boxed_slice());
        if buf.capacity() > SCRATCH_CAP {
            *buf = Vec::new();
        }
        kept
    });
    match packed {
        Some(bytes) => CodeData::Deflated(bytes),
        None => CodeData::Raw(code.into_boxed_slice()),
    }
}

pub(crate) type GraphicsPrograms = Arc<[(HwStage, CodeBlob, SpirvTranslateOptions)]>;

pub(crate) struct CompactCompute {
    pub stage: HwStage,
    pub wave64: bool,
    pub vgprs: u16,
    pub float_mode: u8,
    pub layout: Vec<pengvin_shader::native::RootParam>,
    pub used: Vec<pengvin_shader::UsedResource>,
    pub io: StageIo,
    pub code: CodeBlob,
    /// One of the reference's face programs (`d3d12x::ambient::face`): its shared memory is left
    /// unbounded, as theirs are.
    pub unbounded_lds: bool,
}

impl CompactCompute {
    fn from_native(p: NativeProgram, compact: bool) -> Self {
        let code = if compact { CodeBlob::compact(p.code) } else { CodeBlob::raw(p.code) };
        Self {
            stage: p.stage,
            wave64: p.wave64,
            vgprs: p.vgprs,
            float_mode: p.float_mode,
            layout: p.layout,
            used: p.used,
            io: p.io,
            code,
            unbounded_lds: super::ambient::face_now(),
        }
    }

    pub(crate) fn patched_code(&self) -> Cow<'_, [u8]> {
        let mut code = self.code.bytes();
        if let StageIo::Ps { patches, .. } = &self.io
            && !patches.is_empty()
        {
            let buf = code.to_mut();
            for p in patches {
                let at = p.offset as usize * 4;
                for (i, word) in p.code.iter().enumerate() {
                    buf[at + 4 * i..at + 4 * i + 4].copy_from_slice(&word.to_le_bytes());
                }
            }
        }
        code
    }

    pub(crate) fn to_native(&self) -> NativeProgram {
        NativeProgram {
            stage: self.stage,
            wave64: self.wave64,
            vgprs: self.vgprs,
            float_mode: self.float_mode,
            layout: self.layout.clone(),
            used: self.used.clone(),
            io: self.io.clone(),
            code: self.code.bytes().into_owned(),
        }
    }
}

struct InternedFixedState {
    hash: u64,
    interned: bool,
    state: FixedState,
}

static FIXED_STATES: OnceLock<Mutex<HashMap<u64, Vec<Weak<InternedFixedState>>>>> = OnceLock::new();

fn fixed_states() -> &'static Mutex<HashMap<u64, Vec<Weak<InternedFixedState>>>> {
    FIXED_STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

impl Drop for InternedFixedState {
    fn drop(&mut self) {
        if self.interned
            && let Some(store) = FIXED_STATES.get()
            && let Ok(mut map) = store.lock()
            && let Some(bucket) = map.get_mut(&self.hash)
        {
            bucket.retain(|w| w.strong_count() > 0);
            if bucket.is_empty() {
                map.remove(&self.hash);
            }
        }
    }
}

#[derive(Clone)]
struct FixedStateRef(Arc<InternedFixedState>);

impl FixedStateRef {
    fn raw(state: FixedState) -> Self {
        Self(Arc::new(InternedFixedState {
            hash: 0,
            interned: false,
            state,
        }))
    }

    fn intern(state: FixedState) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        state.hash(&mut hasher);
        let hash = hasher.finish();
        // Hold any upgraded probes until after releasing the table lock so dropping the last
        // strong reference never re-enters `FIXED_STATES` from `InternedFixedState::drop`.
        let mut probed: Vec<Arc<InternedFixedState>> = Vec::new();
        let mut found = None;
        let mut map = fixed_states().lock().unwrap_or_else(|e| e.into_inner());
        let bucket = map.entry(hash).or_default();
        bucket.retain(|w| match w.upgrade() {
            Some(arc) => {
                if found.is_none() && arc.state == state {
                    found = Some(arc);
                } else {
                    probed.push(arc);
                }
                true
            }
            None => false,
        });
        let result = if let Some(existing) = found {
            Self(existing)
        } else {
            let arc = Arc::new(InternedFixedState {
                hash,
                interned: true,
                state,
            });
            bucket.push(Arc::downgrade(&arc));
            Self(arc)
        };
        drop(map);
        drop(probed);
        result
    }
}

impl std::ops::Deref for FixedStateRef {
    type Target = FixedState;
    fn deref(&self) -> &FixedState {
        &self.0.state
    }
}

struct ComputeTemplate {
    tables: Arc<super::crumbs::Tables>,
    program: Arc<CompactCompute>,
    plain: ObjectCell,
    counted: ObjectCell,
}

impl ComputeTemplate {
    fn new(program: Arc<CompactCompute>) -> Self {
        Self {
            program,
            tables: Arc::default(),
            plain: ObjectCell::empty(),
            counted: ObjectCell::empty(),
        }
    }

    fn cell(&self, counted: bool) -> &ObjectCell {
        if counted { &self.counted } else { &self.plain }
    }
}

struct GraphicsTemplate {
    tables: Arc<super::crumbs::Tables>,
    programs: GraphicsPrograms,
    state: FixedStateRef,
    first: OnceLock<Box<Variant>>,
    variants: Mutex<Vec<Arc<Variant>>>,
}

struct Variant {
    targets: Targets,
    draw: super::draw_state::DrawState,
    cell: ObjectCell,
}

enum PipelineKind {
    Graphics(GraphicsTemplate),
    Compute(ComputeTemplate),
    StateObject,
}

/// Title-thread hitch policy knobs (`PENGVIN_HITCH_*`): runtime-only. These are parsed
/// once here and never reach `SpirvTranslateOptions`, `shader_hash`, or any object or
/// variant key, so they cannot change cache identity between runs.
struct HitchCfg {
    /// `auto`: droppable geometry may budget-wait, then drop and enqueue. Legacy
    /// (`PENGVIN_HITCH_POLICY=0/off/legacy`): always block, as before this policy.
    auto: bool,
    /// Shared per-frame waiting budget over all recording threads, in milliseconds.
    budget_ms: u64,
    /// `pso_wait` warn threshold in milliseconds; `0` disables the log (counters stay).
    hitch_ms: u64,
}

fn hitch_env_ms(name: &str, default: u64) -> u64 {
    match std::env::var(name) {
        Ok(value) => value.trim().parse::<u64>().unwrap_or_else(|_| {
            tracing::warn!(name, value = %value, "invalid {name}: using the default");
            default
        }),
        Err(_) => default,
    }
}

fn hitch_cfg() -> &'static HitchCfg {
    static CFG: OnceLock<HitchCfg> = OnceLock::new();
    CFG.get_or_init(|| {
        let auto = match std::env::var("PENGVIN_HITCH_POLICY") {
            Ok(value) if value == "0" || value == "off" || value == "legacy" => false,
            Ok(value) if value.is_empty() || value == "auto" || value == "1" => true,
            Ok(value) => {
                tracing::warn!(value = %value, "unknown PENGVIN_HITCH_POLICY: using auto");
                true
            }
            Err(_) => true,
        };
        HitchCfg {
            auto,
            budget_ms: hitch_env_ms("PENGVIN_HITCH_BUDGET_MS", 500).min(60_000),
            hitch_ms: hitch_env_ms("PENGVIN_HITCH_MS", 50),
        }
    })
}

/// The frame budget's spent time: `(frame, spent)`, one for all threads together. A
/// claimant takes all the budget left and gives back what it did not use, so one
/// frame's slow makes cannot stall every recording thread in turn.
fn frame_spent() -> &'static Mutex<(u64, Duration)> {
    static SPENT: OnceLock<Mutex<(u64, Duration)>> = OnceLock::new();
    SPENT.get_or_init(|| Mutex::new((u64::MAX, Duration::ZERO)))
}

fn hitch_claim(frame: u64, budget: Duration) -> Duration {
    let mut spent = frame_spent().lock().unwrap_or_else(|e| e.into_inner());
    if spent.0 != frame {
        *spent = (frame, Duration::ZERO);
    }
    let left = budget.saturating_sub(spent.1);
    spent.1 += left;
    left
}

fn hitch_refund(frame: u64, claimed: Duration, used: Duration) {
    let mut spent = frame_spent().lock().unwrap_or_else(|e| e.into_inner());
    if spent.0 == frame {
        spent.1 = spent.1.saturating_sub(claimed - used.min(claimed));
    }
}

/// Hitch meanwhile-attribution (YOTIKZ Y8 port): title-thread time spent on
/// pipelines a draw/dispatch asked for before they were made, snapshotted
/// at each present by [`presented`] so a >=250 ms present gap can name what
/// the title threads were doing meanwhile. Attribution only: nothing here
/// waits, drops, or reorders any present/submit/compile work.
///
/// Gate: `PENGVIN_HITCH_TRACE` read once (`OnceLock`); unset, or any value
/// but `"0"`, enables the gap lines; `"0"` disables them entirely (the
/// atomic counters still accumulate, which is a couple of `Relaxed` adds
/// on the not-made-yet path only).
fn hitch_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| match std::env::var("PENGVIN_HITCH_TRACE") {
        Ok(value) => value.trim() != "0",
        Err(_) => true,
    })
}

/// What title threads spent on pipelines a draw or dispatch asked for before
/// they were made: the time, summed over the threads, in microseconds
/// ([`HITCH_SPENT_US`]), and the asks ([`HITCH_SPENT_ASKS`]).
static HITCH_SPENT_US: AtomicU64 = AtomicU64::new(0);
static HITCH_SPENT_ASKS: AtomicU64 = AtomicU64::new(0);

/// An ask for a pipeline not made yet (`peek` miss in `compute_bound` /
/// `graphics_bound`), counted into [`HITCH_SPENT_US`] when dropped.
struct HitchSpent(Instant);

impl HitchSpent {
    fn begin() -> HitchSpent {
        HITCH_SPENT_ASKS.fetch_add(1, Ordering::Relaxed);
        HitchSpent(Instant::now())
    }
}

impl Drop for HitchSpent {
    fn drop(&mut self) {
        HITCH_SPENT_US.fetch_add(self.0.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// A present this long or longer after the previous one is a hitch.
const HITCH_GAP: Duration = Duration::from_millis(250);

/// Called at each present (from `backend::present_planes`) with the time
/// since the previous one. The counter snapshot refreshes on every call,
/// so a logged gap names what happened since the previous present: the
/// title threads' ask time/count ([`HitchSpent`]), the `pso_wait`s and
/// drops meanwhile, and the stage objects made meanwhile from blobs vs
/// compiled (`compiler::hitch_snapshot`, cumulative; the 5 s window tally
/// swaps those to zero). The first 100 hitches are said, then one in ten.
/// A hitch none of this accounts for was something else.
pub(crate) fn presented(since: Duration) {
    if !hitch_trace_enabled() {
        return;
    }
    static AT: std::sync::Mutex<[u64; 9]> = std::sync::Mutex::new([0; 9]);
    static SAID: AtomicU64 = AtomicU64::new(0);
    let h = crate::d3d12x::compiler::hitch_snapshot();
    let now = [
        HITCH_SPENT_US.load(Ordering::Relaxed),
        HITCH_SPENT_ASKS.load(Ordering::Relaxed),
        h[0], h[1], h[2], h[3], h[4], h[5], h[6],
    ];
    let before = std::mem::replace(&mut *AT.lock().unwrap_or_else(|e| e.into_inner()), now);
    if since < HITCH_GAP {
        return;
    }
    let n = SAID.fetch_add(1, Ordering::Relaxed);
    if n >= 100 && n % 10 != 0 {
        return;
    }
    let d = |i: usize| now[i].saturating_sub(before[i]);
    tracing::info!("hitch: {:.0} ms between presents; meanwhile title threads: {:.0} ms (summed over threads) on {} pipeline asks not made yet ({} pso_waits, {} dropped, {:.0} ms waited); stage objects made meanwhile: {} from blobs ({:.0} ms), {} compiled ({:.0} ms)", since.as_secs_f64() * 1e3, d(0) as f64 / 1e3, d(1), d(3), d(4), d(2) as f64 / 1e3, d(5), d(6) as f64 / 1e3, d(7), d(8) as f64 / 1e3);
}

/// No drop recorded for this cell yet.
const NO_DROPPED_FRAME: u64 = u64::MAX;

enum CellState {
    Empty,
    Making,
    Ready(Option<Arc<Bound>>),
    Failed,
}

struct ObjectCell {
    inner: Mutex<CellState>,
    changed: Condvar,
    noted: AtomicBool,
    dropped_frame: AtomicU64,
}

impl ObjectCell {
    fn empty() -> Self {
        Self {
            inner: Mutex::new(CellState::Empty),
            changed: Condvar::new(),
            noted: AtomicBool::new(false),
            dropped_frame: AtomicU64::new(NO_DROPPED_FRAME),
        }
    }

    /// The bound pipeline if it is already made: never waits, never makes.
    fn peek(&self) -> Option<Arc<Bound>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &*inner {
            CellState::Ready(Some(bound)) => Some(Arc::clone(bound)),
            _ => None,
        }
    }

    fn is_making(&self) -> bool {
        matches!(&*self.inner.lock().unwrap_or_else(|e| e.into_inner()), CellState::Making)
    }

    fn is_failed(&self) -> bool {
        matches!(&*self.inner.lock().unwrap_or_else(|e| e.into_inner()), CellState::Failed)
    }

    /// Claim the Empty -> Making transition; exactly one caller wins.
    fn begin_make(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(&*inner, CellState::Empty) {
            *inner = CellState::Making;
            true
        } else {
            false
        }
    }

    /// Publish the make's result (`None` = genuine failure, final for the run) and
    /// wake every waiter. Never called on a budget timeout: that stays `Making`
    /// for the enqueued worker completion.
    fn complete(&self, bound: Option<Bound>) -> Option<Arc<Bound>> {
        let result = bound.map(Arc::new);
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            *inner = if result.is_some() {
                CellState::Ready(result.clone())
            } else {
                CellState::Failed
            };
        }
        self.changed.notify_all();
        result
    }

    fn record_dropped(&self, frame: u64) {
        let recorded = frame.min(NO_DROPPED_FRAME - 1);
        let _ = self.dropped_frame.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            if cur == NO_DROPPED_FRAME || recorded > cur {
                Some(recorded)
            } else {
                None
            }
        });
    }

    fn dropped_at(&self) -> u64 {
        self.dropped_frame.load(Ordering::Relaxed)
    }

    /// Wait for the bound pipeline: to `deadline` if given (`None` returned on
    /// expiry while still `Making`), or without limit (legacy always-block).
    fn wait_ready(&self, deadline: Option<Instant>) -> Option<Arc<Bound>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let terminal: Option<Option<Arc<Bound>>> = match &*inner {
                CellState::Ready(bound) => Some(bound.clone()),
                CellState::Failed => Some(None),
                CellState::Empty | CellState::Making => None,
            };
            if let Some(result) = terminal {
                return result;
            }
            inner = match deadline {
                Some(d) => {
                    let Some(remaining) = d.checked_duration_since(Instant::now()) else {
                        return None;
                    };
                    if remaining.is_zero() {
                        return None;
                    }
                    let (guard, _timed_out) =
                        self.changed.wait_timeout(inner, remaining).unwrap_or_else(|e| e.into_inner());
                    guard
                }
                None => self.changed.wait(inner).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    fn get_or_make(&self, make: impl FnOnce() -> Option<Bound>) -> Option<Arc<Bound>> {
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let CellState::Ready(bound) = &*inner {
                return bound.clone();
            }
            if matches!(&*inner, CellState::Failed) {
                return None;
            }
        }
        if self.is_making() {
            return self.wait_ready(None);
        }
        if !self.begin_make() {
            // Lost the claim to a concurrent caller between the checks above.
            return self.wait_ready(None);
        }
        // The cell lock is dropped during the make; waiters park on `changed`.
        let bound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).ok().flatten();
        self.complete(bound)
    }
}

#[repr(C)]
pub(crate) struct PipelineState {
    object: Object,
    pub serial: usize,
    kind: PipelineKind,
    pub users: Arc<[StageUser]>,
    pub dispatch: Option<DispatchArgs>,
    source: Option<Arc<super::first_use::Origin>>,
    pub depth_bias: (f32, f32, f32),
    pub strip_cut: u32,
    pub root_flags: Option<u32>,
    pub compute: bool,
    pub mesh: bool,
    pub wave32: bool,
    pub depth_bounds: bool,
    derived_parts: Option<u8>,
    pub warmed: bool,
}

fn next_pipeline() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl PipelineState {
    fn graphics_template(&self) -> Option<&GraphicsTemplate> {
        match &self.kind {
            PipelineKind::Graphics(g) => Some(g),
            _ => None,
        }
    }

    fn compute_template(&self) -> Option<&ComputeTemplate> {
        match &self.kind {
            PipelineKind::Compute(c) => Some(c),
            _ => None,
        }
    }

    pub(super) fn mesh_rows(&self) -> bool {
        self.graphics_template().is_some_and(|g| matches!(&*g.programs, [(HwStage::Ms, _, opts)] if opts.mesh_rows))
    }

    pub(crate) fn writes_depth(&self) -> bool {
        self.graphics_template().is_none_or(|g| u32_at(&g.state.depth, 0) != 0 && u32_at(&g.state.depth, 4) != 0)
    }

    pub(crate) fn writes_stencil(&self) -> bool {
        self.graphics_template().is_none_or(|g| {
            u32_at(&g.state.depth, 12) != 0
                && (g.state.depth[17] != 0 || g.state.stencil_back_masks.is_some_and(|m| m[1] != 0))
        })
    }

    pub(crate) fn cull_and_front_face(&self) -> (u32, u32) {
        self.graphics_template().map_or((0, 0), |g| {
            (vk_cull_mode(u32_at(&g.state.rasterizer, 4)), vk_front_face(u32_at(&g.state.rasterizer, 8) != 0))
        })
    }

    pub(crate) fn tests_depth_or_stencil(&self) -> bool {
        self.graphics_template().is_none_or(|g| u32_at(&g.state.depth, 0) != 0 || u32_at(&g.state.depth, 12) != 0)
    }

    /// Whether a draw with this pipeline can be dropped for a frame or two while
    /// its stages are made on a compiler worker: depth-tested color geometry
    /// only. Compute, depth-only/shadow passes (no render targets: dropping
    /// casters poisons the shadow cache), fullscreen/no-depth graphics, mesh
    /// fallback pipelines, and quad-mask variants all stay lasting (blocking).
    pub(crate) fn is_async_droppable(&self, targets: &Targets) -> bool {
        let Some(t) = self.graphics_template() else {
            return false;
        };
        if self.mesh
            || targets.quad_mask
            || targets.count == 0
            || targets.depth == 0
            || t.programs.iter().any(|(s, ..)| *s == HwStage::Ms)
        {
            return false;
        }
        self.tests_depth_or_stencil()
    }

    pub(crate) fn shaders(&self) -> Option<super::crumbs::Shaders> {
        match &self.kind {
            PipelineKind::Compute(c) => Some(super::crumbs::Shaders::Compute(Arc::clone(&c.program))),
            PipelineKind::Graphics(g) => Some(super::crumbs::Shaders::Graphics(Arc::clone(&g.programs))),
            PipelineKind::StateObject => None,
        }
    }

    pub(crate) fn compute_bound(&self, counted: bool) -> Option<Arc<Bound>> {
        let c = self.compute_template()?;
        self.first_compute(c, counted);
        let cell = c.cell(counted);
        if let Some(bound) = cell.peek() {
            return Some(bound);
        }
        // Lasting: a dispatch's results are read by later passes, so compute
        // always makes (or waits) inline, unbounded. Telemetry only.
        let started = Instant::now();
        let _spent = HitchSpent::begin();
        let result = cell.get_or_make(|| use_compute(&c.program, counted));
        self.note_pso_wait(started, "lasting-compute", false, result.is_some());
        result
    }

    fn note_pso_wait(&self, started: Instant, pso_class: &str, dropped: bool, ready: bool) {
        let took = started.elapsed();
        crate::d3d12x::compiler::pso_wait(took, dropped);
        let threshold = hitch_cfg().hitch_ms;
        if threshold > 0 && took.as_millis() as u64 >= threshold {
            tracing::warn!(
                waited_ms = took.as_millis() as u64,
                pso_class,
                dropped,
                ready,
                programs = ?self.program_ids(),
                "pso_wait: the title waited for a stage object"
            );
        }
    }

    fn first_compute(&self, c: &ComputeTemplate, counted: bool) {
        let cell = c.cell(counted);
        if !cell.noted.load(Ordering::Relaxed) && !cell.noted.swap(true, Ordering::Relaxed) {
            super::first_use::note(super::first_use::Pending::Compute(
                Arc::clone(&c.program),
                counted,
                self.source.clone(),
            ));
        }
    }

    pub(crate) fn graphics_bound(&self, targets: &Targets) -> Option<(Arc<Bound>, super::draw_state::DrawState)> {
        let t = self.graphics_template()?;
        let cell = self.drawn_variant(t, targets);
        if let Some(bound) = cell.peek() {
            return Some(bound);
        }
        let droppable = hitch_cfg().auto && self.is_async_droppable(targets);
        let started = Instant::now();
        let _spent = HitchSpent::begin();
        let (result, dropped) = if droppable {
            self.graphics_bound_droppable(t, &cell, targets)
        } else {
            (cell.get_or_make(|| use_graphics(&t.programs, &t.state, targets, true)), false)
        };
        self.note_pso_wait(
            started,
            if droppable { "droppable" } else { "lasting" },
            dropped,
            result.is_some(),
        );
        result
    }

    /// Droppable path from `graphics_bound`: spend the frame's shared budget
    /// making (or waiting for) this variant; past the budget, drop the draw
    /// (the caller already skips on `None`) and finish the make on a compiler
    /// worker. Same-frame repeats return at once (`SkipInFlight`).
    fn graphics_bound_droppable(
        &self,
        t: &GraphicsTemplate,
        cell: &Arc<ObjectCell>,
        targets: &Targets,
    ) -> (Option<Arc<Bound>>, bool) {
        let frame = backend::presents_completed();
        let dropped = cell.dropped_at();
        if dropped != NO_DROPPED_FRAME && dropped >= frame {
            return (None, true);
        }
        let budget = Duration::from_millis(hitch_cfg().budget_ms);
        if cell.is_making() {
            // A worker (or an earlier frame's claimant) is already making it:
            // wait bounded by what is left of this frame's budget.
            let left = hitch_claim(frame, budget);
            if left.is_zero() {
                cell.record_dropped(frame);
                return (None, true);
            }
            let started = Instant::now();
            let result = cell.wait_ready(Some(started + left));
            hitch_refund(frame, left, started.elapsed());
            if result.is_some() || cell.is_failed() {
                return (result, false);
            }
            cell.record_dropped(frame);
            return (None, true);
        }
        let left = hitch_claim(frame, budget);
        if left.is_zero() {
            if cell.begin_make() {
                self.enqueue_graphics(cell, t, targets);
            }
            cell.record_dropped(frame);
            return (None, true);
        }
        if !cell.begin_make() {
            // A concurrent caller claimed the make after our checks: drop this
            // draw; the claimant (or its enqueued worker) publishes the cell.
            hitch_refund(frame, left, Duration::ZERO);
            cell.record_dropped(frame);
            return (None, true);
        }
        let started = Instant::now();
        match use_graphics_bounded(&t.programs, &t.state, targets, true, Some(started + left)) {
            Ok(Some(bound)) => {
                let result = cell.complete(Some(bound));
                hitch_refund(frame, left, started.elapsed());
                (result, false)
            }
            Ok(None) => {
                cell.complete(None);
                hitch_refund(frame, left, started.elapsed());
                (None, false)
            }
            Err(_) => {
                // The budget deadline passed while waiting for a stage maker:
                // stay Making, hand completion to a compiler worker, drop.
                self.enqueue_graphics(cell, t, targets);
                cell.record_dropped(frame);
                hitch_refund(frame, left, started.elapsed());
                (None, true)
            }
        }
    }

    /// Finish this cell's make on a compiler worker (First lane, the same pool
    /// and priority as precompile builds), publishing into the cell so the
    /// next frame's `peek` hits. The caller already claimed Empty -> Making.
    fn enqueue_graphics(&self, cell: &Arc<ObjectCell>, t: &GraphicsTemplate, targets: &Targets) {
        let cell = Arc::clone(cell);
        let programs = Arc::clone(&t.programs);
        let state = t.state.clone();
        let targets = *targets;
        crate::d3d12x::compiler::submit(move || {
            match use_graphics_bounded(&programs, &state, &targets, false, None) {
                Ok(Some(bound)) => {
                    cell.complete(Some(bound));
                }
                Ok(None) | Err(_) => {
                    cell.complete(None);
                }
            }
        });
    }

    fn drawn_variant(&self, t: &GraphicsTemplate, targets: &Targets) -> Arc<ObjectCell> {
        let (cell, made) = t.variant(targets);
        if !cell.noted.swap(true, Ordering::Relaxed) {
            super::first_use::note(super::first_use::Pending::Graphics(
                Box::new(FirstGraphics {
                    programs: Arc::clone(&t.programs),
                    state: t.state.clone(),
                    targets: *targets,
                    derived_parts: self.derived_parts,
                }),
                self.source.clone(),
            ));
        }
        if made && declared_targets(&t.state, self.mesh) != Some(*targets) {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    declared = ?declared_targets(&t.state, self.mesh),
                    drawn = ?targets,
                    "a draw's targets differ from its pipeline's declared formats: that variant is compiled at the draw"
                );
            });
        }
        cell
    }

    pub(crate) fn program_ids(&self) -> [u32; 4] {
        let mut ids = [0; 4];
        match &self.kind {
            PipelineKind::Compute(c) => ids[0] = c.program.code.program_id(),
            PipelineKind::Graphics(g) => {
                for (slot, (_, code, _)) in ids.iter_mut().zip(g.programs.iter()) {
                    *slot = code.program_id();
                }
            }
            PipelineKind::StateObject => {}
        }
        ids
    }

pub(crate) fn table_offsets(&self, user: u8) -> Option<&super::crumbs::Offsets> {
        use super::crumbs::Shaders;
        match &self.kind {
            PipelineKind::Compute(c) => c.tables.get(user, || Shaders::Compute(Arc::clone(&c.program))),
            PipelineKind::Graphics(g) => g.tables.get(user, || Shaders::Graphics(Arc::clone(&g.programs))),
            PipelineKind::StateObject => None,
        }
    }

pub(crate) fn draw_state(&self, targets: &Targets) -> Option<super::draw_state::DrawState> {
        let t = self.graphics_template()?;
        let desc = t.state.to_vk_desc(Vec::new(), targets, written_slots(&t.programs));
        Some(super::draw_state::DrawState::of(&desc))
    }
}

impl GraphicsTemplate {
    fn make_variant(&self, targets: &Targets) -> Variant {
        let desc = self.state.to_vk_desc(Vec::new(), targets, written_slots(&self.programs));
        Variant {
            targets: *targets,
            draw: super::draw_state::DrawState::of(&desc),
            cell: ObjectCell::empty(),
        }
    }

    fn other_variant(&self, targets: &Targets) -> Arc<Variant> {
        let mut variants = self.variants.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(variant) = variants.iter().find(|v| v.targets == *targets) {
            return Arc::clone(variant);
        }
        let variant = Arc::new(self.make_variant(targets));
        variants.push(Arc::clone(&variant));
        variant
    }
}

fn declared_targets(state: &FixedState, mesh: bool) -> Option<Targets> {
    let mut t = Targets {
        count: state.rtv_count.min(8) as u8,
        samples: state.samples.max(1),
        topology_type: if mesh { 0 } else { state.topology_type },
        ..Targets::default()
    };
    if !mesh && !(1..=4).contains(&t.topology_type) {
        return None;
    }
    if !t.samples.is_power_of_two() || t.samples > 64 {
        return None;
    }
    for k in 0..usize::from(t.count) {
        if state.rtv_formats[k] != 0 {
            t.colors[k] = backend::dxgi_to_vk_format(state.rtv_formats[k]);
            if t.colors[k] == 0 {
                return None;
            }
        }
    }
    if state.dsv_format != 0 {
        let family = crate::vk::image::depth_family(state.dsv_format).unwrap_or(state.dsv_format);
        t.depth = backend::dxgi_to_vk_format(family);
        if t.depth == 0 || backend::vk_format_aspect(t.depth) & backend::VK_IMAGE_ASPECT_DEPTH_BIT == 0 {
            return None;
        }
        if backend::vk_format_aspect(t.depth) & backend::VK_IMAGE_ASPECT_STENCIL_BIT != 0 {
            t.stencil = t.depth;
        }
    }
    Some(t)
}

impl PipelineState {
    fn derive(&self, template: &GraphicsTemplate, state: FixedStateRef, derived_parts: Option<u8>) -> PipelineState {
        let depth_bounds = state.depth_bounds;
        let depth_bias = state.depth_bias();
        let strip_cut = state.strip_cut;
        PipelineState {
            object: Object::new(&PIPELINE_FUNCTIONS),
            serial: next_pipeline(),
            kind: PipelineKind::Graphics(GraphicsTemplate {
                programs: Arc::clone(&template.programs),
                tables: Arc::clone(&template.tables),
                state,
                first: OnceLock::new(),
                variants: Mutex::new(Vec::new()),
            }),
            users: Arc::clone(&self.users),
            dispatch: None,
            source: self.source.clone(),
            depth_bias,
            strip_cut,
            root_flags: self.root_flags,
            compute: false,
            mesh: self.mesh,
            wave32: self.wave32,
            depth_bounds,
            derived_parts,
            warmed: false,
        }
    }
}

pub(crate) fn inspect<'a>(this: This) -> Option<&'a PipelineState> {
    if this.is_null() {
        return None;
    }
    let vtable = unsafe { *this.cast::<*const ()>() };
    if vtable != PIPELINE_FUNCTIONS.0.as_ptr().cast()
        && vtable != STATE_OBJECT_FUNCTIONS.0.as_ptr().cast()
    {
        return None;
    }
    Some(unsafe { &*this.cast::<PipelineState>() })
}

extern "win64" fn pipeline_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        PIPELINE,
        iid,
        object::is(iid, &PIPELINE_IIDS).then_some(this),
        out,
    )
}

extern "win64" fn state_object_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        PIPELINE,
        iid,
        object::is(iid, &STATE_OBJECT_IIDS).then_some(this),
        out,
    )
}

extern "win64" fn pipeline_release(this: This) -> u32 {
    object::release_boxed::<PipelineState>(this)
}

pub(crate) static PIPELINE_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = pipeline_query as *const ();
    f[2] = pipeline_release as *const ();
    f[7] = object::parent_device as *const ();
    Table(f)
};

pub(crate) static STATE_OBJECT_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = state_object_query as *const ();
    f[2] = pipeline_release as *const ();
    f[7] = object::parent_device as *const ();
    Table(f)
};

#[derive(Clone, Debug)]
struct FixedState {
    blend: [u8; 328],
    sample_mask: u32,
    rasterizer: [u8; 44],
    depth: [u8; 52],
    depth_bounds: bool,
    bias_units: Option<f32>,
    stencil_back_masks: Option<[u8; 2]>,
    strip_cut: u32,
    topology_type: u32,
    rtv_count: u32,
    rtv_formats: [u32; 8],
    dsv_format: u32,
    samples: u32,
}

impl PartialEq for FixedState {
    fn eq(&self, other: &Self) -> bool {
        self.blend == other.blend
            && self.sample_mask == other.sample_mask
            && self.rasterizer == other.rasterizer
            && self.depth == other.depth
            && self.depth_bounds == other.depth_bounds
            && self.bias_units.map(f32::to_bits) == other.bias_units.map(f32::to_bits)
            && self.stencil_back_masks == other.stencil_back_masks
            && self.strip_cut == other.strip_cut
            && self.topology_type == other.topology_type
            && self.rtv_count == other.rtv_count
            && self.rtv_formats == other.rtv_formats
            && self.dsv_format == other.dsv_format
            && self.samples == other.samples
    }
}

impl Eq for FixedState {}

impl Hash for FixedState {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.blend.hash(state);
        self.sample_mask.hash(state);
        self.rasterizer.hash(state);
        self.depth.hash(state);
        self.depth_bounds.hash(state);
        self.bias_units.map(f32::to_bits).hash(state);
        self.stencil_back_masks.hash(state);
        self.strip_cut.hash(state);
        self.topology_type.hash(state);
        self.rtv_count.hash(state);
        self.rtv_formats.hash(state);
        self.dsv_format.hash(state);
        self.samples.hash(state);
    }
}

impl Default for FixedState {
    fn default() -> Self {
        let mut s = Self {
            blend: [0; 328],
            sample_mask: u32::MAX,
            rasterizer: [0; 44],
            depth: [0; 52],
            depth_bounds: false,
            bias_units: None,
            stencil_back_masks: None,
            strip_cut: 0,
            topology_type: 3,
            rtv_count: 0,
            rtv_formats: [0; 8],
            dsv_format: 0,
            samples: 1,
        };
        s.rasterizer[0..4].copy_from_slice(&3u32.to_le_bytes());
        s.rasterizer[4..8].copy_from_slice(&3u32.to_le_bytes());
        for k in 0..8 {
            s.blend[8 + 40 * k + 36] = 0xF;
        }
        s
    }
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    b.get(off..off + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn f32_at(b: &[u8], off: usize) -> f32 {
    f32::from_bits(u32_at(b, off))
}

fn d3d_blend_to_vk(f: u32) -> u32 {
    match f {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 6,
        6 => 7,
        7 => 8,
        8 => 9,
        9 => 4,
        10 => 5,
        11 => 14,
        14 => 10,
        15 => 11,
        16 => 15,
        17 => 16,
        18 => 17,
        19 => 18,
        20 => 12,
        21 => 13,
        _ => 1,
    }
}

fn d3d_blend_op_to_vk(op: u32) -> u32 {
    match op {
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        _ => 0,
    }
}

fn d3d_compare_to_vk(c: u32) -> u32 {
    match c {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 6,
        8 => 7,
        _ => 1,
    }
}

fn d3d_stencil_op_to_vk(op: u32) -> u32 {
    match op {
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 6,
        8 => 7,
        _ => 0,
    }
}

fn blend_enabled(enable: u32, format: u32) -> bool {
    enable != 0 && format != 0 && backend::vk_format_class(format) == 0
}

impl FixedState {
    fn dual_source(&self, targets: &Targets) -> bool {
        let f = |i: usize| u32_at(&self.blend, 8 + 4 * i);
        targets.count != 0 && blend_enabled(f(0), targets.colors[0])
            && [2, 3, 5, 6].into_iter().any(|i| (16..=19).contains(&f(i)))
    }

    fn from_plain(desc: *const u8) -> Self {
        let mut s = Self::default();
        let r = |at: usize| unsafe { desc.add(at).cast::<u32>().read_unaligned() };
        unsafe {
            std::ptr::copy_nonoverlapping(desc.add(0x78), s.blend.as_mut_ptr(), 328);
            std::ptr::copy_nonoverlapping(desc.add(0x1c4), s.rasterizer.as_mut_ptr(), 44);
            std::ptr::copy_nonoverlapping(desc.add(0x1f0), s.depth.as_mut_ptr(), 52);
        }
        s.sample_mask = r(0x1c0);
        s.strip_cut = strip_cut_value(r(0x238));
        s.topology_type = r(0x23c);
        s.rtv_count = r(0x240).min(8);
        for (k, format) in s.rtv_formats.iter_mut().enumerate() {
            *format = r(0x244 + 4 * k);
        }
        s.dsv_format = r(0x264);
        s.samples = r(0x268).max(1);
        s.clear_pads();
        s
    }

    fn from_render_state(
        r: &native::RenderState,
        col_format: u32,
        shader_mask: u32,
        z_format: u32,
    ) -> Self {
        let mut s = Self::default();
        let d3d_factor = |f: u32| -> u32 {
            match f {
                0 => 1,
                1 => 2,
                2 => 3,
                3 => 4,
                4 => 5,
                5 => 6,
                6 => 7,
                7 => 8,
                8 => 9,
                9 => 10,
                10 => 11,
                13 => 14,
                14 => 15,
                15 => 16,
                16 => 17,
                17 => 18,
                18 => 19,
                19 => 20,
                20 => 21,
                _ => 2,
            }
        };
        let d3d_op = |c: u32| -> u32 {
            match c {
                1 => 2,
                2 => 4,
                3 => 5,
                4 => 3,
                _ => 1,
            }
        };
        let d3d_stencil_op = |o: u32| -> u32 {
            match o {
                1 => 2,
                3 => 3,
                5 => 4,
                6 => 5,
                7 => 6,
                8 => 7,
                9 => 8,
                _ => 1,
            }
        };

        s.blend[4..8].copy_from_slice(&1u32.to_le_bytes());
        for (t, &b) in r.blend.iter().enumerate() {
            let at = 8 + 40 * t;
            let write_mask = ((r.target_mask >> (4 * t)) & 0xf) as u8;
            let enable = (b >> 30) & 1;
            s.blend[at..at + 4].copy_from_slice(&enable.to_le_bytes());
            s.blend[at + 36] = write_mask;
            if enable != 0 {
                let (sc, comb, dc) = (b & 31, (b >> 5) & 7, (b >> 8) & 31);
                let (sa, ca, da) = if (b >> 29) & 1 != 0 {
                    ((b >> 16) & 31, (b >> 21) & 7, (b >> 24) & 31)
                } else {
                    (sc, comb, dc)
                };
                s.blend[at + 8..at + 12].copy_from_slice(&d3d_factor(sc).to_le_bytes());
                s.blend[at + 12..at + 16].copy_from_slice(&d3d_factor(dc).to_le_bytes());
                s.blend[at + 16..at + 20].copy_from_slice(&d3d_op(comb).to_le_bytes());
                s.blend[at + 20..at + 24].copy_from_slice(&d3d_factor(sa).to_le_bytes());
                s.blend[at + 24..at + 28].copy_from_slice(&d3d_factor(da).to_le_bytes());
                s.blend[at + 28..at + 32].copy_from_slice(&d3d_op(ca).to_le_bytes());
            }
        }

        let fill = if (r.mode_cntl >> 3) & 3 != 0 { 2u32 } else { 3u32 };
        let cull = match r.mode_cntl & 3 {
            0 => 1u32,
            1 => 2u32,
            2 => 3u32,
            _ => 1u32,
        };
        let front_ccw = u32::from((r.mode_cntl >> 2) & 1 == 0);
        let depth_bias = f32::from_bits(r.poly_offset[2]).round() as i32 as u32;
        // `PA_SU_POLY_OFFSET_FRONT_SCALE` holds the slope times 16 (the console's driver writes it so:
        // a desc slope of 1.8125 is the register's 29.0), and RADV multiplies the Vulkan slope by 16
        // again when it writes the register (`radv_emit_depth_bias_state`). The clamp and the
        // constant go to their registers unscaled on both sides.
        let slope = f32::from_bits(r.poly_offset[1]) / 16.0;
        let depth_clip = u32::from((r.clip_cntl >> 26) & 1 == 0);
        s.rasterizer[0..4].copy_from_slice(&fill.to_le_bytes());
        s.rasterizer[4..8].copy_from_slice(&cull.to_le_bytes());
        s.rasterizer[8..12].copy_from_slice(&front_ccw.to_le_bytes());
        s.rasterizer[12..16].copy_from_slice(&depth_bias.to_le_bytes());
        s.rasterizer[16..20].copy_from_slice(&r.poly_offset[0].to_le_bytes());
        s.rasterizer[20..24].copy_from_slice(&slope.to_le_bytes());
        s.rasterizer[24..28].copy_from_slice(&depth_clip.to_le_bytes());
        s.rasterizer[40..44].copy_from_slice(&u32::from(r.overestimates()).to_le_bytes());

        let dc = r.depth_control;
        let sc = r.stencil_control;
        s.depth_bounds = (dc >> 3) & 1 != 0;
        let depth_en = (dc >> 1) & 1;
        let depth_write = (dc >> 2) & 1;
        let depth_func = ((dc >> 4) & 7) + 1;
        let stencil_en = dc & 1;
        s.depth[0..4].copy_from_slice(&depth_en.to_le_bytes());
        s.depth[4..8].copy_from_slice(&depth_write.to_le_bytes());
        s.depth[8..12].copy_from_slice(&depth_func.to_le_bytes());
        s.depth[12..16].copy_from_slice(&stencil_en.to_le_bytes());
        s.depth[16] = ((r.stencil_ref_mask >> 8) & 0xff) as u8;
        s.depth[17] = ((r.stencil_ref_mask >> 16) & 0xff) as u8;

        let mut write_face = |dst_off: usize, sc_shift: u32, func: u32| {
            s.depth[dst_off..dst_off + 4]
                .copy_from_slice(&d3d_stencil_op((sc >> sc_shift) & 0xf).to_le_bytes());
            s.depth[dst_off + 4..dst_off + 8]
                .copy_from_slice(&d3d_stencil_op((sc >> (sc_shift + 8)) & 0xf).to_le_bytes());
            s.depth[dst_off + 8..dst_off + 12]
                .copy_from_slice(&d3d_stencil_op((sc >> (sc_shift + 4)) & 0xf).to_le_bytes());
            s.depth[dst_off + 12..dst_off + 16].copy_from_slice(&(func + 1).to_le_bytes());
        };
        write_face(20, 0, (dc >> 8) & 7);
        if (dc >> 7) & 1 != 0 {
            write_face(36, 12, (dc >> 20) & 7);
        } else {
            let front = s.depth[20..36].to_vec();
            s.depth[36..52].copy_from_slice(&front);
        }

        let _ = (col_format, shader_mask, z_format);
        s
    }

    fn depth_bias(&self) -> (f32, f32, f32) {
        (
            self.bias_units.unwrap_or(u32_at(&self.rasterizer, 12) as i32 as f32),
            f32_at(&self.rasterizer, 16),
            f32_at(&self.rasterizer, 20),
        )
    }

    unsafe fn read_stream_subobject(&mut self, kind: u32, at: *const u8) {
        let data = unsafe { at.add(4) };
        match kind {
            8 => {
                unsafe { std::ptr::copy_nonoverlapping(data, self.blend.as_mut_ptr(), 328) };
                clear_blend_pads(&mut self.blend);
            }
            9 => self.sample_mask = unsafe { data.cast::<u32>().read_unaligned() },
            10 => {
                unsafe { std::ptr::copy_nonoverlapping(data, self.rasterizer.as_mut_ptr(), 44) };
                self.bias_units = None;
            }
            11 => {
                unsafe { std::ptr::copy_nonoverlapping(data, self.depth.as_mut_ptr(), 52) };
                clear_depth_pads(&mut self.depth);
                self.stencil_back_masks = None;
                self.depth_bounds = false;
            }
            21 => {
                unsafe { std::ptr::copy_nonoverlapping(data, self.depth.as_mut_ptr(), 52) };
                clear_depth_pads(&mut self.depth);
                self.stencil_back_masks = None;
                self.depth_bounds = unsafe { data.add(52).cast::<u32>().read_unaligned() } != 0;
            }
            100 => {
                let d = unsafe { std::slice::from_raw_parts(data, 60) };
                self.depth[0..16].copy_from_slice(&d[0..16]);
                self.depth[16] = d[32];
                self.depth[17] = d[33];
                self.depth[20..36].copy_from_slice(&d[16..32]);
                self.depth[36..52].copy_from_slice(&d[36..52]);
                clear_depth_pads(&mut self.depth);
                self.stencil_back_masks = Some([d[52], d[53]]);
                self.depth_bounds = u32_at(d, 56) != 0;
            }
            101 | 102 => {
                let r = unsafe { std::slice::from_raw_parts(data, if kind == 101 { 44 } else { 40 }) };
                self.rasterizer = [0; 44];
                self.rasterizer[0..12].copy_from_slice(&r[0..12]);
                self.rasterizer[16..28].copy_from_slice(&r[16..28]);
                if kind == 101 {
                    self.rasterizer[28..44].copy_from_slice(&r[28..44]);
                } else {
                    self.rasterizer[36..44].copy_from_slice(&r[32..40]);
                }
                self.bias_units = Some(f32_at(r, 12));
            }
            13 => self.strip_cut = strip_cut_value(unsafe { data.cast::<u32>().read_unaligned() }),
            // Packed as in the native header: the type in the low nibble, a strip cut above it (seen: 0x13).
            14 => {
                let packed = unsafe { data.cast::<u32>().read_unaligned() };
                self.topology_type = packed & 0xf;
                if packed >> 4 != 0 {
                    self.strip_cut = strip_cut_value(packed >> 4);
                }
            }
            15 => {
                let count = unsafe { data.add(32).cast::<u32>().read_unaligned() };
                self.rtv_count = count.min(8);
                for (k, format) in self.rtv_formats.iter_mut().enumerate() {
                    *format = unsafe { data.add(4 * k).cast::<u32>().read_unaligned() };
                }
            }
            16 => self.dsv_format = unsafe { data.cast::<u32>().read_unaligned() },
            17 => self.samples = unsafe { data.cast::<u32>().read_unaligned() }.max(1),
            25..=29 => {
                static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SEEN.fetch_or(1 << kind, std::sync::atomic::Ordering::Relaxed) & (1 << kind) == 0 {
                    tracing::warn!(kind, "an Xbox pipeline subobject is not applied");
                }
            }
            _ => {}
        }
    }

    fn to_vk_desc(
        &self,
        stages: Vec<(u32, bool, Vec<u32>)>,
        targets: &Targets,
        written: u8,
    ) -> GraphicsPipelineDesc {
        let alpha_to_coverage = u32_at(&self.blend, 0) != 0;
        let independent = u32_at(&self.blend, 4) != 0;
        let mut logic_op_enable = false;
        let mut logic_op = 3u32;
        let count = usize::from(targets.count);
        let mut blend_attachments = Vec::with_capacity(count);
        let mut color_formats = Vec::with_capacity(count);
        for (k, &format) in targets.colors[..count].iter().enumerate() {
            let at = 8 + 40 * if independent { k } else { 0 };
            let f = |i: usize| u32_at(&self.blend, at + 4 * i);
            if f(1) != 0 {
                logic_op_enable = true;
                logic_op = f(8);
            }
            let mask = if format == 0 || written & (1 << k) == 0 {
                0
            } else {
                u32::from(self.blend[at + 36] & 0xF)
            };
            blend_attachments.push(VkPipelineColorBlendAttachmentState {
                blend_enable: u32::from(blend_enabled(f(0), format)),
                src_color_blend_factor: d3d_blend_to_vk(f(2)),
                dst_color_blend_factor: d3d_blend_to_vk(f(3)),
                color_blend_op: d3d_blend_op_to_vk(f(4)),
                src_alpha_blend_factor: d3d_blend_to_vk(f(5)),
                dst_alpha_blend_factor: d3d_blend_to_vk(f(6)),
                alpha_blend_op: d3d_blend_op_to_vk(f(7)),
                color_write_mask: mask,
            });
            color_formats.push(format);
        }

        let fill = u32_at(&self.rasterizer, 0);
        let cull = u32_at(&self.rasterizer, 4);
        let front_ccw = u32_at(&self.rasterizer, 8) != 0;
        let depth_bias_units = self.bias_units.unwrap_or(u32_at(&self.rasterizer, 12) as i32 as f32);
        let depth_bias_clamp = f32_at(&self.rasterizer, 16);
        let slope_scaled = f32_at(&self.rasterizer, 20);
        let depth_clip = u32_at(&self.rasterizer, 24) != 0;
        let conservative = u32_at(&self.rasterizer, 40) != 0;

        let depth_test = u32_at(&self.depth, 0) != 0;
        let depth_write = u32_at(&self.depth, 4) != 0;
        let depth_func = u32_at(&self.depth, 8);
        let stencil_test = u32_at(&self.depth, 12) != 0;
        let front_masks = [self.depth[16], self.depth[17]];
        let back_masks = self.stencil_back_masks.unwrap_or(front_masks);
        let stencil_face = |off: usize, [read_mask, write_mask]: [u8; 2]| VkStencilOpState {
            fail_op: d3d_stencil_op_to_vk(u32_at(&self.depth, off)),
            depth_fail_op: d3d_stencil_op_to_vk(u32_at(&self.depth, off + 4)),
            pass_op: d3d_stencil_op_to_vk(u32_at(&self.depth, off + 8)),
            compare_op: d3d_compare_to_vk(u32_at(&self.depth, off + 12)),
            compare_mask: u32::from(read_mask),
            write_mask: u32::from(write_mask),
            reference: 0,
        };

        let topology_type = match targets.topology_type {
            0 => self.topology_type,
            drawn => drawn,
        };
        let topology = match topology_type {
            1 => backend::VK_PRIMITIVE_TOPOLOGY_POINT_LIST,
            2 => backend::VK_PRIMITIVE_TOPOLOGY_LINE_LIST,
            4 => backend::VK_PRIMITIVE_TOPOLOGY_PATCH_LIST,
            _ => backend::VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
        };

        let depth_format = targets.depth;
        let stencil_format = targets.stencil;
        let depth_test = depth_test && depth_format != 0;
        let depth_write = depth_write && depth_format != 0;
        let stencil_test = stencil_test && stencil_format != 0;

        GraphicsPipelineDesc {
            stages,
            topology,
            polygon_mode: if fill == 2 { 1 } else { 0 }, // WIREFRAME=1, FILL=0
            cull_mode: vk_cull_mode(cull),
            front_face: vk_front_face(front_ccw),
            depth_clamp: !depth_clip,
            conservative,
            depth_bias: depth_bias_units != 0.0 || slope_scaled != 0.0,
            depth_bias_constant: depth_bias_units,
            depth_bias_clamp,
            depth_bias_slope: slope_scaled,
            depth_test,
            depth_write,
            depth_compare_op: d3d_compare_to_vk(depth_func),
            depth_bounds_test: self.depth_bounds && depth_format != 0,
            stencil_test,
            stencil_front: stencil_face(20, front_masks),
            stencil_back: stencil_face(36, back_masks),
            alpha_to_coverage,
            logic_op_enable,
            logic_op,
            blend_attachments,
            color_formats,
            depth_format,
            stencil_format,
            samples: targets.samples.max(1),
            sample_mask: self.sample_mask,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Bytecode {
    ptr: *const u8,
    len: usize,
}

fn bytecode_slice<'a>(bc: Bytecode) -> Option<&'a [u8]> {
    (!bc.ptr.is_null() && bc.len > 0)
        .then(|| unsafe { std::slice::from_raw_parts(bc.ptr, bc.len) })
}

fn read_slice<'a>(at: usize, n: usize) -> Option<&'a [u8]> {
    (at != 0 && n > 0 && n <= 16 << 20)
        .then(|| unsafe { std::slice::from_raw_parts(at as *const u8, n) })
}

fn container_programs(bytes: &[u8]) -> Result<Vec<NativeProgram>, String> {
    let c = Container::parse(bytes).map_err(|e| e.to_string())?;
    if let Some(part) = pengvin_shader::selected_native_part(&c) {
        let programs = if part.fourcc == FourCC(*b"FSPX") {
            native::fspx_program(part.data).map(|p| vec![p]).map_err(|e| e.to_string())
        } else {
            pengvin_shader::native_programs(part.data).map_err(|e| e.to_string())
        };
        return programs;
    }
    let mut tags = c
        .parts
        .iter()
        .map(|p| p.fourcc.to_string())
        .collect::<Vec<_>>();
    tags.sort();
    let key = tags.join(" ");
    let mut refused = REFUSED_CONTAINERS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let count = refused.entry(key.clone()).or_default();
    *count += 1;
    if *count == 1 {
        tracing::info!(tags = %key, "DXBC container refused: no DXIL/FSPX native shader part");
    }
    Err("DXBC container has no DXIL/FSPX native shader part".into())
}

static REFUSED_CONTAINERS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn pick(programs: &[NativeProgram], wanted: &[HwStage]) -> Option<NativeProgram> {
    wanted
        .iter()
        .find_map(|&w| programs.iter().find(|p| p.stage == w).cloned())
}

fn hw_stage_to_vk(stage: HwStage) -> u32 {
    match stage {
        HwStage::Vs | HwStage::Ls | HwStage::Es => VK_SHADER_STAGE_VERTEX_BIT,
        HwStage::Hs => VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,
        HwStage::Gs => VK_SHADER_STAGE_GEOMETRY_BIT,
        HwStage::Ps => VK_SHADER_STAGE_FRAGMENT_BIT,
        HwStage::Ms => VK_SHADER_STAGE_MESH_BIT_EXT,
        HwStage::As => VK_SHADER_STAGE_TASK_BIT_EXT,
        HwStage::Cs => VK_SHADER_STAGE_COMPUTE_BIT,
    }
}

fn options_for_stage(
    stage: HwStage,
    wave64: bool,
    vgprs: u16,
    float_mode: u8,
    used: &[pengvin_shader::UsedResource],
    io: &StageIo,
) -> SpirvTranslateOptions {
    let mut opts = SpirvTranslateOptions {
        stage,
        wave64,
        vgprs,
        float_mode,
        table_cbvs: pengvin_shader::spirv::table_cbv_resources(used),
        ..SpirvTranslateOptions::default()
    };
    match io {
        StageIo::Cs(cs) => {
            opts.user_sgprs = cs.user_sgprs();
            opts.lds_bytes = cs.lds_bytes();
            opts.threads = cs.threads;
            opts.compute_rsrc2 = cs.rsrc2;
        }
        StageIo::Ps {
            input_addr,
            db_shader_control,
            per_sample,
            formats,
            ..
        } => {
            opts.ps_input_addr = *input_addr;
            opts.db_shader_control = *db_shader_control;
            opts.ps_per_sample = *per_sample;
            if let Some(f) = formats {
                opts.ps_col_format = f.col;
                opts.ps_z_format = f.z;
            }
        }
        StageIo::Ms(ms) => {
            opts.lds_bytes = ms.lds_bytes;
            opts.threads = [ms.threads, 1, 1];
            opts.mesh_limits = [ms.threads, ms.max_vertices, ms.max_primitives];
            opts.vs_clip_cntl = ms.clip_cntl;
            opts.ngg_es_verts = ms.threads;
        }
        StageIo::As(io) => {
            opts.user_sgprs = io.cs.user_sgprs();
            opts.lds_bytes = io.cs.lds_bytes();
            opts.threads = io.cs.threads;
            opts.compute_rsrc2 = io.cs.rsrc2;
            opts.payload_bytes = io.payload_bytes;
        }
        StageIo::Vs { .. } | StageIo::None => {}
    }
    opts
}

fn options_for_native(p: &NativeProgram) -> SpirvTranslateOptions {
    let mut opts = options_for_stage(p.stage, p.wave64, p.vgprs, p.float_mode, &p.used, &p.io);
    opts.fwd_mask = backend::fwd_diag_mask_for(&p.code);
    opts.lz_normal = std::env::var_os("PENGVIN_LZ_NORMAL").is_some_and(|v| !v.is_empty() && v != "0");
    opts
}

fn options_for_compact(p: &CompactCompute) -> SpirvTranslateOptions {
    let mut opts = options_for_stage(p.stage, p.wave64, p.vgprs, p.float_mode, &p.used, &p.io);
    if p.unbounded_lds {
        opts.lds_bytes = 0;
    }
    opts
}

fn compute_options(cs: &NativeProgram, counted: bool) -> SpirvTranslateOptions {
    SpirvTranslateOptions {
        dispatch_threads: counted,
        ..options_for_native(cs)
    }
}

fn compact_compute_options(cs: &CompactCompute, counted: bool) -> SpirvTranslateOptions {
    SpirvTranslateOptions {
        dispatch_threads: counted,
        ..options_for_compact(cs)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) programs: String,
    pub(crate) why: Why,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    Translation(String),
    Driver(String),
    Unbuilt(&'static str),
    NotStored(&'static str),
}

impl Refusal {
    fn new(programs: String, why: Why) -> Option<Self> {
        Some(Self { programs, why })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Built {
    Cached,
    Compiled,
    Failed,
}

struct Misses {
    count: AtomicU64,
    ms: AtomicU64,
    longest_ms: AtomicU64,
    binaries: AtomicU64,
    binary_us: AtomicU64,
    exact_binaries: AtomicU64,
    exact_binary_us: AtomicU64,
    delta_binaries: AtomicU64,
    delta_binary_us: AtomicU64,
    spirv_shared: AtomicU64,
    spirv_shared_us: AtomicU64,
    shared: AtomicU64,
    shared_us: AtomicU64,
}

static MISSES: Misses = Misses::new();

impl Misses {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            ms: AtomicU64::new(0),
            longest_ms: AtomicU64::new(0),
            binaries: AtomicU64::new(0),
            binary_us: AtomicU64::new(0),
            exact_binaries: AtomicU64::new(0),
            exact_binary_us: AtomicU64::new(0),
            delta_binaries: AtomicU64::new(0),
            delta_binary_us: AtomicU64::new(0),
            spirv_shared: AtomicU64::new(0),
            spirv_shared_us: AtomicU64::new(0),
            shared: AtomicU64::new(0),
            shared_us: AtomicU64::new(0),
        }
    }

    fn note(&self, made: Made, took: std::time::Duration) {
        match made {
            Made::Compiled => {
                let ms = took.as_millis() as u64;
                self.count.fetch_add(1, Ordering::Relaxed);
                self.ms.fetch_add(ms, Ordering::Relaxed);
                self.longest_ms.fetch_max(ms, Ordering::Relaxed);
            }
            Made::Binary => {
                self.binaries.fetch_add(1, Ordering::Relaxed);
                self.binary_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
                self.exact_binaries.fetch_add(1, Ordering::Relaxed);
                self.exact_binary_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
            }
            Made::DeltaBinary => {
                self.binaries.fetch_add(1, Ordering::Relaxed);
                self.binary_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
                self.delta_binaries.fetch_add(1, Ordering::Relaxed);
                self.delta_binary_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
            }
            Made::Shared => {
                self.spirv_shared.fetch_add(1, Ordering::Relaxed);
                self.spirv_shared_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
            }
            Made::Registry => {
                self.shared.fetch_add(1, Ordering::Relaxed);
                self.shared_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
            }
        }
    }

    fn line(&self) -> String {
        format!(
            "from_binary={} from_binary_us={} exact_binary={} exact_binary_us={} delta_binary={} delta_binary_us={} spirv_shared={} spirv_shared_us={} shared={} shared_us={} misses={} missed_ms={} longest_miss_ms={}",
            self.binaries.load(Ordering::Relaxed),
            self.binary_us.load(Ordering::Relaxed),
            self.exact_binaries.load(Ordering::Relaxed),
            self.exact_binary_us.load(Ordering::Relaxed),
            self.delta_binaries.load(Ordering::Relaxed),
            self.delta_binary_us.load(Ordering::Relaxed),
            self.spirv_shared.load(Ordering::Relaxed),
            self.spirv_shared_us.load(Ordering::Relaxed),
            self.shared.load(Ordering::Relaxed),
            self.shared_us.load(Ordering::Relaxed),
            self.count.load(Ordering::Relaxed),
            self.ms.load(Ordering::Relaxed),
            self.longest_ms.load(Ordering::Relaxed)
        )
    }
}

pub(crate) fn object_stats() -> String {
    format!("objects={} {}", objects::Registry::global().len(), MISSES.line())
}

fn probe_stages(stages: &[MadeStage]) {
    use pengvin_probe::facts::Cache;
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<u64>>> = std::sync::Mutex::new(None);
    if !pengvin_probe::attached() {
        return;
    }
    for stage in stages {
        let cache = match stage.made {
            Made::Registry | Made::Shared => Cache::Memory,
            Made::Binary | Made::DeltaBinary => Cache::Disk,
            Made::Compiled => Cache::Miss,
        };
        let shader = u64::from(stage.program);
        let took = stage.took.as_nanos() as u64;
        pengvin_probe::emit!(Compile { shader, cache, took });
        let fresh = SEEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(stage.object.shader());
        if fresh {
            pengvin_probe::emit!(Variant { shader, driver: stage.object.shader(), bytes: 0 });
        }
    }
}

pub(crate) fn probe_programs(pso: &PipelineState, metas: &[(HwStage, &[u8])]) {
    use pengvin_probe::facts::Stage;
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<u32>>> = std::sync::Mutex::new(None);
    if !pengvin_probe::attached() {
        return;
    }
    let note = |id: u32, stage: HwStage, bytes: usize| {
        if id == 0 || !SEEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(id) {
            return;
        }
        let meta = metas.iter().find(|(known, _)| *known == stage).map(|(_, meta)| *meta);
        let hash = meta.and_then(super::shipped::source_hash).map_or(0, |hash| u64::from_le_bytes(hash[..8].try_into().unwrap_or_default()));
        let stage = match stage {
            HwStage::Vs | HwStage::Es | HwStage::Ls => Stage::Vertex,
            HwStage::Hs => Stage::Hull,
            HwStage::Gs => Stage::Geometry,
            HwStage::Ps => Stage::Pixel,
            HwStage::Ms => Stage::Mesh,
            HwStage::As => Stage::Amplification,
            HwStage::Cs => Stage::Compute,
        };
        pengvin_probe::emit!(Shader { id: u64::from(id), hash, stage, bytes: bytes as u64 });
    };
    match &pso.kind {
        PipelineKind::Compute(c) => note(c.program.code.program_id(), HwStage::Cs, c.program.code.raw_len()),
        PipelineKind::Graphics(g) => {
            for (stage, code, _) in g.programs.iter() {
                note(code.program_id(), *stage, code.raw_len());
            }
        }
        PipelineKind::StateObject => {}
    }
}

fn used_in_title(stages: &[MadeStage], programs: &str, kind: &str, variant: impl FnOnce() -> [u8; 32]) {
    probe_stages(stages);
    keep_after_title(stages);
    let mut variant = Some(variant);
    let mut journal: Option<(String, &'static str)> = None;
    for stage in stages {
        MISSES.note(stage.made, stage.took);
        if stage.made == Made::Registry {
            continue;
        }
        let from_binary = matches!(stage.made, Made::Binary | Made::DeltaBinary);
        crate::d3d12x::compiler::built(false, from_binary);
        crate::d3d12x::compiler::in_play_split(from_binary, stage.took);
        if from_binary {
            continue;
        }
        let made_here = if stage.made == Made::Shared {
            "given the driver object of a stage with the same SPIR-V"
        } else {
            "compiled on the title's thread"
        };
        let (variant, before) = journal.get_or_insert_with(|| {
            let key = variant.take().map_or([0; 32], |key| key());
            let before = if super::first_use::used_before(&key) { "used in an earlier run" } else { "first used in this run" };
            (crate::d3d12x::precompile::hex(&key), before)
        });
        tracing::info!(
            seconds = stage.took.as_secs_f64(),
            "a stage the title uses was not ready: programs {programs} ({kind}, variant {variant}, {before}), stage {:#x} of program {:08x}, object {}; translated where it was not and {made_here}, at the draw or dispatch that asked for it",
            stage.object.stage(),
            stage.program,
            crate::d3d12x::precompile::hex(stage.object.key()),
        );
    }
}

/// A stage the title's thread had to make (`Compiled`, or `DeltaBinary` or `Shared` under a new key) is
/// written to the object store on a compiler worker, so the next start finds it as `Binary`.
/// The precompile cannot rebuild these: they come from programs it has no source for (#1576).
fn keep_after_title(stages: &[MadeStage]) {
    let keep: Vec<MadeStage> = stages.iter().filter(|stage| kept_after_title(stage.made)).cloned().collect();
    if keep.is_empty() {
        return;
    }
    crate::d3d12x::compiler::submit_later(move || {
        let Some(vk) = backend::get().filter(|vk| vk.keeps_objects()) else {
            return;
        };
        if let Err(why) = store_objects(vk, &keep) {
            tracing::warn!(%why, "a stage the title's thread made was not stored: the next start makes it again");
        }
    });
}

fn kept_after_title(made: Made) -> bool {
    matches!(made, Made::Compiled | Made::DeltaBinary | Made::Shared)
}

pub(crate) enum ComputeStep<'a> {
    Translating,
    Translated(&'a [u32]),
    Untranslated(&'a str),
    Created(Result<(), &'a str>),
}

#[derive(Clone)]
struct MadeStage {
    object: Arc<StageObject>,
    made: Made,
    took: std::time::Duration,
    program: u32,
}

fn compute_input(vk: &backend::VkBackend, code: &[u8], opts: &SpirvTranslateOptions) -> StageInput {
    StageInput {
        translation: shader_hash(code, opts),
        stage: VK_SHADER_STAGE_COMPUTE_BIT,
        link: objects::Link::default(),
        subgroups: vk.shader_object_subgroups(VK_SHADER_STAGE_COMPUTE_BIT, opts.wave64),
    }
}

fn make_compute(
    vk: &backend::VkBackend,
    code: &[u8],
    opts: &SpirvTranslateOptions,
    seen: &mut dyn FnMut(ComputeStep<'_>),
) -> Result<MadeStage, Refusal> {
    let program = pengvin_shader::spirv::program_id(code);
    let name = || format!("Cs-{program:08x}");
    let input = compute_input(vk, code, opts);
    let _naming = backend::naming(|| format!("key={} programs=Cs:{program:08x}", crate::d3d12x::precompile::hex(&input.translation)));
    let seen = RefCell::new(seen);
    let translated: RefCell<Option<CachedSpirv>> = RefCell::new(None);
    let _making = pengvin_probe::span!("pipeline: a compute program is made");
    let started = std::time::Instant::now();
    let made = objects::stage(
        vk,
        &input,
        &|key| vk.stored_object(key),
        &|sk| vk.stored_object_by_spirv(sk),
        &|| {
        (seen.borrow_mut())(ComputeStep::Translating);
        let spirv = translate_cached(code, opts);
        match &*spirv {
            Ok(words) => (seen.borrow_mut())(ComputeStep::Translated(words)),
            Err(why) => (seen.borrow_mut())(ComputeStep::Untranslated(why)),
        }
        *translated.borrow_mut() = Some(spirv.clone());
        spirv
    });
    let took = started.elapsed();
    let translated = translated.into_inner();
    match made {
        Ok((object, made)) => {
            if made == Made::DeltaBinary {
                vk.record_delta_hit();
            }
            if made == Made::Compiled {
                (seen.borrow_mut())(ComputeStep::Created(Ok(())));
            }
            Ok(MadeStage { object, made, took, program })
        }
        Err(why) => match translated.as_deref() {
            Some(Ok(_)) => {
                (seen.borrow_mut())(ComputeStep::Created(Err(&why)));
                tracing::warn!(%why, "compute stage object creation failed");
                Err(Refusal { programs: name(), why: Why::Driver(why) })
            }
            _ => {
                tracing::warn!(%why, "compute shader SPIR-V translation failed");
                Err(Refusal { programs: name(), why: Why::Translation(why) })
            }
        },
    }
}

/// The merged object a precompile made for this program, when one was recorded and its binary
/// is still taken: never translated here, the program's own object stands in otherwise.
fn use_merged(vk: &backend::VkBackend, input: &StageInput, program: u32, counted: bool) -> Option<Bound> {
    let (merged, variant) = vk.stored_merged(&input.key())?;
    let original = input.translation;
    let started = std::time::Instant::now();
    let input = StageInput { translation: merged, ..*input };
    let mut unstored = true;
    let bound = objects::stage(vk, &input, &|key| vk.stored_object(key), &|_| None, &|| {
        Arc::new(Err("a merged program is not translated at its first use".to_string()))
    }, &mut unstored)
    .and_then(|(object, made)| {
        let bound = Bound::merged(Arc::clone(&object), variant)?;
        let stage = MadeStage { object, made, took: started.elapsed(), program };
        used_in_title(&[stage], &format!("{program:08x}"), "merged compute", || compute_key_from_hash(&original, counted));
        Ok(bound)
    });
    match &bound {
        Ok(_) => tracing::info!(program = format_args!("{program:08x}"), variant, "a compute program bound as a variant of its merged object"),
        Err(why) => tracing::warn!(program = format_args!("{program:08x}"), %why, "a merged program's object did not bind: its own is made"),
    }
    bound.ok()
}

fn use_compute(cs: &CompactCompute, counted: bool) -> Option<Bound> {
    let vk = backend::get()?;
    let opts = compact_compute_options(cs, counted);
    let code = cs.patched_code();
    if backend::shader_target().nvidia_shapes
        && let Some(bound) = use_merged(vk, &compute_input(vk, &code, &opts), cs.code.program_id(), counted)
    {
        return Some(bound.of_programs([cs.code.program_id(), 0, 0, 0]));
    }
    let stage = make_compute(vk, &code, &opts, &mut |_| {}).ok()?;
    used_in_title(
        std::slice::from_ref(&stage),
        &format!("{:08x}", cs.code.program_id()),
        if counted { "compute, counted dispatch" } else { "compute" },
        || compute_key_from_hash(&shader_hash(&code, &opts), counted),
    );
    Bound::compute(stage.object)
        .inspect_err(|why| tracing::error!(%why, "a compute stage's object cannot be bound: its dispatches are skipped"))
        .ok()
        .map(|bound| bound.of_programs([cs.code.program_id(), 0, 0, 0]))
}

/// `in_store` is false for a key whose stored entry made no object and was not rewritten since
/// (unreadable or refused by the driver): that entry is replaced.
fn needs_storing(made: Made, in_store: bool) -> bool {
    match made {
        Made::Binary => false,
        Made::Compiled => true,
        Made::Registry | Made::Shared | Made::DeltaBinary => !in_store,
    }
}

fn store_objects(vk: &backend::VkBackend, stages: &[MadeStage]) -> Result<(), String> {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !vk.keeps_objects() {
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!("the shader object store keeps nothing in this run: precompiled stage objects are not saved");
        }
        return Ok(());
    }
    for stage in stages {
        let key = stage.object.key();
        let in_store = !stage.object.unstored() && vk.object_is_stored(key);
        if !needs_storing(stage.made, in_store) {
            continue;
        }
        let binary = vk.shader_object_binary(stage.object.shader())?;
        vk.store_object_with_spirv(
            key,
            stage.object.spirv_key(),
            stage.made == Made::Compiled,
            &binary,
        )
        .map_err(|e| format!("the binary of stage object {} was not stored: {e}", crate::d3d12x::precompile::hex(key)))?;
        stage.object.mark_stored();
    }
    Ok(())
}

fn stored(vk: &backend::VkBackend, name: impl FnOnce() -> String, stages: &[MadeStage]) -> (Built, Option<Refusal>) {
    if let Err(why) = store_objects(vk, stages) {
        tracing::warn!(%why, "a precompiled stage object's binary is not in the store");
        return (Built::Failed, Refusal::new(name(), Why::NotStored("a stage object's binary was not stored")));
    }
    let compiled = stages.iter().any(|stage| stage.made == Made::Compiled);
    (if compiled { Built::Compiled } else { Built::Cached }, None)
}

fn compute_key_from_hash(program_hash: &[u8; 32], counted: bool) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[u8::from(counted)]);
    h.update(program_hash);
    *h.finalize().as_bytes()
}

pub(crate) fn compute_key(cs: &NativeProgram, counted: bool) -> [u8; 32] {
    let opts = compute_options(cs, counted);
    compute_key_from_hash(&shader_hash(&cs.patched_code(), &opts), counted)
}

pub(crate) fn compact_compute_key(cs: &CompactCompute, counted: bool) -> [u8; 32] {
    let opts = compact_compute_options(cs, counted);
    let code = cs.patched_code();
    compute_key_from_hash(&shader_hash(&code, &opts), counted)
}

pub(crate) struct FirstGraphics {
    pub key: [u8; 32],
    state: FixedStateRef,
    targets: Targets,
    derived_parts: Option<u8>,
}

impl FirstGraphics {
    pub(crate) fn targets(&self) -> Targets {
        self.targets
    }

    pub(crate) fn derived_patches(&self) -> Option<Vec<u8>> {
        self.derived_parts.map(|parts| canonical_patches(&self.state, parts))
    }
}

fn variant_key(programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)], state: &FixedState, targets: &Targets) -> [u8; 32] {
    let (staged, keys) = staged_programs(programs, state, targets);
    staged_key(&staged, &keys, state, targets)
}

fn staged_key(staged: &Staged<'_>, keys: &[[u8; 32]], state: &FixedState, targets: &Targets) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    for ((stage, _, opts), key) in staged.iter().zip(keys) {
        h.update(&hw_stage_to_vk(*stage).to_le_bytes());
        h.update(&[u8::from(opts.wave64)]);
        h.update(key);
    }
    h.update(&state.blend);
    h.update(&state.sample_mask.to_le_bytes());
    h.update(&state.rasterizer);
    h.update(&state.depth);
    h.update(&[u8::from(state.depth_bounds)]);
    h.update(&state.bias_units.map_or([0xff; 5], |b| {
        let [a, b2, c, d] = b.to_le_bytes();
        [1, a, b2, c, d]
    }));
    h.update(&state.stencil_back_masks.map_or([0xff; 3], |[r, w]| [1, r, w]));
    h.update(&state.strip_cut.to_le_bytes());
    h.update(&state.topology_type.to_le_bytes());
    h.update(&state.rtv_count.to_le_bytes());
    for fmt in state.rtv_formats {
        h.update(&fmt.to_le_bytes());
    }
    h.update(&state.dsv_format.to_le_bytes());
    h.update(&state.samples.to_le_bytes());
    for c in targets.colors {
        h.update(&c.to_le_bytes());
    }
    h.update(&[targets.count, written_slots(staged)]);
    for v in [targets.depth, targets.stencil, targets.samples, targets.topology_type] {
        h.update(&v.to_le_bytes());
    }
    if targets.rect {
        h.update(b"rect stage");
    }
    *h.finalize().as_bytes()
}

pub(crate) struct Shipped {
    pso: PipelineState,
    targets: Targets,
}

impl Shipped {
    pub(crate) fn key(&self) -> [u8; 32] {
        let t = self.pso.graphics_template().expect("a shipped graphics pipeline");
        variant_key(&t.programs, &t.state, &self.targets)
    }

    pub(crate) fn build(&self) -> (Built, Option<Refusal>) {
        let t = self.pso.graphics_template().expect("a shipped graphics pipeline");
        precompile_graphics(&t.programs, &t.state, &self.targets)
    }

    pub(crate) fn translations(
        &self,
        visit: &mut EachTranslation<'_>,
    ) {
        let t = self.pso.graphics_template().expect("a shipped graphics pipeline");
        graphics_translations(&t.programs, &t.state, &self.targets, visit);
    }

    pub(crate) fn objects(&self, vk: &backend::VkBackend, visit: &mut EachObject<'_>) {
        let t = self
            .pso
            .graphics_template()
            .expect("a shipped graphics pipeline");
        let subgroups = |stage, wave64| vk.shader_object_subgroups(stage, wave64);
        graphics_objects(&t.programs, &t.state, &self.targets, Rects::of(vk, &self.targets), &subgroups, visit);
    }
}

/// None where the translator refuses the stage.
pub(crate) type StageWords<'a> = dyn Fn() -> Option<StageSize> + 'a;

pub(crate) type EachObject<'a> = dyn FnMut([u8; 32], &StageWords<'_>) + 'a;

/// Visits a stage's key and what translates it, timed.
pub(crate) type EachTranslation<'a> = dyn FnMut(&'static str, [u8; 32], &dyn Fn() -> (std::time::Duration, Vec<u32>)) + 'a;

fn graphics_objects(
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
    rects: Rects,
    subgroups: &dyn Fn(u32, bool) -> StageSubgroups,
    visit: &mut EachObject<'_>,
) {
    let (staged, keys) = staged_programs(programs, state, targets);
    let rect = rects == (Rects::Ours { bound: true });
    // A rect stage is made from its partners' SPIR-V: each is translated once for both.
    let kept: Vec<std::cell::OnceCell<CachedCompiled>> = (0..staged.len()).map(|_| Default::default()).collect();
    let translated = |at: usize| {
        let once = || translate_once(&staged[at].1, &staged[at].2);
        if rect { kept[at].get_or_init(once).clone() } else { once() }
    };
    for planned in stage_plan(&staged, &keys, rects, subgroups) {
        let words = || match planned.source {
            Source::Title(at) => {
                let compiled = translated(at);
                let compiled = (*compiled).as_ref().ok()?;
                let spirv_key = compiled
                    .literal_samplers
                    .is_empty()
                    .then(|| planned.input.spirv_key(&compiled.words));
                Some(StageSize::with_spirv_key(&compiled.words, spirv_key))
            }
            Source::Rect { .. } => {
                let spirv = planned_spirv_with(&staged, planned.source, &|at| {
                    let compiled = translated(at);
                    Arc::new(
                        (*compiled)
                            .as_ref()
                            .map(|c| c.words.clone())
                            .map_err(String::clone),
                    )
                })
                .ok()?;
                let words = (*spirv).as_ref().ok()?;
                let spirv_key = Some(planned.input.spirv_key(words));
                Some(StageSize::with_spirv_key(words, spirv_key))
            }
        };
        visit(planned.input.key(), &words);
    }
}

fn hw_stage_tag(stage: HwStage) -> &'static str {
    match stage {
        HwStage::Ls => "ls",
        HwStage::Hs => "hs",
        HwStage::Es => "es",
        HwStage::Gs => "gs",
        HwStage::Vs => "vs",
        HwStage::Ps => "ps",
        HwStage::Ms => "ms",
        HwStage::Cs => "cs",
        HwStage::As => "as",
    }
}

fn graphics_translations(
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
    visit: &mut EachTranslation<'_>,
) {
    let (staged, keys) = staged_programs(programs, state, targets);
    for ((stage, code, opts), key) in staged.iter().zip(keys) {
        visit(hw_stage_tag(*stage), key, &|| timed_translation(code, opts));
    }
}

pub(crate) fn compute_translation(
    cs: &NativeProgram,
    counted: bool,
    visit: &mut EachTranslation<'_>,
) {
    let opts = compute_options(cs, counted);
    let code = cs.patched_code();
    visit("cs", shader_hash(&code, &opts), &|| timed_translation(&code, &opts));
}

pub(crate) fn compute_objects(
    vk: &backend::VkBackend,
    cs: &NativeProgram,
    counted: bool,
    visit: &mut EachObject<'_>,
) {
    let opts = compute_options(cs, counted);
    let code = cs.patched_code();
    let input = compute_input(vk, &code, &opts);
    let words = || stage_size(&input, &code, &opts);
    visit(input.key(), &words);
}

fn timed_translation(code: &[u8], opts: &SpirvTranslateOptions) -> (std::time::Duration, Vec<u32>) {
    let _translating = pengvin_probe::span!("pipeline: a program is translated");
    let started = std::time::Instant::now();
    let words = backend::translate_gfx10_to_spirv(code, opts);
    let took = started.elapsed();
    if let Err(why) = &words {
        eprintln!("{}", refused_line(pengvin_shader::spirv::program_id(code), why));
    }
    (took, words.unwrap_or_default())
}

fn refused_line(program: u32, why: &str) -> String {
    format!("translation refused {program:08x}: {}", why.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub(crate) enum ShippedGraphics {
    Ready(Box<Shipped>),
    Refused,
    UnknownTargets,
}

pub(crate) fn native_graphics_state(g: &super::shipped::Graphics) -> Option<PipelineState> {
    let vertex = if g.primitive.is_some() { None } else { g.vertex };
    let (stages, mut state, _) = build_native_graphics_from_slices(g.header, g.pixel, vertex, g.primitive)?;
    state.declare_native(g.targets);
    Some(build_graphics_pso(stages, state, false))
}

pub(crate) fn shipped_graphics(g: &super::shipped::Graphics) -> ShippedGraphics {
    let Some(pso) = native_graphics_state(g) else {
        return ShippedGraphics::Refused;
    };
    match pso.graphics_template().and_then(|t| declared_targets(&t.state, pso.mesh)) {
        Some(targets) => ShippedGraphics::Ready(Box::new(Shipped { pso, targets })),
        None => ShippedGraphics::UnknownTargets,
    }
}

impl PipelineState {
    pub(crate) fn variant_key(&self, targets: &Targets) -> Option<[u8; 32]> {
        let t = self.graphics_template()?;
        Some(variant_key(&t.programs, &t.state, targets))
    }

    pub(crate) fn build_variant(&self, targets: &Targets) -> (Built, Option<Refusal>) {
        let Some(t) = self.graphics_template() else {
            return (Built::Failed, Refusal::new(String::new(), Why::Unbuilt("no graphics template")));
        };
        precompile_graphics(&t.programs, &t.state, targets)
    }

    pub(crate) fn variant_translations(
        &self,
        targets: &Targets,
        visit: &mut EachTranslation<'_>,
    ) {
        if let Some(t) = self.graphics_template() {
            graphics_translations(&t.programs, &t.state, targets, visit);
        }
    }

    pub(crate) fn variant_objects(
        &self,
        targets: &Targets,
        vk: &backend::VkBackend,
        visit: &mut EachObject<'_>,
    ) {
        if let Some(t) = self.graphics_template() {
            let subgroups = |stage, wave64| vk.shader_object_subgroups(stage, wave64);
            graphics_objects(&t.programs, &t.state, targets, Rects::of(vk, targets), &subgroups, visit);
        }
    }

    pub(crate) fn compute_program(&self) -> Option<NativeProgram> {
        Some(self.compute_template()?.program.to_native())
    }

}

pub(crate) fn build_shipped_compute(cs: &NativeProgram, counted: bool) -> (Built, Option<Refusal>) {
    build_shipped_compute_seen(cs, counted, &mut |_| {})
}

pub(crate) fn build_shipped_compute_seen(
    cs: &NativeProgram,
    counted: bool,
    seen: &mut dyn FnMut(ComputeStep<'_>),
) -> (Built, Option<Refusal>) {
    let opts = compute_options(cs, counted);
    let code = cs.patched_code();
    build_compute_code_seen(&code, &opts, seen)
}

/// The translation options of `cs` with its code left out: programs that share them may merge.
/// A table CBV's register (`lower_bound`) is left out: the translator finds table CBVs by user
/// data and table offset alone, so two programs that differ only there translate alike, and the
/// merged program translates with the first one's options. Only for grouping: every program's
/// own key still holds its registers.
pub(crate) fn compute_options_key(cs: &NativeProgram, counted: bool) -> [u8; 32] {
    let mut opts = compute_options(cs, counted);
    for cbv in &mut opts.table_cbvs {
        cbv.lower_bound = 0;
    }
    shader_hash(&[], &opts)
}

/// The merged code of near-identical compute programs that share their options, and the
/// options it translates with.
fn merged_compute(members: &[&NativeProgram], counted: bool) -> Result<(Vec<u8>, SpirvTranslateOptions), String> {
    let first = members.first().ok_or("no programs to merge")?;
    let shared = compute_options_key(first, counted);
    if members.iter().any(|cs| compute_options_key(cs, counted) != shared) {
        return Err("merged programs differ in their options".into());
    }
    let codes: Vec<Vec<u8>> = members.iter().map(|cs| cs.patched_code()).collect();
    let programs: Vec<&[u8]> = codes.iter().map(Vec::as_slice).collect();
    let merged = pengvin_shader::merge::merge(&programs)?;
    let opts = compute_options(first, counted);
    pengvin_shader::spirv::merged::keeps_facts(&programs, &merged, &backend::shader_options(&opts, false)).map_err(|e| e.to_string())?;
    let opts = SpirvTranslateOptions { variants: Some(merged.variants), ..opts };
    Ok((merged.code, opts))
}

/// Whether `members` merge, each keeping what the translator knows at its instructions.
pub(crate) fn merges(members: &[&NativeProgram], counted: bool) -> bool {
    merged_compute(members, counted).is_ok()
}

pub(crate) fn merged_compute_key(members: &[&NativeProgram], counted: bool) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"merged");
    for cs in members {
        h.update(&compute_key(cs, counted));
    }
    *h.finalize().as_bytes()
}

pub(crate) fn merged_compute_translation(
    members: &[&NativeProgram],
    counted: bool,
    visit: &mut EachTranslation<'_>,
) {
    if let Ok((code, opts)) = merged_compute(members, counted) {
        visit("cs", shader_hash(&code, &opts), &|| timed_translation(&code, &opts));
    }
}

pub(crate) fn merged_compute_objects(
    vk: &backend::VkBackend,
    members: &[&NativeProgram],
    counted: bool,
    visit: &mut EachObject<'_>,
) {
    if let Ok((code, opts)) = merged_compute(members, counted) {
        let input = compute_input(vk, &code, &opts);
        let words = || stage_size(&input, &code, &opts);
        visit(input.key(), &words);
    }
}

/// The merged object of near-identical compute programs, with a record per program of the
/// merged object and the variant it runs as ([`use_merged`]).
pub(crate) fn build_merged_compute(members: &[&NativeProgram], counted: bool) -> (Built, Option<Refusal>) {
    let name = || members.iter().map(|cs| format!("Cs-{:08x}", pengvin_shader::spirv::program_id(&cs.code))).collect::<Vec<_>>().join("+");
    let Some(vk) = backend::get() else {
        return (Built::Failed, Refusal::new(name(), Why::Unbuilt("no device")));
    };
    let (code, opts) = match merged_compute(members, counted) {
        Ok(merged) => merged,
        Err(why) => return (Built::Failed, Refusal::new(name(), Why::Translation(why))),
    };
    let stage = match make_compute(vk, &code, &opts, &mut |_| {}) {
        Ok(stage) => stage,
        Err(refusal) => return (Built::Failed, Some(refusal)),
    };
    let built = stored(vk, name, std::slice::from_ref(&stage));
    if built.0 == Built::Failed {
        return built;
    }
    let translation = shader_hash(&code, &opts);
    for (variant, cs) in members.iter().enumerate() {
        let key = compute_input(vk, &cs.patched_code(), &compute_options(cs, counted)).key();
        if let Err(e) = vk.store_merged(&key, &translation, variant as u32) {
            tracing::warn!(%e, "a merged program's record was not stored");
            return (Built::Failed, Refusal::new(name(), Why::NotStored("a merged program's record was not stored")));
        }
    }
    built
}

/// Uses `backend::shader_target`, which opens the device unless `backend::translate_for` ran first.
pub(crate) fn translate_shipped_compute(cs: &NativeProgram, counted: bool) -> Result<Vec<u32>, String> {
    backend::translate_gfx10_to_spirv(&cs.patched_code(), &compute_options(cs, counted))
}

fn build_compute_code_seen(
    code: &[u8],
    opts: &SpirvTranslateOptions,
    seen: &mut dyn FnMut(ComputeStep<'_>),
) -> (Built, Option<Refusal>) {
    let name = || format!("Cs-{:08x}", pengvin_shader::spirv::program_id(code));
    let Some(vk) = backend::get() else {
        return (Built::Failed, Refusal::new(name(), Why::Unbuilt("no device")));
    };
    match make_compute(vk, code, opts, seen) {
        Ok(stage) => stored(vk, name, std::slice::from_ref(&stage)),
        Err(refusal) => (Built::Failed, Some(refusal)),
    }
}

fn build_compute_pso(cs: NativeProgram, compact: bool) -> PipelineState {
    let opts = options_for_native(&cs);
    let wave32 = !cs.wave64;
    let program = Arc::new(CompactCompute::from_native(cs, compact));
    PipelineState {
        object: Object::new(&PIPELINE_FUNCTIONS),
        serial: next_pipeline(),
        kind: PipelineKind::Compute(ComputeTemplate::new(program)),
        users: Arc::default(),
        dispatch: Some(DispatchArgs {
            threads: opts.threads,
            user: StageUser { kind: StageKind::Compute, sgprs: opts.user_sgprs },
        }),
        source: None,
        depth_bias: (0.0, 0.0, 0.0),
        strip_cut: 0,
        root_flags: None,
        compute: true,
        mesh: false,
        wave32,
        depth_bounds: false,
        derived_parts: None,
        warmed: false,
    }
}

fn output_kinds(targets: &Targets, written: u8) -> [u8; 8] {
    std::array::from_fn(|k| if written & (1 << k) != 0 { backend::vk_format_class(targets.colors[k]) } else { 0 })
}

fn written_slots<C>(programs: &[(HwStage, C, SpirvTranslateOptions)]) -> u8 {
    let Some((_, _, ps)) = programs.iter().find(|(s, _, _)| *s == HwStage::Ps) else {
        return 0;
    };
    if ps.ps_col_format == 0 && ps.ps_shader_mask == 0 {
        return 0xff;
    }
    native::export_slots(ps.ps_col_format, ps.ps_shader_mask)
        .into_iter()
        .flatten()
        .fold(0u8, |m, s| m | (1 << s))
}

type Staged<'a> = Vec<(HwStage, Cow<'a, [u8]>, SpirvTranslateOptions)>;

fn staged_programs<'a>(
    programs: &'a [(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
) -> (Staged<'a>, Vec<[u8; 32]>) {
    let kinds = output_kinds(targets, written_slots(programs));
    let mut staged: Staged<'a> = programs
        .iter()
        .map(|(stage, code, opts)| {
            let mut opts = opts.clone();
            if *stage == HwStage::Ps {
                opts.ps_output_kinds = kinds;
                opts.ps_dual_source = state.dual_source(targets);
                if targets.masked && backend::shader_target().quad_mask_word {
                    opts.db_shader_control &= !DEPTH_BEFORE_SHADER;
                }
            } else if *stage == HwStage::Ms {
                opts.mesh_statistics = targets.mesh_statistics;
                opts.mesh_rows &= targets.mesh_rows && !targets.mesh_statistics;
            }
            (*stage, code.bytes(), opts)
        })
        .collect();
    let keys = leave_unread_outputs(&mut staged);
    (staged, keys)
}

type OutputCell = Arc<OnceLock<Option<[u64; 4]>>>;
static OUTPUTS: std::sync::LazyLock<Mutex<HashMap<[u8; 32], OutputCell>>> = std::sync::LazyLock::new(Default::default);
static OUTPUT_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
static NEW_OUTPUTS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
const MASKS: &str = "stage-masks.bin";
const MASK_RECORD: usize = 80;
const MASK_MAGIC: &[u8; 8] = b"PVMASK01";

pub(super) fn load_outputs(dir: &std::path::Path) {
    if !super::object_store::ObjectStore::keeps() {
        return;
    }
    let (data, writable) = super::first_use::records_in(dir, MASKS, MASK_MAGIC, |body| body.len() / MASK_RECORD * MASK_RECORD);
    let mut outputs = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
    for row in data.chunks_exact(MASK_RECORD) {
        if blake3::hash(&row[..64]).as_bytes()[..16] != row[64..] {
            continue;
        }
        let key: [u8; 32] = row[..32].try_into().unwrap();
        let mask = std::array::from_fn(|i| u64::from_le_bytes(row[32 + 8 * i..40 + 8 * i].try_into().unwrap()));
        outputs.entry(key).or_insert_with(|| Arc::new(OnceLock::from(Some(mask))));
    }
    if writable {
        let _ = OUTPUT_DIR.set(dir.to_owned());
    }
}

pub(super) fn flush_outputs() {
    let Some(dir) = OUTPUT_DIR.get() else { return };
    let bytes = std::mem::take(&mut *NEW_OUTPUTS.lock().unwrap_or_else(|e| e.into_inner()));
    if !bytes.is_empty() && super::object_store::ObjectStore::keeps()
        && !super::first_use::append_fixed(dir, MASKS, MASK_MAGIC, MASK_RECORD, &bytes)
    {
        NEW_OUTPUTS.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&bytes);
    }
}

fn outputs_of(
    key: [u8; 32],
    code: &[u8],
    opts: &SpirvTranslateOptions,
    find: fn(&[u8], &pengvin_shader::ShaderOptions) -> Option<[u64; 4]>,
) -> Option<[u64; 4]> {
    let cell = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_default().clone();
    *cell.get_or_init(|| {
        let mask = find(code, &backend::shader_options(opts, false))?;
        if OUTPUT_DIR.get().is_some() && super::object_store::ObjectStore::keeps() {
            let mut row = [0u8; MASK_RECORD];
            row[..32].copy_from_slice(&key);
            for (word, bits) in row[32..64].chunks_exact_mut(8).zip(mask) {
                word.copy_from_slice(&bits.to_le_bytes());
            }
            let hash = blake3::hash(&row[..64]);
            row[64..].copy_from_slice(&hash.as_bytes()[..16]);
            NEW_OUTPUTS.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&row);
        }
        Some(mask)
    })
}

fn leave_unread_outputs<C: AsRef<[u8]>>(staged: &mut [(HwStage, C, SpirvTranslateOptions)]) -> Vec<[u8; 32]> {
    let mut keys: Vec<_> = staged.iter().map(|(_, code, opts)| shader_hash(code.as_ref(), opts)).collect();
    if staged.iter().any(|(stage, ..)| matches!(stage, HwStage::Gs | HwStage::Hs | HwStage::Ls | HwStage::Es)) {
        return keys;
    }
    let Some(producer) = staged.iter().position(|(stage, ..)| matches!(stage, HwStage::Vs | HwStage::Ms)) else {
        return keys;
    };
    let reads = match staged.iter().position(|(stage, ..)| *stage == HwStage::Ps) {
        Some(i) => {
            let (_, code, opts) = &staged[i];
            outputs_of(keys[i], code.as_ref(), opts, pengvin_shader::spirv::pixel_reads)
        }
        None => Some([0; 4]),
    };
    let (_, code, opts) = &mut staged[producer];
    if let Some(reads) = reads
        && let Some(writes) = outputs_of(keys[producer], code.as_ref(), opts, pengvin_shader::spirv::written_outputs)
    {
        let masks = if opts.stage == HwStage::Ms && !opts.mesh_statistics && backend::shader_target().native_lanes() {
            reads
        } else {
            [reads.into_iter().fold(0, |a, b| a | b); 4]
        };
        let used = masks.map(|bits| bits & writes[0]);
        if used != writes {
            opts.pixel_reads = Some(used);
            keys[producer] = shader_hash(code.as_ref(), opts);
        }
    }
    keys
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Title(usize),
    Rect { vertex: Option<usize>, pixel: Option<usize> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Planned {
    input: StageInput,
    source: Source,
}

/// How a stage set meets the console's rect list on this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rects {
    /// The card draws rect lists, or has no geometry stages and refuses the draw.
    Card,
    /// Our geometry stage makes the rectangles. Every vertex stage is made to feed it as well as the
    /// pixel stage, so one vertex object serves both kinds of draw; `bound` adds the geometry stage.
    Ours { bound: bool },
}

impl Rects {
    fn of(vk: &backend::VkBackend, targets: &Targets) -> Self {
        if vk.rects_through_our_stage() { Rects::Ours { bound: targets.rect } } else { Rects::Card }
    }
}

fn stage_plan(
    staged: &[(HwStage, Cow<'_, [u8]>, SpirvTranslateOptions)],
    keys: &[[u8; 32]],
    rects: Rects,
    subgroups: &dyn Fn(u32, bool) -> StageSubgroups,
) -> Vec<Planned> {
    let mut stages: Vec<(u32, bool, [u8; 32], Source)> = staged
        .iter()
        .zip(keys)
        .enumerate()
        .map(|(at, ((stage, _, opts), key))| (hw_stage_to_vk(*stage), opts.wave64, *key, Source::Title(at)))
        .collect();
    if rects == (Rects::Ours { bound: true }) {
        let at = |bit: u32| stages.iter().position(|(stage, ..)| *stage == bit);
        let (vertex, pixel) = (at(VK_SHADER_STAGE_VERTEX_BIT), at(VK_SHADER_STAGE_FRAGMENT_BIT));
        let key = rect_stage_key(vertex.map(|at| &keys[at]), pixel.map(|at| &keys[at]));
        stages.insert(pixel.unwrap_or(stages.len()), (VK_SHADER_STAGE_GEOMETRY_BIT, false, key, Source::Rect { vertex, pixel }));
    }
    let bits: Vec<u32> = stages.iter().map(|(stage, ..)| *stage).collect();
    let rect_or_pixel = VK_SHADER_STAGE_GEOMETRY_BIT | VK_SHADER_STAGE_FRAGMENT_BIT;
    stages
        .into_iter()
        .zip(objects::links(&bits))
        .map(|((stage, wave64, translation, source), mut link)| {
            if matches!(rects, Rects::Ours { .. })
                && stage == VK_SHADER_STAGE_VERTEX_BIT
                && rect_or_pixel & link.next_stage != 0
            {
                link.next_stage = rect_or_pixel;
            }
            Planned { input: StageInput { translation, stage, link, subgroups: subgroups(stage, wave64) }, source }
        })
        .collect()
}

fn planned_spirv(staged: &Staged<'_>, source: Source) -> Result<CachedSpirv, StageRefusal> {
    planned_spirv_with(staged, source, &|at| translate_cached(&staged[at].1, &staged[at].2))
}

fn planned_spirv_with(
    staged: &Staged<'_>,
    source: Source,
    translate: &dyn Fn(usize) -> CachedSpirv,
) -> Result<CachedSpirv, StageRefusal> {
    let refused = |at: usize, why: &str| StageRefusal::Translation(staged[at].0, why.to_string());
    match source {
        Source::Title(at) => {
            let spirv = translate(at);
            if let Err(why) = &*spirv {
                return Err(refused(at, why));
            }
            Ok(spirv)
        }
        Source::Rect { vertex, pixel } => {
            let mut partners = Vec::with_capacity(2);
            for at in [vertex, pixel].into_iter().flatten() {
                match &*translate(at) {
                    Ok(words) => partners.push((hw_stage_to_vk(staged[at].0), staged[at].2.wave64, words.clone())),
                    Err(why) => return Err(refused(at, why)),
                }
            }
            let rect = with_rect_stage(partners)
                .map_err(StageRefusal::Rect)?
                .into_iter()
                .find(|(stage, ..)| *stage == VK_SHADER_STAGE_GEOMETRY_BIT)
                .ok_or_else(|| StageRefusal::Rect("no geometry stage was made".into()))?;
            Ok(Arc::new(Ok(rect.2)))
        }
    }
}

enum StageRefusal {
    Translation(HwStage, String),
    Rect(String),
}

fn make_graphics(
    vk: &backend::VkBackend,
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
    staged: &Staged<'_>,
    keys: &[[u8; 32]],
    key: impl FnOnce() -> [u8; 32],
) -> Result<Vec<MadeStage>, Refusal> {
    make_graphics_deadline(vk, programs, state, targets, staged, keys, key, None)
}

fn make_graphics_deadline(
    vk: &backend::VkBackend,
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
    staged: &Staged<'_>,
    keys: &[[u8; 32]],
    key: impl FnOnce() -> [u8; 32],
    deadline: Option<Instant>,
) -> Result<Vec<MadeStage>, Refusal> {
    let rect = targets.topology_type == RECT_STAGE;
    let name = || {
        let stages: Vec<_> = programs.iter().map(|(stage, code, _)| format!("{stage:?}-{:08x}", code.program_id())).collect();
        format!("{}{}", stages.join("_"), if rect { "_rects" } else { "" })
    };
    let plan = stage_plan(staged, keys, Rects::of(vk, targets), &|stage, wave64| vk.shader_object_subgroups(stage, wave64));
    if plan.is_empty() {
        return Err(Refusal { programs: name(), why: Why::Unbuilt("no stage") });
    }
    let _naming = backend::naming(|| {
        let stages: Vec<_> = programs.iter().map(|(stage, code, _)| format!("{stage:?}:{:08x}", code.program_id())).collect();
        format!(
            "key={} programs={}{}",
            crate::d3d12x::precompile::hex(&key()),
            stages.join(","),
            if rect { " rect stage" } else { "" }
        )
    });
    let mut made = Vec::with_capacity(plan.len());
    for planned in &plan {
        let skipped_pixel = std::cell::Cell::new(None);
        let refused: RefCell<Option<StageRefusal>> = RefCell::new(None);
        let _making = pengvin_probe::span!("pipeline: a graphics stage is made");
        let started = std::time::Instant::now();
        let object = objects::stage_bounded(
            vk,
            &planned.input,
            &|key| vk.stored_object(key),
            &|sk| vk.stored_object_by_spirv(sk),
            &|| {
                let mut source = planned.source;
                if let Source::Rect { pixel: Some(at), vertex } = source
                    && let Some(pixel) = plan.iter().find(|p| p.source == Source::Title(at))
                {
                    // The hint can go stale. The pixel stage still has to load or build its object.
                    let key = pixel.input.key();
                    let (_, code, opts) = &staged[at];
                    if (objects::Registry::global().has_stage(&key) || vk.object_is_stored(&key))
                        && pengvin_shader::spirv::rect_interpolates_all(code, &backend::shader_options(opts, false))
                    {
                        skipped_pixel.set(Some(at));
                        source = Source::Rect { vertex, pixel: None };
                    }
                }
            },
            deadline,
        );
        let took = started.elapsed();
        let mut refused = refused.into_inner();
        // Keep the original refusal order: vertex translation, pixel translation, then geometry.
        if object.is_err()
            && let Some(at) = skipped_pixel.get()
            && !matches!(refused, Some(StageRefusal::Translation(..)))
            && let Err(why) = planned_spirv(staged, Source::Title(at))
        {
            refused = Some(why);
        }
        let (object, how) = match (object, refused) {
            (Ok(object), _) => {
                if object.1 == Made::DeltaBinary {
                    vk.record_delta_hit();
                }
                object
            }
            (Err(_), Some(StageRefusal::Translation(stage, why))) => {
                tracing::warn!(?stage, %why, "graphics stage SPIR-V translation failed");
                return Err(Refusal { programs: name(), why: Why::Translation(format!("{stage:?}: {why}")) });
            }
            (Err(_), Some(StageRefusal::Rect(why))) => {
                static REFUSED: std::sync::Once = std::sync::Once::new();
                REFUSED.call_once(|| tracing::error!(%why, "a rect list pipeline has no geometry stage of ours: its draws are skipped (this logs once)"));
                let why = format!("no geometry stage of ours for the rect list: {why}");
                return Err(Refusal { programs: name(), why: Why::Translation(why) });
            }
            (Err(why), None) => {
                if objects::is_not_ready(&why) {
                    // The caller's frame budget expired while waiting for this
                    // stage's maker: not a refusal, and said nowhere here.
                    return Err(Refusal { programs: name(), why: Why::Driver(why) });
                }
                tracing::warn!(%why, ?targets, stage = planned.input.stage, "graphics stage object creation failed");
                return Err(Refusal { programs: name(), why: Why::Driver(why) });
            }
        };
        let program = match planned.source {
            Source::Title(at) | Source::Rect { vertex: Some(at), .. } => pengvin_shader::spirv::program_id(&staged[at].1),
            Source::Rect { vertex: None, .. } => 0,
        };
        made.push(MadeStage { object, made: how, took, program });
    }
    Ok(made)
}

fn use_graphics_mesh_fallback(
    vk: &backend::VkBackend,
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    targets: &Targets,
) -> Option<Bound> {
    let (staged, keys) = staged_programs(programs, targets);
    let ms_idx = staged.iter().position(|(s, ..)| *s == HwStage::Ms)?;
    let ps_idx = staged.iter().position(|(s, ..)| *s == HwStage::Ps);

    let (cs_words, layout) = match backend::translate_gfx10_mesh_fallback(&staged[ms_idx].1, &staged[ms_idx].2) {
        Ok(pair) => pair,
        Err(why) => {
            tracing::warn!(%why, "mesh fallback compute translation failed");
            return None;
        }
    };
    let mut cs_key_hasher = blake3::Hasher::new();
    cs_key_hasher.update(b"pengvin-mesh-fallback-cs-v2");
    cs_key_hasher.update(&keys[ms_idx]);
    let cs_key = *cs_key_hasher.finalize().as_bytes();
    let cs_input = StageInput {
        translation: cs_key,
        stage: VK_SHADER_STAGE_COMPUTE_BIT,
        link: objects::Link::default(),
        subgroups: vk.shader_object_subgroups(VK_SHADER_STAGE_COMPUTE_BIT, staged[ms_idx].2.wave64),
    };
    let cs_arc = Arc::new(Ok(cs_words));
    let (cs_obj, _) = objects::stage(
        vk,
        &cs_input,
        &|key| vk.stored_object(key),
        &|sk| vk.stored_object_by_spirv(sk),
        &|| Arc::clone(&cs_arc),
    ).map_err(|why| tracing::warn!(%why, "mesh fallback compute stage object failed")).ok()?;

    let vs_words = pengvin_shader::spirv::mesh_fallback::emit_mesh_fallback_vs(&layout);
    let mut vs_key_hasher = blake3::Hasher::new();
    vs_key_hasher.update(b"pengvin-mesh-fallback-vs-v2");
    vs_key_hasher.update(&keys[ms_idx]);
    if let Some(pi) = ps_idx {
        vs_key_hasher.update(&keys[pi]);
    }
    let vs_key = *vs_key_hasher.finalize().as_bytes();
    let vs_input = StageInput {
        translation: vs_key,
        stage: VK_SHADER_STAGE_VERTEX_BIT,
        link: objects::Link {
            next_stage: if ps_idx.is_some() { VK_SHADER_STAGE_FRAGMENT_BIT } else { 0 },
            flags: 0,
        },
        subgroups: vk.shader_object_subgroups(VK_SHADER_STAGE_VERTEX_BIT, false),
    };
    let vs_arc = Arc::new(Ok(vs_words));
    let (vs_obj, _) = objects::stage(
        vk,
        &vs_input,
        &|key| vk.stored_object(key),
        &|sk| vk.stored_object_by_spirv(sk),
        &|| Arc::clone(&vs_arc),
    ).map_err(|why| tracing::warn!(%why, "mesh fallback vertex stage object failed")).ok()?;

    let mut gfx_objs = vec![vs_obj];
    if let Some(pi) = ps_idx {
        let ps_input = StageInput {
            translation: keys[pi],
            stage: VK_SHADER_STAGE_FRAGMENT_BIT,
            link: objects::Link::default(),
            subgroups: vk.shader_object_subgroups(VK_SHADER_STAGE_FRAGMENT_BIT, staged[pi].2.wave64),
        };
        let (ps_obj, _) = objects::stage(
            vk,
            &ps_input,
            &|key| vk.stored_object(key),
            &|sk| vk.stored_object_by_spirv(sk),
            &|| translate_cached(&staged[pi].1, &staged[pi].2),
        ).map_err(|why| tracing::warn!(%why, "mesh fallback pixel stage object failed")).ok()?;
        gfx_objs.push(ps_obj);
    }

    Bound::graphics(vk.stage_set(), gfx_objs)
        .map(|b| b.with_mesh_fallback(objects::MeshFallbackBound { compute: cs_obj, layout }))
        .inspect_err(|why| tracing::error!(%why, "mesh fallback graphics Bound failed"))
        .ok()
}

fn use_graphics(
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
    title: bool,
) -> Option<Bound> {
    use_graphics_bounded(programs, state, targets, title, None).ok().flatten()
}

/// `use_graphics` with an optional budget deadline on stage waits. `Err` is
/// only ever `objects::NOT_READY`; `Ok(None)` is a genuine failure (or no
/// device). `title` selects the title-thread reporting in `used_in_title`;
/// worker completions (enqueued drops) report the in-play split without it.
fn use_graphics_bounded(
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
    title: bool,
    deadline: Option<Instant>,
) -> Result<Option<Bound>, String> {
    let Some(vk) = backend::get() else {
        return Ok(None);
    };
    if !vk.ctx.extensions.mesh_shader && programs.iter().any(|(s, ..)| *s == HwStage::Ms) {
        return Ok(use_graphics_mesh_fallback(vk, programs, targets));
    }
    let stages = match make_graphics_deadline(vk, programs, state, targets, deadline) {
        Ok(stages) => stages,
        Err(refusal) => {
            return if matches!(&refusal.why, Why::Driver(why) if objects::is_not_ready(why)) {
                Err(objects::NOT_READY.into())
            } else {
                Ok(None)
            };
        }
    };
    let ids: Vec<String> = programs.iter().map(|(_, code, _)| format!("{:08x}", code.program_id())).collect();
    if title {
        used_in_title(&stages, &ids.join("/"), "graphics", || variant_key(programs, state, targets));
    } else {
        for stage in &stages {
            MISSES.note(stage.made, stage.took);
            if stage.made != Made::Registry {
                crate::d3d12x::compiler::in_play_split(
                    matches!(stage.made, Made::Binary | Made::DeltaBinary),
                    stage.took,
                );
            }
        }
        keep_after_title(&stages);
    }
    Ok(Bound::graphics(vk.stage_set(), stages.into_iter().map(|stage| stage.object).collect())
        .inspect_err(|why| {
            static REFUSED: std::sync::Once = std::sync::Once::new();
            REFUSED.call_once(|| tracing::error!(%why, programs = ids.join("/"), "a program's stage objects cannot be bound on this device: its draws are skipped (this logs once)"));
        })
        .ok()
        .map(|bound| bound.of_programs(std::array::from_fn(|k| programs.get(k).map_or(0, |(_, code, _)| code.program_id())))))
}

fn precompile_graphics(
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    state: &FixedState,
    targets: &Targets,
) -> (Built, Option<Refusal>) {
    let name = || programs.iter().map(|(stage, code, _)| format!("{stage:?}-{:08x}", code.program_id())).collect::<Vec<_>>().join("_");
    let Some(vk) = backend::get() else {
        return (Built::Failed, Refusal::new(name(), Why::Unbuilt("no device")));
    };
    if !vk.ctx.extensions.mesh_shader && programs.iter().any(|(s, ..)| *s == HwStage::Ms) {
        return match use_graphics_mesh_fallback(vk, programs, targets) {
            Some(bound) => {
                if vk.keeps_objects() {
                    if let Some(mf) = bound.mesh_fallback() {
                        let key = mf.compute.key();
                        if !vk.object_is_stored(key) {
                            if let Ok(bin) = vk.shader_object_binary(mf.compute.shader()) {
                                let _ = vk.store_object_with_spirv(key, mf.compute.spirv_key(), false, &bin);
                            }
                        }
                    }
                }
                (Built::Compiled, None)
            }
            None => (Built::Failed, Refusal::new(name(), Why::Unbuilt("mesh fallback"))),
        };
    }
    match make_graphics(vk, programs, state, targets) {
        Ok(stages) => {
            let built = stored(vk, name, &stages);
            if built.0 != Built::Failed {
                store_masked(vk, programs, state, targets, &stages);
            }
            built
        }
        Err(refusal) => (Built::Failed, Some(refusal)),
    }
}

/// Bumped when what [`with_rect_stage`] generates for the same two partners changes: the rect
/// stage's object is stored under a key of this and its partners' translation keys, and the
/// generator is not part of what the store's directory is named for (#1701 `D33`).
const RECT_GEOMETRY_VERSION: u32 = 1;

fn rect_stage_key(vertex: Option<&[u8; 32]>, pixel: Option<&[u8; 32]>) -> [u8; 32] {
    let none = [0u8; 32];
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rect-stage");
    hasher.update(&RECT_GEOMETRY_VERSION.to_le_bytes());
    hasher.update(&objects::rect_translation_key(vertex.unwrap_or(&none), pixel.unwrap_or(&none)));
    *hasher.finalize().as_bytes()
}

pub(crate) fn with_rect_stage(mut stages: Vec<(u32, bool, Vec<u32>)>) -> Result<Vec<(u32, bool, Vec<u32>)>, String> {
    use pengvin_shader::spirv::rect_gs::{pixel_reads, rect_list_gs};
    let words = |bit: u32| stages.iter().find(|(stage, _, _)| *stage == bit).map(|(_, _, words)| words);
    let vs = words(VK_SHADER_STAGE_VERTEX_BIT).ok_or("a rect list with no vertex stage")?;
    let reads = match words(VK_SHADER_STAGE_FRAGMENT_BIT) {
        Some(ps) => pixel_reads(ps).map_err(|e| e.to_string())?,
        None => Default::default(),
    };
    if reads.per_vertex || reads.per_primitive {
        return Err("the pixel stage reads its inputs per vertex or per primitive".into());
    }
    let gs = rect_list_gs(vs, &reads.copy).map_err(|e| e.to_string())?;
    let at = stages.iter().position(|(stage, _, _)| *stage == VK_SHADER_STAGE_FRAGMENT_BIT).unwrap_or(stages.len());
    stages.insert(at, (VK_SHADER_STAGE_GEOMETRY_BIT, false, gs));
    Ok(stages)
}

/// D3D12 `CullMode` (1 none, 2 front, 3 back) as a Vulkan cull mode.
fn vk_cull_mode(cull: u32) -> u32 {
    match cull {
        2 => 1,
        3 => 2,
        _ => 0,
    }
}

/// D3D12 `FrontCounterClockwise` as a Vulkan front face (CCW 0, CW 1).
fn vk_front_face(front_ccw: bool) -> u32 {
    if front_ccw { 0 } else { 1 }
}

fn stage_kind(stage: HwStage) -> StageKind {
    match stage {
        HwStage::Ps => StageKind::Pixel,
        HwStage::Cs => StageKind::Compute,
        HwStage::Vs | HwStage::Ls | HwStage::Es => StageKind::Vertex,
        HwStage::Hs | HwStage::Gs => StageKind::Geometry,
        HwStage::Ms => StageKind::Mesh,
        HwStage::As => StageKind::Amplification,
    }
}

fn graphics_user_layout(stages: &mut Stages) -> bool {
    if super::SHADOW_BATCH.load(Ordering::Relaxed)
        && let [(HwStage::Ms, code, ms)] = stages.as_mut_slice()
    {
        ms.mesh_rows = backend::get().is_some_and(|vk| {
            vk.host_gfx == pengvin_shader::HostGfx::Gfx12
                && vk.ctx.driver_id == crate::vk::ffi::VK_DRIVER_ID_MESA_RADV
                && vk.fns.cmd_draw_mesh_tasks_indirect2.is_some()
                && vk.ctx.mesh_grid_limits
                && pengvin_shader::spirv::mesh_grid_supported(code, &backend::shader_options(ms, false))
        });
    }
    let shared = match stages.as_slice() {
        [(HwStage::Ms, _, ms), (HwStage::Ps, _, ps)] | [(HwStage::Ps, _, ps), (HwStage::Ms, _, ms)] => {
            ms.user_sgprs == ps.user_sgprs && ms.user_sgprs < 32
        }
        _ => false,
    };
    for (stage, _, opts) in stages {
        opts.user_sgpr_base = if *stage == HwStage::Ps && !shared { 32 } else { 0 };
    }
    shared
}

fn build_graphics_pso(
    mut programs: Vec<(HwStage, Vec<u8>, SpirvTranslateOptions)>,
    state: FixedState,
    compact: bool,
) -> PipelineState {
    let mut users = Vec::with_capacity(programs.len());
    let shared = graphics_user_layout(&mut programs);
    let mut is_mesh = false;
    let mut wave32 = false;
    for (stage, _code, opts) in &mut programs {
        opts.vertex_buffer_extents = *stage == HwStage::Vs && opts.user_sgprs >= 2;
        if *stage == HwStage::Ms {
            is_mesh = true;
        }
        if !opts.wave64 {
            wave32 = true;
        }
        if !shared || *stage != HwStage::Ps {
            users.push(StageUser {
                kind: stage_kind(*stage),
                sgprs: opts.user_sgprs.min(32),
            });
        }
    }
    let depth_bounds = state.depth_bounds;
    let depth_bias = state.depth_bias();
    let strip_cut = state.strip_cut;
    let programs: GraphicsPrograms = programs
        .into_iter()
        .map(|(stage, code, opts)| {
            let blob = if compact { CodeBlob::compact(code) } else { CodeBlob::raw(code) };
            (stage, blob, opts)
        })
        .collect();
    let state = if compact {
        FixedStateRef::intern(state)
    } else {
        FixedStateRef::raw(state)
    };
    PipelineState {
        object: Object::new(&PIPELINE_FUNCTIONS),
        serial: next_pipeline(),
        kind: PipelineKind::Graphics(GraphicsTemplate {
            tables: Arc::default(),
            programs,
            state,
            first: OnceLock::new(),
            variants: Mutex::new(Vec::new()),
        }),
        users: users.into(),
        dispatch: None,
        source: None,
        depth_bias,
        strip_cut,
        root_flags: None,
        compute: false,
        mesh: is_mesh,
        wave32,
        depth_bounds,
        derived_parts: None,
        warmed: false,
    }
}

type Stages = Vec<(HwStage, Vec<u8>, SpirvTranslateOptions)>;

fn graphics_from_containers(
    containers: [Option<&[u8]>; 6],
    layout: &[InputElement],
    state: FixedState,
    for_title: bool,
) -> Result<PipelineState, String> {
    Ok(build_graphics_pso(container_stages(containers, layout, for_title)?, state, for_title))
}

fn container_stages(
    containers: [Option<&[u8]>; 6],
    layout: &[InputElement],
    for_title: bool,
) -> Result<Stages, String> {
    use crate::frame::{UrgentWork, benchmark_urgent_work};

    let mut stages = Vec::new();
    let (mut mesh, mut pixel, mut vertex) = (None, None, None);
    let slot_prefs: [(usize, &[HwStage]); 6] = [
        (0, &[HwStage::Vs, HwStage::Es, HwStage::Gs]),
        (1, &[HwStage::Ps]),
        (2, &[HwStage::Gs, HwStage::Es, HwStage::Vs]),
        (3, &[HwStage::Hs, HwStage::Ls]),
        (4, &[HwStage::Gs]),
        (5, &[HwStage::Ms, HwStage::Gs]),
    ];
    for (idx, prefs) in slot_prefs {
        if let Some(bytes) = containers[idx] {
            let progs = container_programs(bytes)?;
            if let Some(p) = pick(&progs, prefs) {
                let opts = options_for_native(&p);
                let mut code = p.patched_code();
                let stage = p.stage;
                if stage == HwStage::Vs && !layout.is_empty() {
                    let container = Container::parse(bytes).map_err(|e| e.to_string())?;
                    if let Some(linked) = pengvin_shader::linkage::vertex_fetch_link(&container, &p, layout).map_err(|e| e.to_string())? {
                        if for_title {
                            benchmark_urgent_work(UrgentWork::Link);
                        }
                        static TOLD: AtomicBool = AtomicBool::new(false);
                        if !TOLD.swap(true, Ordering::Relaxed) {
                            tracing::info!(elements = layout.len(), "a vertex shader's out-of-line fetch is linked from the pipeline's input layout (#35)");
                        }
                        code = linked;
                    }
                }
                match stage {
                    HwStage::Vs => vertex = Some((p.clone(), bytes)),
                    HwStage::Ms => mesh = Some((stages.len(), p, bytes)),
                    HwStage::Ps => pixel = Some((stages.len(), p, bytes)),
                    _ => {}
                }
                stages.push((stage, code, opts));
            }
        }
    }
    if stages.is_empty() {
        return Err("graphics PSO has no extractable shader stages".into());
    }
    if let (Some((vertex, vertex_bytes)), Some((ps, pixel, pixel_bytes))) = (&vertex, &pixel) {
        let vertex_container = pengvin_shader::Container::parse(vertex_bytes).map_err(|e| e.to_string())?;
        let pixel_container = pengvin_shader::Container::parse(pixel_bytes).map_err(|e| e.to_string())?;
        if let Some(cntl) = pengvin_shader::linkage::vertex_pixel_link(&vertex_container, vertex, &pixel_container, pixel).map_err(|e| e.to_string())? {
            if for_title {
                benchmark_urgent_work(UrgentWork::Link);
            }
            stages[*ps].2.ps_input_cntl = cntl;
        }
    }
    if let (Some((ms, mesh, mesh_bytes)), Some((ps, pixel, pixel_bytes))) = (mesh, pixel) {
        let mesh_container = pengvin_shader::Container::parse(mesh_bytes).map_err(|e| e.to_string())?;
        let pixel_container = pengvin_shader::Container::parse(pixel_bytes).map_err(|e| e.to_string())?;
        if let Some(link) = pengvin_shader::linkage::mesh_pixel_link(&mesh_container, &mesh, &pixel_container, &pixel).map_err(|e| e.to_string())? {
            if for_title {
                benchmark_urgent_work(UrgentWork::Link);
            }
            stages[ms].2.ps_input_cntl = link.input_cntl.clone();
            stages[ms].2.ps_in_control = link.in_control;
            stages[ms].2.vs_out_config = link.vs_out_config;
            stages[ps].1 = link.pixel_code;
            stages[ps].2.ps_input_cntl = link.input_cntl;
            stages[ps].2.ps_in_control = link.in_control;
        }
    }
    Ok(stages)
}

fn plain_graphics<'a>(
    desc: *const u8,
    stage: impl Fn(usize) -> Option<&'a [u8]>,
    layout: Option<Vec<u8>>,
    for_title: bool,
) -> Result<PipelineState, String> {
    let [vs, ps, ds, hs, gs] = PLAIN_GRAPHICS_STAGES.map(stage);
    let layout = layout.as_deref().and_then(input_layout).unwrap_or_default();
    graphics_from_containers([vs, ps, ds, hs, gs, None], &layout, FixedState::from_plain(desc), for_title)
}

pub(crate) fn plain_compute(container: &[u8], compact: bool) -> Result<PipelineState, String> {
    let progs = container_programs(container)?;
    let cs = pick(&progs, &[HwStage::Cs]).ok_or_else(|| "missing CS stage".to_string())?;
    let pso = build_compute_pso(cs, compact);
    // Probe capture registration (probe-only inside named): plain-path
    // pipelines never reach the packet path's named() call, so their
    // production ids miss probe_stage_of (Upscale/Apply blindness).
    let parsed = Container::parse(container).ok();
    let hash = parsed
        .as_ref()
        .and_then(|c| c.part(FourCC(*b"HASH")))
        .and_then(|p| p.data.get(4..20))
        .and_then(|h| <[u8; 16]>::try_from(h).ok());
    super::ambient::named(pso.program_ids()[0], hash);
    Ok(pso)
}

/// Warm Manifest v2 (Phase 1 only): flag the PSO advisory-warmed when its
/// recorded origin is already in the manifest; otherwise record it. Never
/// affects PSO creation, and no correctness path is skipped on a hit.
fn mark_warmed(pso: &mut PipelineState, kind: u8) {
    if manifest::mode() == manifest::Mode::Off {
        return;
    }
    let Some(source) = pso.source.as_ref() else {
        return;
    };
    let origin_id = source.id();
    let scope = manifest::scope_for(kind, &origin_id, &[]);
    if manifest::contains_default(&origin_id, &scope) {
        pso.warmed = true;
        manifest::note_hit();
        if manifest::mode() == manifest::Mode::Verify {
            static VERIFY_WARNS: AtomicU32 = AtomicU32::new(0);
            if VERIFY_WARNS.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    kind,
                    "warm manifest verify hit (advisory only in phase 1; no blob check): {}",
                    manifest::stats_line()
                );
            }
        }
    } else {
        manifest::note_miss();
        manifest::record_default(&origin_id, &scope);
    }
}

pub(crate) extern "win64" fn create_graphics(
    _: This,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let stage = |at: usize| bytecode_slice(unsafe { desc.add(at).cast::<Bytecode>().read_unaligned() });
    let layout = layout_bytes(unsafe { desc.add(PLAIN_GRAPHICS_LAYOUT) });
    match plain_graphics(desc, stage, layout.clone(), true) {
        Ok(mut pso) => {
            let bytes = unsafe { std::slice::from_raw_parts(desc, PLAIN_GRAPHICS_DESC) };
            let layout: Vec<_> = layout.map(|l| (PLAIN_GRAPHICS_LAYOUT, l)).into_iter().collect();
            pso.source = Some(super::first_use::Origin::recorded(
                super::first_use::PLAIN_GRAPHICS,
                origin_payload(bytes, &PLAIN_GRAPHICS_STAGES, &PLAIN_GRAPHICS_POINTERS, &layout),
            ));
            mark_warmed(&mut pso, super::first_use::PLAIN_GRAPHICS);
            object::hand_out(PIPELINE, Box::new(pso), iid, &PIPELINE_IIDS, out)
        }
        Err(why) => {
            tracing::warn!(%why, "CreateGraphicsPipelineState failed");
            E_INVALIDARG
        }
    }
}

pub(crate) extern "win64" fn create_compute(
    _: This,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let Some(container) = bytecode_slice(unsafe { desc.add(PLAIN_COMPUTE_STAGE).cast::<Bytecode>().read_unaligned() })
    else {
        return E_INVALIDARG;
    };
    match plain_compute(container, true) {
        Ok(mut pso) => {
            static SAID_PLAIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID_PLAIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 100000 {
                tracing::info!(
                    prog = format!("{:08x}", pso.program_ids()[0]),
                    "PIPELINE: a plain compute pipeline is made (create_compute does not name it)"
                );
            }
            let bytes = unsafe { std::slice::from_raw_parts(desc, PLAIN_COMPUTE_DESC) };
            pso.root_flags = crate::root::blob(unsafe { desc.cast::<This>().read_unaligned() })
                .and_then(crate::root::blob_flags)
                .map(|(f, _)| f);
            pso.source = Some(super::first_use::Origin::recorded(
                super::first_use::PLAIN_COMPUTE,
                origin_payload(bytes, &[PLAIN_COMPUTE_STAGE], &PLAIN_COMPUTE_POINTERS, &[]),
            ));
            mark_warmed(&mut pso, super::first_use::PLAIN_COMPUTE);
            object::hand_out(PIPELINE, Box::new(pso), iid, &PIPELINE_IIDS, out)
        }
        Err(why) => {
            tracing::warn!(%why, "CreateComputePipelineState failed");
            E_INVALIDARG
        }
    }
}

pub(crate) extern "win64" fn create_compute_x(
    this: This,
    desc: *const u8,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

pub(super) fn stream_subobject_layout(kind: u32) -> Option<(usize, Option<usize>)> {
    let stage = |slot| Some((24, Some(slot)));
    match kind {
        1 => stage(0),
        2 => stage(1),
        3 => stage(2),
        4 => stage(3),
        5 => stage(4),
        6 => stage(6),
        23 => stage(7),
        24 => stage(5),
        0 | 17 | 28 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 | 25 => Some((40, None)),
        8 => Some((336, None)),
        10 | 101 | 102 => Some((48, None)),
        11 => Some((56, None)),
        21 | 27 | 100 => Some((64, None)),
        22 | 26 | 29 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

fn stream_pointers(kind: u32) -> &'static [usize] {
    match kind {
        0..=6 | 12 | 19 | 23 | 24 => &[8],
        7 => &[8, 24],
        22 => &[16],
        _ => &[],
    }
}

const PLAIN_GRAPHICS_DESC: usize = 0x290;
const PLAIN_GRAPHICS_STAGES: [usize; 5] = [0x08, 0x18, 0x28, 0x38, 0x48];
const PLAIN_GRAPHICS_POINTERS: [usize; 5] = [0x00, 0x58, 0x68, 0x228, 0x278];
const PLAIN_COMPUTE_DESC: usize = 0x38;
const PLAIN_COMPUTE_STAGE: usize = 0x08;
const PLAIN_COMPUTE_POINTERS: [usize; 2] = [0x00, 0x20];

fn stream_origin(stream: &[u8]) -> Vec<u8> {
    let (mut bytecodes, mut pointers, mut layouts) = (Vec::new(), Vec::new(), Vec::new());
    let mut at = 0;
    while at + 8 <= stream.len() {
        let kind = u32_at(stream, at);
        let Some((size, slot)) = stream_subobject_layout(kind).filter(|&(size, _)| at + size <= stream.len()) else {
            break;
        };
        if slot.is_some() {
            bytecodes.push(at + 8);
        }
        if kind == INPUT_LAYOUT_SUBOBJECT
            && let Some(layout) = layout_bytes(unsafe { stream.as_ptr().add(at + 8) })
        {
            layouts.push((at + 8, layout));
        }
        pointers.extend(stream_pointers(kind).iter().map(|p| at + p));
        at += size;
    }
    origin_payload(stream, &bytecodes, &pointers, &layouts)
}

fn origin_payload(desc: &[u8], bytecodes: &[usize], pointers: &[usize], layouts: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut pieces = Vec::new();
    let mut normal = desc.to_vec();
    for &at in bytecodes {
        if let Some(code) = bytecode_slice(unsafe { desc.as_ptr().add(at).cast::<Bytecode>().read_unaligned() }) {
            pieces.push((at, code));
        }
    }
    pieces.extend(layouts.iter().map(|(at, layout)| (*at, layout.as_slice())));
    for &at in bytecodes.iter().chain(pointers) {
        normal[at..at + 8].fill(0);
    }
    let desc = normal;
    let mut out = Vec::with_capacity(8 + desc.len() + pieces.iter().map(|(_, c)| 8 + c.len()).sum::<usize>());
    out.extend_from_slice(&(desc.len() as u32).to_le_bytes());
    out.extend_from_slice(&desc);
    out.extend_from_slice(&(pieces.len() as u32).to_le_bytes());
    for (at, code) in pieces {
        out.extend_from_slice(&(at as u32).to_le_bytes());
        out.extend_from_slice(&(code.len() as u32).to_le_bytes());
        out.extend_from_slice(code);
    }
    out
}

fn origin_pieces(payload: &[u8]) -> Option<(&[u8], HashMap<usize, &[u8]>)> {
    let len = |at: usize| Some(u32::from_le_bytes(payload.get(at..at + 4)?.try_into().ok()?) as usize);
    let desc_len = len(0)?;
    let desc = payload.get(4..4 + desc_len)?;
    let mut at = 4 + desc_len;
    let count = len(at)?;
    at += 4;
    let mut pieces = HashMap::with_capacity(count);
    for _ in 0..count {
        let (word, size) = (len(at)?, len(at + 4)?);
        pieces.insert(word, payload.get(at + 8..at + 8 + size)?);
        at += 8 + size;
    }
    (at == payload.len()).then_some((desc, pieces))
}

pub(crate) fn recorded_compute_container(payload: &[u8]) -> Option<&[u8]> {
    let (_, pieces) = origin_pieces(payload)?;
    pieces.get(&PLAIN_COMPUTE_STAGE).copied()
}

pub(crate) fn recorded_source_hashes(payload: &[u8]) -> Option<(Vec<[u8; 16]>, usize)> {
    let (_, pieces) = origin_pieces(payload)?;
    let (mut hashes, mut other) = (Vec::new(), 0);
    for bytes in pieces.values() {
        let hash = Container::parse(bytes)
            .ok()
            .and_then(|c| c.part(FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)).and_then(|h| <[u8; 16]>::try_from(h).ok()));
        match hash {
            Some(h) => hashes.push(h),
            None => other += 1,
        }
    }
    Some((hashes, other))
}

pub(crate) fn recorded_unhashed_shaders(payload: &[u8]) -> usize {
    let Some((_, pieces)) = origin_pieces(payload) else { return 0 };
    pieces
        .values()
        .filter(|bytes| bytes.starts_with(b"DXBC"))
        .filter(|bytes| Container::parse(bytes).ok().and_then(|c| c.part(FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)).map(|_| ())).is_none())
        .count()
}

pub(crate) fn replay_recorded(kind: u8, payload: &[u8]) -> Result<PipelineState, String> {
    let (desc, pieces) = origin_pieces(payload).ok_or("a malformed journaled pipeline")?;
    match kind {
        super::first_use::STREAM => {
            let stream = parse_stream(desc, |at| pieces.get(&at).copied(), |at| pieces.get(&at).map(|l| l.to_vec()))?;
            stream_pso(&stream, false).map(|made| stream_state(made, false))
        }
        super::first_use::PLAIN_GRAPHICS if desc.len() == PLAIN_GRAPHICS_DESC => {
            let layout = pieces.get(&PLAIN_GRAPHICS_LAYOUT).map(|l| l.to_vec());
            plain_graphics(desc.as_ptr(), |at| pieces.get(&at).copied(), layout, false)
        }
        super::first_use::PLAIN_COMPUTE => {
            plain_compute(pieces.get(&PLAIN_COMPUTE_STAGE).copied().ok_or("no compute shader")?, false)
        }
        other => Err(format!("a journaled pipeline of kind {other}")),
    }
}

pub(crate) fn replay_derived(base: &PipelineState, patches: &[u8]) -> Result<PipelineState, String> {
    let template = base.graphics_template().ok_or("derived from a pipeline without graphics state")?;
    if !patches.len().is_multiple_of(DERIVED_PATCH) {
        return Err(format!("{} bytes of patches", patches.len()));
    }
    let (state, new_parts) = derived_state(&template.state, patches).map_err(|part| format!("unknown patch part {part}"))?;
    let parts = base.derived_parts.unwrap_or(0) | new_parts;
    Ok(base.derive(template, FixedStateRef::raw(state), (parts != 0).then_some(parts)))
}

struct Stream<'a> {
    containers: [Option<&'a [u8]>; 8],
    state: FixedState,
    layout: Vec<InputElement>,
}

fn parse_stream<'a>(
    stream: &[u8],
    bytecode: impl Fn(usize) -> Option<&'a [u8]>,
    layout: impl Fn(usize) -> Option<Vec<u8>>,
) -> Result<Stream<'a>, String> {
    let mut containers = [None; 8];
    let mut elements = Vec::new();
    let mut state = FixedState::default();
    let mut at = 0;
    while at + 8 <= stream.len() {
        let kind = u32_at(stream, at);
        let (size, slot) =
            stream_subobject_layout(kind).ok_or_else(|| format!("unknown subobject kind {kind}"))?;
        if at + size > stream.len() {
            return Err(format!(
                "subobject kind {kind} at {at} runs past the stream's {} bytes",
                stream.len()
            ));
        }
        if let Some(slot) = slot {
            containers[slot] = bytecode(at + 8);
        }
        if kind == INPUT_LAYOUT_SUBOBJECT {
            elements = layout(at + 8).as_deref().and_then(input_layout).unwrap_or_default();
        }
        unsafe { state.read_stream_subobject(kind, stream.as_ptr().add(at)) };
        at += size;
    }
    Ok(Stream { containers, state, layout: elements })
}

const INPUT_LAYOUT_SUBOBJECT: u32 = 12;
const PLAIN_GRAPHICS_LAYOUT: usize = 0x228;

fn layout_bytes(at: *const u8) -> Option<Vec<u8>> {
    // SAFETY: the title's description, valid for the call that creates the pipeline.
    unsafe {
        let elements = at.cast::<*const u8>().read_unaligned();
        let count = at.add(8).cast::<u32>().read_unaligned();
        if elements.is_null() || count == 0 || count > 32 {
            return None;
        }
        let mut out = count.to_le_bytes().to_vec();
        for k in 0..count as usize {
            let e = elements.add(32 * k);
            let name = e.cast::<*const std::ffi::c_char>().read_unaligned();
            if name.is_null() {
                return None;
            }
            for field in 0..6 {
                out.extend_from_slice(&e.add(8 + 4 * field).cast::<u32>().read_unaligned().to_le_bytes());
            }
            let name = std::ffi::CStr::from_ptr(name).to_bytes();
            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
            out.extend_from_slice(name);
        }
        Some(out)
    }
}

fn input_layout(mut rest: &[u8]) -> Option<Vec<InputElement>> {
    fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (head, tail) = rest.split_at_checked(n)?;
        *rest = tail;
        Some(head)
    }
    let word = |rest: &mut &[u8]| Some(u32::from_le_bytes(take(rest, 4)?.try_into().ok()?));
    let count = word(&mut rest)?;
    let mut elements = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let [index, format, slot, offset, class, step] = [(); 6].map(|()| word(&mut rest));
        let len = word(&mut rest)? as usize;
        elements.push(InputElement {
            name: take(&mut rest, len)?.to_vec(),
            index: index?,
            format: format?,
            slot: slot?,
            offset: offset?,
            per_instance: class? == 1,
            step: step?,
        });
    }
    rest.is_empty().then_some(elements)
}

enum StreamPso {
    Compute(NativeProgram),
    Graphics(Stages, FixedState),
}

fn stream_state(made: StreamPso, compact: bool) -> PipelineState {
    match made {
        StreamPso::Compute(cs) => build_compute_pso(cs, compact),
        StreamPso::Graphics(stages, state) => build_graphics_pso(stages, state, compact),
    }
}

fn stream_pso(stream: &Stream, for_title: bool) -> Result<StreamPso, String> {
    if let Some(cs) = stream.containers[6] {
        let programs = container_programs(cs)?;
        let picked = pick(&programs, &[HwStage::Cs]).ok_or_else(|| "missing CS in stream".to_string())?;
        // Probe capture registration (probe-only inside named): stream
        // variant ids differ from scan/DB ids (Upscale/Apply miss).
        let parsed = Container::parse(cs).ok();
        let hash = parsed
            .as_ref()
            .and_then(|c| c.part(FourCC(*b"HASH")))
            .and_then(|p| p.data.get(4..20))
            .and_then(|h| <[u8; 16]>::try_from(h).ok());
        super::ambient::named(pengvin_shader::spirv::program_id(&picked.code), hash);
        return Ok(StreamPso::Compute(picked));
    }
    let mut stages = container_stages(std::array::from_fn(|k| stream.containers[k]), &stream.layout, for_title)?;
    if let Some(task) = stream.containers[7] {
        let programs = container_programs(task)?;
        let task = pick(&programs, &[HwStage::As])
            .ok_or_else(|| "the amplification shader's container holds no amplification program".to_string())?;
        let opts = options_for_native(&task);
        let mesh = stages
            .iter_mut()
            .find(|(stage, ..)| *stage == HwStage::Ms)
            .ok_or_else(|| "an amplification shader without a mesh shader".to_string())?;
        mesh.2.payload_bytes = opts.payload_bytes;
        stages.insert(0, (HwStage::As, task.patched_code(), opts));
    }
    Ok(StreamPso::Graphics(stages, stream.state.clone()))
}

pub(crate) extern "win64" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let bytes = unsafe { std::slice::from_raw_parts(desc.stream, desc.size) };
    let made = parse_stream(
        bytes,
        |at| bytecode_slice(unsafe { bytes.as_ptr().add(at).cast::<Bytecode>().read_unaligned() }),
        |at| layout_bytes(unsafe { bytes.as_ptr().add(at) }),
    )
    .and_then(|stream| stream_pso(&stream, true));
    match made {
        Ok(made) => {
            let mut pso = stream_state(made, true);
            pso.source = Some(super::first_use::Origin::recorded(super::first_use::STREAM, stream_origin(bytes)));
            object::hand_out(PIPELINE, Box::new(pso), iid, &PIPELINE_IIDS, out)
        }
        Err(why) => {
            tracing::warn!(%why, "CreatePipelineState failed");
            E_INVALIDARG
        }
    }
}

#[derive(Default)]
struct VsWaveLogState {
    seen_programs: HashSet<[u8; 32]>,
    reason_counts: HashMap<String, u64>,
}

static VS_WAVE_LOG: OnceLock<Mutex<VsWaveLogState>> = OnceLock::new();

pub(crate) fn vs_wave_reason_stats() -> Vec<(String, u64)> {
    let mut stats = VS_WAVE_LOG
        .get_or_init(|| Mutex::new(VsWaveLogState::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reason_counts
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect::<Vec<_>>();
    stats.sort_by(|a, b| a.0.cmp(&b.0));
    stats
}

fn detect_wave64(code: &[u8]) -> bool {
    let Ok(insts) = pengvin_shader::gfx10::decode(code) else {
        return true;
    };
    let mut w32 = 0usize;
    let mut w64 = 0usize;
    for i in &insts {
        match native::lane_mask_width(i) {
            Some(32) => w32 += 1,
            Some(64) => w64 += 1,
            _ => {}
        }
    }
    w64 >= w32
}

fn vs_wave_check_reason(code: &[u8], guessed_wave64: bool) -> Option<String> {
    match native::vertex_wave_size(code) {
        Ok(wave) if (wave == 64) == guessed_wave64 => None,
        Ok(wave) => Some(format!("native::graphics_stages expects wave{wave}")),
        Err(why) => {
            let reason = why.to_string();
            if reason.contains("unknown wave size") {
                None
            } else {
                Some(reason)
            }
        }
    }
}

fn record_vs_wave_reason(
    state: &mut VsWaveLogState,
    hash: [u8; 32],
    guessed_wave64: bool,
    reason: String,
) -> bool {
    let count = state.reason_counts.entry(reason.clone()).or_default();
    *count += 1;
    if *count == 1 {
        let id = format!(
            "{:02x}{:02x}{:02x}{:02x}",
            hash[0], hash[1], hash[2], hash[3]
        );
        tracing::warn!(
            stage = "vs",
            program = %id,
            guessed = if guessed_wave64 { 64 } else { 32 },
            %reason,
            "0x1c8 vertex shader wave size differs from native::graphics_stages"
        );
        return true;
    }
    false
}

fn log_vs_wave_mismatch_in(
    state: &Mutex<VsWaveLogState>,
    code: &[u8],
    guessed_wave64: bool,
) -> bool {
    let hash = *blake3::hash(code).as_bytes();
    {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.seen_programs.insert(hash) {
            return false;
        }
    }
    let Some(reason) = vs_wave_check_reason(code, guessed_wave64) else {
        return false;
    };
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    record_vs_wave_reason(&mut guard, hash, guessed_wave64, reason)
}

fn log_vs_wave_mismatch(code: &[u8], guessed_wave64: bool) -> bool {
    let state = VS_WAVE_LOG.get_or_init(|| Mutex::new(VsWaveLogState::default()));
    log_vs_wave_mismatch_in(state, code, guessed_wave64)
}

fn vgprs_from_rsrc1(rsrc1: u32, wave64: bool) -> u16 {
    let granules = (rsrc1 & 0x3f) + 1;
    (granules * if wave64 { 4 } else { 8 }).min(256) as u16
}

fn trim_native_piece(code_slice: &[u8], meta_slice: &[u8]) -> Vec<u8> {
    let dwords = u32_at(meta_slice, 8) as usize;
    let len = if dwords > 0 && dwords * 4 <= code_slice.len() {
        dwords * 4
    } else {
        code_slice.len()
    };
    code_slice[..len].to_vec()
}

/// The stages of a native graphics pipeline: each one's code and how it is translated.
type NativeStages = Vec<(HwStage, Vec<u8>, SpirvTranslateOptions)>;

fn build_native_graphics_from_slices(
    header: &[u8],
    ps_piece: Option<(&[u8], &[u8])>,
    vs_piece: Option<(&[u8], &[u8])>,
    ms_piece: Option<(&[u8], &[u8])>,
) -> Option<(NativeStages, FixedState, &'static str)> {
    let primitive = ms_piece.is_some();
    let h = |off: usize| u32_at(header, off);

    let (ps_in_addr_off, ps_in_ctrl_off, z_fmt_off, db_ctrl_off, col_fmt_off, sh_mask_off) =
        if primitive {
            (
                ph::PS_INPUT_ADDR,
                ph::PS_IN_CONTROL,
                ph::Z_FORMAT,
                ph::DB_SHADER_CONTROL,
                ph::COL_FORMAT,
                nh::SHADER_MASK + ph::STATE_SHIFT,
            )
        } else {
            (
                nh::PS_INPUT_ADDR,
                nh::PS_IN_CONTROL,
                nh::Z_FORMAT,
                nh::DB_SHADER_CONTROL,
                nh::COL_FORMAT,
                nh::SHADER_MASK,
            )
        };
    let ps_input_addr = h(ps_in_addr_off);
    let ps_in_control = h(ps_in_ctrl_off);
    let ps_z_format = h(z_fmt_off);
    let db_shader_control = h(db_ctrl_off);
    let ps_col_format = h(col_fmt_off);
    let ps_shader_mask = h(sh_mask_off);
    let mode_cntl_off = nh::PA_SC_MODE_CNTL_1 + if primitive { ph::STATE_SHIFT } else { 0 };
    let ps_per_sample = h(mode_cntl_off) & nh::PS_ITER_SAMPLE != 0;
    let ps_wave64 = (ps_in_control & nh::PS_W32) == 0;
    let ps_vgprs = vgprs_from_rsrc1(h(nh::PS_RSRC1), ps_wave64);
    let user_count = |rsrc2: u32| ((rsrc2 >> 1) & 0x1f) as u8;
    let ps_user = user_count(h(if primitive { ph::PS_RSRC2 } else { nh::PS_RSRC2 }));

    let mut stages = Vec::new();
    let has_ps = ps_piece.is_some();
    let mut read_by_pixel: Option<(Vec<u32>, u32, Vec<(u8, u8)>)> = None;
    if let Some((ps_code_s, ps_meta_s)) = ps_piece {
        let ps_code = trim_native_piece(ps_code_s, ps_meta_s);
        let cntl_at = if primitive { ph::PS_INPUT_CNTL } else { nh::PS_INPUT_CNTL };
        let cntl: Vec<u32> = (0..(ps_in_control & 0x3f) as usize)
            .map(|k| h(cntl_at + 4 * k))
            .collect();
        let float_mode = native::float_mode(h(nh::PS_RSRC1));
        let split_opts = pengvin_shader::ShaderOptions {
            wave64: ps_wave64,
            float_mode,
            ps_input_addr,
            user_sgpr_count: ps_user,
            target: backend::shader_target(),
            ..pengvin_shader::ShaderOptions::default()
        };
        let splits = pengvin_shader::spirv::checked_pixel_splits(&ps_code, &cntl, ps_in_control, &split_opts)
            .inspect_err(|why| tracing::warn!(%why, "0x1c8 pixel shader refused"))
            .ok()?;
        if pengvin_shader::spirv::pixel_link_wanted(&cntl, ps_in_control, &splits) {
            read_by_pixel = Some((cntl.clone(), ps_in_control, splits.clone()));
        }
        stages.push((
            HwStage::Ps,
            ps_code,
            SpirvTranslateOptions {
                ps_input_cntl: cntl,
                ps_input_splits: splits,
                stage: HwStage::Ps,
                wave64: ps_wave64,
                vgprs: ps_vgprs,
                float_mode,
                user_sgprs: ps_user,
                ps_input_addr,
                ps_in_control,
                ps_col_format,
                ps_shader_mask,
                ps_z_format,
                db_shader_control,
                ps_per_sample,
                ..SpirvTranslateOptions::default()
            },
        ));
    }
    let kind = if let Some((ms_code_s, ms_meta_s)) = ms_piece {
        let p = match native::primitive_stage(
            header,
            native::GraphicsPieces {
                code: ms_code_s,
                meta: ms_meta_s,
            },
        ) {
            Ok(p) => p,
            Err(why) => {
                tracing::warn!(%why, "0x1c8 primitive shader refused");
                return None;
            }
        };
        // The native NGG primitive stage still writes its exported vertex parameters even
        // when the pixel shader does not need a cross-stage link.  On RDNA1 the mesh fallback
        // needs that packed output configuration to size its parameter buffer and emit the
        // matching synthetic vertex shader.
        let vs_out_config = h(ph::VS_OUT_CONFIG);
        let (ps_input_cntl, ps_in_control, ps_input_splits) = match &read_by_pixel {
            Some((cntl, control, splits)) => (cntl.clone(), *control, splits.clone()),
            None => (Vec::new(), 0, Vec::new()),
        };
        stages.push((
            HwStage::Ms,
            p.code,
            SpirvTranslateOptions {
                ps_input_cntl,
                ps_input_splits,
                ps_in_control,
                vs_out_config,
                stage: HwStage::Ms,
                wave64: p.wave64,
                vgprs: p.vgprs,
                float_mode: p.float_mode,
                user_sgprs: p.user_sgprs,
                lds_bytes: p.lds_bytes,
                threads: [p.threads, 1, 1],
                mesh_limits: [p.threads, p.max_vertices, p.max_primitives],
                vs_pos_format: p.pos_format,
                vs_clip_cntl: p.clip_cntl,
                ngg_es_verts: p.es_verts,
                mesh_topology: p.topology,
                ..SpirvTranslateOptions::default()
            },
        ));
        if has_ps { "ms+ps" } else { "ms" }
    } else if let Some((vs_code_s, vs_meta_s)) = vs_piece {
        let vs_code = trim_native_piece(vs_code_s, vs_meta_s);
        let vs_wave64 = detect_wave64(&vs_code);
        if cfg!(feature = "diagnostics") {
            log_vs_wave_mismatch(&vs_code, vs_wave64);
        }
        let vs_vgprs = vgprs_from_rsrc1(h(nh::VS_RSRC1), vs_wave64);
        let (ps_input_cntl, ps_in_control, vs_out_config, ps_input_splits) = match &read_by_pixel {
            Some((cntl, control, splits)) => (cntl.clone(), *control, h(nh::VS_OUT_CONFIG), splits.clone()),
            None => (Vec::new(), 0, 0, Vec::new()),
        };
        stages.push((
            HwStage::Vs,
            vs_code,
            SpirvTranslateOptions {
                ps_input_cntl,
                ps_input_splits,
                ps_in_control,
                vs_out_config,
                stage: HwStage::Vs,
                wave64: vs_wave64,
                vgprs: vs_vgprs,
                float_mode: native::float_mode(h(nh::VS_RSRC1)),
                user_sgprs: user_count(h(nh::VS_RSRC2)),
                vs_pos_format: h(nh::POS_FORMAT),
                vs_clip_cntl: h(nh::CLIP_CNTL),
                ..SpirvTranslateOptions::default()
            },
        ));
        if has_ps { "vs+ps" } else { "vs" }
    } else if has_ps {
        "ps"
    } else {
        return None;
    };

    let state = native::render_state(header, primitive).map_or_else(
        |_| FixedState::default(),
        |rs| {
            FixedState::from_render_state(
                &rs,
                if has_ps { ps_col_format } else { 0 },
                if has_ps { ps_shader_mask } else { 0 },
                ps_z_format,
            )
        },
    );
    Some((stages, state, kind))
}

pub(crate) extern "win64" fn create_native_graphics(
    _: This,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let _creating = pengvin_probe::span!("pipeline: a graphics pipeline is created");
    let Some(d) = read_slice(desc as usize, 0x88) else {
        return E_INVALIDARG;
    };
    let words: Vec<u64> = d
        .as_chunks::<8>()
        .0
        .iter()
        .map(|c| u64::from_le_bytes(*c))
        .collect();
    // The title keeps these in memory it maps write-combined for the card, which the CPU reads at
    // ~25 MB/s against ~10 GB/s for our own copy (#755 P15b, RX 9070 XT). Every check below walks
    // the pieces, so each is read from the title once, here, and the rest works on the copy.
    let Some(header) = read_slice(words[1] as usize, words[2] as usize).map(<[u8]>::to_vec) else {
        return E_INVALIDARG;
    };
    let header = header.as_slice();
    let primitive = words.get(13).copied().unwrap_or(0) != 0;
    let owned_pair = |code_idx: usize, meta_idx: usize| -> Option<(Vec<u8>, Vec<u8>)> {
        let code_ptr = words.get(code_idx).copied().unwrap_or(0) as usize;
        let code_len = words.get(code_idx + 1).copied().unwrap_or(0) as usize;
        let meta_ptr = words.get(meta_idx).copied().unwrap_or(0) as usize;
        let meta_len = words.get(meta_idx + 1).copied().unwrap_or(0) as usize;
        Some((read_slice(code_ptr, code_len)?.to_vec(), read_slice(meta_ptr, meta_len)?.to_vec()))
    };
    let ps_owned = owned_pair(5, 7);
    let vs_owned = if primitive { None } else { owned_pair(9, 11) };
    let ms_owned = if primitive { owned_pair(13, 15) } else { None };
    fn borrow(p: &Option<(Vec<u8>, Vec<u8>)>) -> Option<(&[u8], &[u8])> {
        p.as_ref().map(|(code, meta)| (code.as_slice(), meta.as_slice()))
    }
    let (ps_piece, vs_piece, ms_piece) = (borrow(&ps_owned), borrow(&vs_owned), borrow(&ms_owned));
    let Some((stages, mut state, _)) =
        build_native_graphics_from_slices(header, ps_piece, vs_piece, ms_piece)
    else {
        return E_INVALIDARG;
    };
    let block = read_slice(words[3] as usize, words[4] as usize).map(<[u8]>::to_vec);
    let block = block.as_deref();
    if let Some(block) = block {
        state.declare_native(block);
    }
    let mut pso = build_graphics_pso(stages, state, true);
    let metas: Vec<(HwStage, &[u8])> = [(HwStage::Ps, ps_piece), (HwStage::Vs, vs_piece), (HwStage::Ms, ms_piece), (HwStage::Gs, ms_piece)]
        .into_iter()
        .filter_map(|(stage, piece)| piece.map(|(_, meta)| (stage, meta)))
        .collect();
    probe_programs(&pso, &metas);
    pso.root_flags = crate::root::blob(words[0] as This)
        .and_then(crate::root::blob_flags)
        .map(|(f, _)| f);
    pso.source = Some(super::first_use::Origin::native(super::shipped::graphics_source(
        header,
        block.unwrap_or(&[]),
        ps_piece,
        vs_piece,
        ms_piece,
    )));
    object::hand_out(PIPELINE, Box::new(pso), iid, &PIPELINE_IIDS, out)
}

const DERIVED_PATCH: usize = 0x14c;

/// Zeroes the padding of a `D3D12_DEPTH_STENCIL_DESC` / `DESC1`: the two bytes between
/// `StencilWriteMask` and `FrontFace`. The title leaves them uninitialized, so without this the
/// same state hashes as many (#1446).
fn clear_depth_pads(depth: &mut [u8]) {
    depth[18..20].fill(0);
}

fn clear_blend_pads(blend: &mut [u8]) {
    for k in 0..8 {
        let mask = 8 + 40 * k + 36;
        blend[mask + 1..mask + 4].fill(0);
    }
}

pub(crate) fn clear_patch_pads(patches: &mut [u8]) {
    if !patches.len().is_multiple_of(DERIVED_PATCH) {
        return;
    }
    for patch in patches.as_chunks_mut::<DERIVED_PATCH>().0 {
        match u32_at(patch, 0) {
            0 => clear_depth_pads(&mut patch[4..4 + 52]),
            2 => clear_blend_pads(&mut patch[4..4 + 328]),
            _ => {}
        }
    }
}

const NATIVE_TARGET_FORMATS: usize = 0x10;
const NATIVE_DEPTH_FORMAT: usize = 0x24;
const NATIVE_TARGET_COUNT: usize = 0x25;
const NATIVE_TOPOLOGY_AND_CUT: usize = 0x26;
const NATIVE_SAMPLES: usize = 0x28;

pub(crate) fn target_output_kinds(targets: &Targets) -> [u8; 8] {
    std::array::from_fn(|k| backend::vk_format_class(targets.colors[k]))
}

pub(crate) fn native_target_output_kinds(block: &[u8]) -> [u8; 8] {
    let mut kinds = [0u8; 8];
    if block.len() < NATIVE_SAMPLES + 4 {
        return kinds;
    }
    let count = usize::from(block[NATIVE_TARGET_COUNT]).min(8);
    for (k, slot) in kinds.iter_mut().enumerate().take(count) {
        let dxgi = u32::from(block[NATIVE_TARGET_FORMATS + k]);
        if dxgi != 0 {
            let vk = backend::dxgi_to_vk_format(dxgi);
            *slot = backend::vk_format_class(vk);
        }
    }
    kinds
}

impl FixedState {
    fn clear_pads(&mut self) {
        clear_depth_pads(&mut self.depth);
        clear_blend_pads(&mut self.blend);
    }

    fn declare_native(&mut self, block: &[u8]) {
        if block.len() < NATIVE_SAMPLES + 4 {
            return;
        }
        for k in 0..8 {
            self.rtv_formats[k] = u32::from(block[NATIVE_TARGET_FORMATS + k]);
        }
        self.rtv_count = u32::from(block[NATIVE_TARGET_COUNT]).min(8);
        self.dsv_format = u32::from(block[NATIVE_DEPTH_FORMAT]);
        self.topology_type = u32::from(block[NATIVE_TOPOLOGY_AND_CUT] & 0xf);
        self.strip_cut = strip_cut_value(u32::from(block[NATIVE_TOPOLOGY_AND_CUT] >> 4));
        self.samples = u32::from(u16::from_le_bytes([block[NATIVE_SAMPLES], block[NATIVE_SAMPLES + 1]])).max(1);
    }
}

fn strip_cut_value(value: u32) -> u32 {
    match value {
        0 => 0,
        1 => 0xffff,
        2 => 0xffff_ffff,
        other => {
            tracing::warn!(value = other, "unknown index buffer strip cut value: strips are not cut");
            0
        }
    }
}

fn derived_state(base: &FixedState, patches: &[u8]) -> Result<(FixedState, u8), u32> {
    let mut state = base.clone();
    let mut parts = 0u8;
    for patch in patches.as_chunks::<DERIVED_PATCH>().0 {
        let body = &patch[4..];
        match u32_at(patch, 0) {
            0 => {
                state.depth.copy_from_slice(&body[..52]);
                state.stencil_back_masks = None;
                parts |= 1 << 0;
            }
            1 => {
                state.rasterizer.copy_from_slice(&body[..44]);
                state.bias_units = None;
                parts |= 1 << 1;
            }
            2 => {
                state.blend.copy_from_slice(&body[..328]);
                parts |= 1 << 2;
            }
            3 => {
                state.sample_mask = u32_at(body, 0);
                parts |= 1 << 3;
            }
            5 => {}
            part => return Err(part),
        }
    }
    state.clear_pads();
    Ok((state, parts))
}

fn canonical_patches(state: &FixedState, parts: u8) -> Vec<u8> {
    let count = (parts & 0x0f).count_ones() as usize;
    let mut out = vec![0u8; count * DERIVED_PATCH];
    let mut at = 0;
    if parts & (1 << 0) != 0 {
        out[at..at + 4].copy_from_slice(&0u32.to_le_bytes());
        out[at + 4..at + 4 + 52].copy_from_slice(&state.depth);
        at += DERIVED_PATCH;
    }
    if parts & (1 << 1) != 0 {
        out[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
        out[at + 4..at + 4 + 44].copy_from_slice(&state.rasterizer);
        at += DERIVED_PATCH;
    }
    if parts & (1 << 2) != 0 {
        out[at..at + 4].copy_from_slice(&2u32.to_le_bytes());
        out[at + 4..at + 4 + 328].copy_from_slice(&state.blend);
        at += DERIVED_PATCH;
    }
    if parts & (1 << 3) != 0 {
        out[at..at + 4].copy_from_slice(&3u32.to_le_bytes());
        out[at + 4..at + 8].copy_from_slice(&state.sample_mask.to_le_bytes());
    }
    out
}

pub(crate) extern "win64" fn create_derived(
    _: This,
    base: This,
    count: u32,
    patches: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(base) = inspect(base) else {
        return E_INVALIDARG;
    };
    let Some(template) = base.graphics_template() else {
        return E_INVALIDARG;
    };
    let patches = match count {
        0 => &[][..],
        n => match read_slice(patches as usize, n as usize * DERIVED_PATCH) {
            Some(p) => p,
            None => return E_INVALIDARG,
        },
    };
    let (state, new_parts) = match derived_state(&template.state, patches) {
        Ok(res) => res,
        Err(part) => {
            tracing::warn!(part, "CreateDerivedPipelineStateX: unknown patch part");
            return E_INVALIDARG;
        }
    };
    let parts = base.derived_parts.unwrap_or(0) | new_parts;
    let pso = base.derive(template, FixedStateRef::intern(state), (parts != 0).then_some(parts));
    object::hand_out(PIPELINE, Box::new(pso), iid, &PIPELINE_IIDS, out)
}

pub(crate) extern "win64" fn create_native_compute(
    _: This,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let _creating = pengvin_probe::span!("pipeline: a compute pipeline is created");
    let Some(d) = read_slice(desc as usize, 0x48) else {
        return E_INVALIDARG;
    };
    let w = |i: usize| u64::from_le_bytes(d[8 * i..8 * i + 8].try_into().unwrap()) as usize;
    let (Some(packet), Some(hash), Some(code), Some(meta)) = (
        read_slice(w(1), w(2)).map(<[u8]>::to_vec),
        read_slice(w(3), w(4)).map(<[u8]>::to_vec),
        read_slice(w(5), w(6)).map(<[u8]>::to_vec),
        read_slice(w(7), w(8)).map(<[u8]>::to_vec),
    ) else {
        return E_INVALIDARG;
    };
    let (packet, hash, code, meta) = (packet.as_slice(), hash.as_slice(), code.as_slice(), meta.as_slice());
    let root_flags = crate::root::blob(w(0) as This)
        .and_then(crate::root::blob_flags)
        .map(|(f, _)| f);
    let source = super::shipped::compute_source(packet, hash, code, meta);
    let stage = super::shipped::source_hash(meta);
    super::first_use::note(super::first_use::Pending::Root(source, root_flags, stage));
    match pengvin_shader::fspx_compute_slices(packet, hash, code, meta, root_flags) {
        Ok(cs) => {
            let face = super::ambient::face(stage);
            let mut pso = build_compute_pso(cs, true);
            super::ambient::built();
            probe_programs(&pso, &[(HwStage::Cs, meta)]);
            super::ambient::named(pso.program_ids()[0], stage);
            if face {
                static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let source: String = stage.iter().flatten().map(|b| format!("{b:02x}")).collect();
                if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 25 {
                    tracing::info!(
                        program = format!("{:08x}", pso.program_ids()[0]),
                        source,
                        "AMBIENT: a face program's shared memory is left unbounded"
                    );
                }
            }
            pso.source = Some(super::first_use::Origin::native(source));
            pso.root_flags = root_flags;
            object::hand_out(PIPELINE, Box::new(pso), iid, &PIPELINE_IIDS, out)
        }
        Err(why) => {
            tracing::warn!(%why, "CreateNativeComputePipelineState (0x218) failed");
            E_INVALIDARG
        }
    }
}

#[repr(C)]
struct StateSubobject {
    ty: u32,
    desc: *const u8,
}

#[repr(C)]
struct StateObjectDesc {
    ty: u32,
    num_subobjects: u32,
    subobjects: *const StateSubobject,
}


/// Boot-trace gate (RT-init investigation): `PENGVIN_RT_TRACE` set and not
/// "0" enables one info line per traced call. Default off: no behavior change.
fn rt_trace() -> bool {
    match std::env::var("PENGVIN_RT_TRACE") {
        Ok(v) => {
            let v = v.trim();
            !v.is_empty() && v != "0"
        }
        Err(_) => false,
    }
}

pub(crate) extern "win64" fn create_state_object(
    _: This,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(so) = (unsafe { desc.cast::<StateObjectDesc>().as_ref() }) else {
        return E_INVALIDARG;
    };
    if rt_trace() {
        tracing::info!(
            num_subobjects = so.num_subobjects,
            "RT_TRACE CreateStateObject entry"
        );
    }
    let mut stages = Vec::new();
    if !so.subobjects.is_null() && so.num_subobjects > 0 {
        let subs = unsafe { std::slice::from_raw_parts(so.subobjects, so.num_subobjects as usize) };
        for sub in subs {
            if sub.ty == 5 && !sub.desc.is_null() {
                let bc = unsafe { sub.desc.cast::<Bytecode>().read_unaligned() };
                if let Some(bytes) = bytecode_slice(bc)
                    && let Ok(progs) = container_programs(bytes)
                {
                    for p in progs {
                        static SAID_STATEOBJ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        if SAID_STATEOBJ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
                            tracing::info!(
                                prog = format!("{:08x}", pengvin_shader::spirv::program_id(&p.code)),
                                stage = format!("{:?}", p.stage),
                                "PIPELINE: a state-object subobject program is made (not named, not dispatchable)"
                            );
                        }
                        let opts = options_for_native(&p);
                        let code = p.patched_code();
                        let _ = translate_cached(&code, &opts);
                    }
                }
            }
        }
    }
    let pso = Box::new(PipelineState {
        object: Object::new(&STATE_OBJECT_FUNCTIONS),
        serial: next_pipeline(),
        kind: PipelineKind::StateObject,
        users: Arc::from([]),
        dispatch: None,
        source: None,
        depth_bias: (0.0, 0.0, 0.0),
        strip_cut: 0,
        root_flags: None,
        compute: true,
        mesh: false,
        wave32: true,
        depth_bounds: false,
        derived_parts: None,
        warmed: false,
    });
    object::hand_out(PIPELINE, pso, iid, &STATE_OBJECT_IIDS, out)
}

#[allow(clippy::type_complexity)]
fn radv_compile_cache() -> &'static Mutex<HashMap<[u8; 32], Result<(), String>>> {
    static CACHE: OnceLock<Mutex<HashMap<[u8; 32], Result<(), String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn find_dump_piece(dir: &std::path::Path, word: usize) -> Option<Vec<u8>> {
    let prefix = format!("w{word}_");
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        name.starts_with(&prefix)
            .then(|| std::fs::read(entry.path()).ok())
            .flatten()
    })
}

fn hash_compute_vk(stage_hash: &[u8; 32], wave64: bool) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[0u8, u8::from(wave64)]);
    h.update(stage_hash);
    *h.finalize().as_bytes()
}

fn hash_graphics_vk(stage_hashes: &[(u32, bool, [u8; 32])], state: &FixedState) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[1u8]);
    h.update(&(stage_hashes.len() as u32).to_le_bytes());
    for (stage_bit, wave64, sh) in stage_hashes {
        h.update(&stage_bit.to_le_bytes());
        h.update(&[u8::from(*wave64)]);
        h.update(sh);
    }
    h.update(&state.blend);
    h.update(&state.sample_mask.to_le_bytes());
    h.update(&state.rasterizer);
    h.update(&state.depth);
    h.update(&state.bias_units.map_or([0xff; 4], f32::to_le_bytes));
    h.update(&state.stencil_back_masks.map_or([0xff; 3], |[r, w]| [1, r, w]));
    h.update(&[u8::from(state.depth_bounds)]);
    h.update(&state.topology_type.to_le_bytes());
    h.update(&state.rtv_count.to_le_bytes());
    for fmt in state.rtv_formats {
        h.update(&fmt.to_le_bytes());
    }
    h.update(&state.dsv_format.to_le_bytes());
    h.update(&state.samples.to_le_bytes());
    *h.finalize().as_bytes()
}

#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct DumpStage {
    pub stage: HwStage,
    pub native_code_bytes: usize,
    pub words: usize,
    pub validation: Option<Vec<u32>>,
    pub translate: std::time::Duration,
    pub translate_cpu: std::time::Duration,
    pub program: u32,
    pub code_array_bytes: usize,
    pub shape: Option<pengvin_shader::spirv::ControlFlowShape>,
    /// What RADV made of the stage; `None` when nothing was compiled or the driver's blob is not RADV's.
    pub isa: Option<IsaStats>,
}

/// The final program as RADV's shader object blob records it (`radv_shader_binary_legacy`, Mesa 26.3).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IsaStats {
    pub code_bytes: u32,
    pub vgprs: u32,
    pub sgprs: u32,
    pub spilled_vgprs: u32,
    pub spilled_sgprs: u32,
    pub scratch_per_wave: u32,
}


impl IsaStats {
    /// Cache UUID (16), metadata (4), presence (4), BLAKE3 (32), total size (4), then the binary:
    /// its `ac_shader_config` at +4, its code size at +640.
    fn of_radv_blob(blob: &[u8]) -> Option<Self> {
        const BINARY: usize = 60;
        let at = |o: usize| Some(u32::from_le_bytes(blob.get(BINARY + o..BINARY + o + 4)?.try_into().ok()?));
        (u32::from_le_bytes(blob.get(20..24)?.try_into().ok()?) == 1).then_some(())?;
        Some(Self {
            sgprs: at(4)?,
            vgprs: at(8)?,
            spilled_sgprs: at(16)?,
            spilled_vgprs: at(20)?,
            scratch_per_wave: at(40)?,
            code_bytes: at(640)?,
        })
    }
}

#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct DumpCompile {
    pub key: [u8; 32],
    pub source_index: Option<usize>,
    pub kind: &'static str,
    pub fresh: bool,
    pub compile: std::time::Duration,
    pub compile_cpu: std::time::Duration,
    pub stages: Vec<DumpStage>,
}

static TRANSLATE_ONLY: AtomicBool = AtomicBool::new(false);

#[doc(hidden)]
pub fn set_translate_only(on: bool) {
    TRANSLATE_ONLY.store(on, Ordering::Relaxed);
}

fn code_array_bytes(spirv: &[u32]) -> usize {
    let mut words32: Vec<u32> = Vec::new();
    let mut quads: Vec<u32> = Vec::new();
    let mut arrays: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut constants: HashMap<u32, u32> = HashMap::new();
    let mut pointees: HashMap<u32, u32> = HashMap::new();
    let mut bytes = 0;
    let mut at = 5;
    while let Some(&first) = spirv.get(at) {
        let (count, op) = ((first >> 16) as usize, first & 0xffff);
        let Some(w) = spirv.get(at..at + count.max(1)) else {
            break;
        };
        match op {
            21 if count >= 4 && w[2] == 32 => words32.push(w[1]),
            23 if count >= 4 && w[3] == 4 && words32.contains(&w[2]) => quads.push(w[1]),
            28 if count >= 4 => {
                arrays.insert(w[1], (w[2], w[3]));
            }
            43 if count >= 4 => {
                constants.insert(w[2], w[3]);
            }
            32 if count >= 4 => {
                pointees.insert(w[1], w[3]);
            }
            59 if count >= 5 && w[3] == 7 => {
                let array = pointees.get(&w[1]).and_then(|t| arrays.get(t));
                if let Some(&(element, length)) = array
                    && quads.contains(&element)
                {
                    bytes = bytes.max(16 * constants.get(&length).copied().unwrap_or(0) as usize);
                }
            }
            _ => {}
        }
        at += count.max(1);
    }
    bytes
}

fn thread_cpu() -> std::time::Duration {
    #[repr(C)]
    struct Timespec {
        seconds: i64,
        nanoseconds: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, out: *mut Timespec) -> i32;
    }
    const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
    let mut ts = Timespec { seconds: 0, nanoseconds: 0 };
    if unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut ts) } != 0 {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::new(ts.seconds as u64, ts.nanoseconds as u32)
}

fn translate_dump_stage(
    stage: HwStage,
    code: &[u8],
    opts: &SpirvTranslateOptions,
    validate: bool,
) -> Result<(Vec<u32>, DumpStage), String> {
    let t = std::time::Instant::now();
    let cpu = thread_cpu();
    let words = backend::translate_gfx10_to_spirv(code, opts)
        .map_err(|e| format!("SPIR-V translate ({stage:?}): {e}"))?;
    let translate = t.elapsed();
    let translate_cpu = thread_cpu().saturating_sub(cpu);
    let shape = pengvin_shader::spirv::control_flow_shape(code, opts.wave64).ok();
    let validation = if validate {
        Some(backend::translate_for_validation(code, opts)?)
    } else {
        None
    };
    let info = DumpStage {
        stage,
        native_code_bytes: code.len(),
        words: words.len(),
        validation,
        translate,
        translate_cpu,
        program: pengvin_shader::spirv::program_id(code),
        code_array_bytes: code_array_bytes(&words),
        shape,
        isa: None,
    };
    Ok((words, info))
}

#[doc(hidden)]
pub fn compile_dump_pso_radv(
    dir: &std::path::Path,
    validate: bool,
) -> Result<DumpCompile, String> {
    let vk = backend::get().ok_or_else(|| "Vulkan backend unavailable".to_string())?;
    let name = dir
        .file_name()
        .map(|s| s.to_string_lossy())
        .ok_or_else(|| "missing directory name".to_string())?;

    if name.starts_with("218_") {
        let packet = find_dump_piece(dir, 1).ok_or_else(|| "missing 218 w1 packet".to_string())?;
        let hash = find_dump_piece(dir, 3).unwrap_or_default();
        let code = find_dump_piece(dir, 5).ok_or_else(|| "missing 218 w5 code".to_string())?;
        let meta = find_dump_piece(dir, 7).ok_or_else(|| "missing 218 w7 meta".to_string())?;
        let root_flags = std::fs::read(dir.join("rts0.bin"))
            .ok()
            .and_then(|b| crate::root::blob_flags(&b))
            .map(|(f, _)| f);
        let cs = pengvin_shader::fspx_compute_slices(&packet, &hash, &code, &meta, root_flags)
            .map_err(|e| format!("fspx_compute_slices failed: {e}"))?;
        return compile_dump_compute(vk, &cs, validate);
    }

    if name.starts_with("1c8_") {
        let header = find_dump_piece(dir, 1).ok_or_else(|| "missing 1c8 w1 header".to_string())?;
        let ps = find_dump_piece(dir, 5).zip(find_dump_piece(dir, 7));
        let vs = find_dump_piece(dir, 9).zip(find_dump_piece(dir, 11));
        let ms = find_dump_piece(dir, 13).zip(find_dump_piece(dir, 15));
        let (stages, mut state, kind) = build_native_graphics_from_slices(
            &header,
            ps.as_ref().map(|(c, m)| (c.as_slice(), m.as_slice())),
            vs.as_ref().map(|(c, m)| (c.as_slice(), m.as_slice())),
            ms.as_ref().map(|(c, m)| (c.as_slice(), m.as_slice())),
        )
        .ok_or_else(|| "no valid graphics stages in 1c8 dump".to_string())?;
        if let Some(block) = find_dump_piece(dir, 3) {
            state.declare_native(&block);
        }
        return compile_dump_graphics(vk, stages, state, kind, validate);
    }

    if name.starts_with("2b0_") {
        return match dump_stream(dir)? {
            StreamPso::Compute(cs) => compile_dump_compute(vk, &cs, validate),
            StreamPso::Graphics(stages, state) => {
                let kind = graphics_kind(&stages);
                compile_dump_graphics(vk, stages, state, kind, validate)
            }
        };
    }

    Err(format!("unknown dump PSO directory prefix: {name}"))
}

fn compile_dump_object(vk: &backend::VkBackend, words: &[u32], stage: u32, link: objects::Link, wave64: bool) -> Result<Option<IsaStats>, String> {
    with_dump_object(vk, words, stage, link, wave64, |shader| {
        Ok(vk.shader_object_binary(shader).ok().and_then(|blob| IsaStats::of_radv_blob(&blob)))
    })
}

fn with_dump_object<T>(
    vk: &backend::VkBackend,
    words: &[u32],
    stage: u32,
    link: objects::Link,
    wave64: bool,
    inspect: impl FnOnce(crate::vk::ffi::VkShaderEXT) -> Result<T, String>,
) -> Result<T, String> {
    let subgroups = vk.shader_object_subgroups(stage, wave64);
    let shader = vk.create_shader_object(&ShaderObjectDesc {
        stage,
        next_stage: link.next_stage,
        flags: link.flags | subgroups.flags,
        required_subgroup_size: subgroups.required_size,
        code: ShaderCode::Spirv(words),
    })?;
    let result = inspect(shader);
    vk.destroy_shader_object(shader);
    result
}

/// Measure one compute module from `translation_dump --target nvidia` after installing a private cache.
pub fn measure_compute_object(words: &[u32]) -> Result<(), String> {
    let ctx = crate::vk::VkContext::global().map_err(|e| format!("no Vulkan device: {e}"))?;
    if ctx.driver_id != crate::vk::ffi::VK_DRIVER_ID_NVIDIA_PROPRIETARY {
        return Err(format!("expected the NVIDIA driver, got {}", ctx.device_name));
    }
    println!("device={} words={}", ctx.device_name, words.len());
    backend::ready()?;
    let vk = backend::get().expect("backend ready");
    // NVIDIA runs both wave sizes in 32-lane subgroups.
    let (result, (create, _)) = backend::time_job(|| {
        with_dump_object(vk, words, VK_SHADER_STAGE_COMPUTE_BIT, objects::Link::default(), false, |shader| {
            let start = std::time::Instant::now();
            let binary = vk.shader_object_binary(shader)?;
            Ok((binary.len(), start.elapsed()))
        })
    });
    let (bytes, extract) = result?;
    println!(
        "create_ms={:.3} extract_ms={:.3} binary_bytes={bytes}",
        create.as_secs_f64() * 1e3,
        extract.as_secs_f64() * 1e3,
    );
    Ok(())
}

fn compile_dump_compute(
    vk: &backend::VkBackend,
    cs: &NativeProgram,
    validate: bool,
) -> Result<DumpCompile, String> {
    let opts = options_for_native(cs);
    let patched = cs.patched_code();
    let sh = shader_hash(&patched, &opts);
    let key = hash_compute_vk(&sh, opts.wave64);
    if let Some(cached) = radv_compile_cache().lock().unwrap().get(&key).cloned() {
        return cached.map(|()| DumpCompile {
            key,
            source_index: None,
            kind: "cs",
            fresh: false,
            compile: std::time::Duration::ZERO,
            compile_cpu: std::time::Duration::ZERO,
            stages: Vec::new(),
        });
    }
    let (words, mut info) = translate_dump_stage(HwStage::Cs, &patched, &opts, validate)?;
    let t = std::time::Instant::now();
    let cpu = thread_cpu();
    let compiled = if TRANSLATE_ONLY.load(Ordering::Relaxed) {
        Ok(())
    } else {
        compile_dump_object(vk, &words, VK_SHADER_STAGE_COMPUTE_BIT, objects::Link::default(), opts.wave64)
            .map(|isa| info.isa = isa)
    };
    let compile = t.elapsed();
    let compile_cpu = thread_cpu().saturating_sub(cpu);
    radv_compile_cache()
        .lock()
        .unwrap()
        .entry(key)
        .or_insert_with(|| compiled.clone());
    compiled.map(|()| DumpCompile {
        key,
        source_index: None,
        kind: "cs",
        fresh: true,
        compile,
        compile_cpu,
        stages: vec![info],
    })
}

#[doc(hidden)]
pub fn compile_shipped_compute_indices_radv(
    game: &std::path::Path,
    indices: &[usize],
) -> Vec<(usize, Result<DumpCompile, String>)> {
    let db = match super::shipped::Shipped::open(game) {
        Ok(db) => db,
        Err(e) => return indices.iter().map(|&k| (k, Err(e.clone()))).collect(),
    };
    let roots = super::first_use::roots();
    indices
        .iter()
        .map(|&k| {
            let result = (|| {
                let e = db.compute(k)?;
                let root_flags = roots.get(&e.source()).copied().flatten();
                let cs = pengvin_shader::fspx_compute_slices(
                    e.packet, e.hash, e.code, e.meta, root_flags,
                )
                .map_err(|e| format!("fspx_compute_slices failed: {e}"))?;
                let mut out = compile_dump_compute(
                    backend::get().ok_or("Vulkan backend unavailable")?,
                    &cs,
                    false,
                )?;
                out.source_index = Some(k);
                Ok(out)
            })();
            (k, result)
        })
        .collect()
}

#[doc(hidden)]
pub fn census_shipped_stencil_back_masks(
    game: &std::path::Path,
) -> Result<(usize, usize, usize), String> {
    let db = super::shipped::Shipped::open(game)?;
    let mut stencil_enabled = 0;
    let mut differing_back_masks = 0;
    for index in 0..db.graphics_count() {
        let (header, primitive) = db.graphics_render_state_header(index)?;
        let state = native::render_state(header, primitive)
            .map_err(|e| format!("shipped graphics {index}: {e}"))?;
        if state.depth_control & 1 == 0 {
            continue;
        }
        stencil_enabled += 1;
        let masks = |value: u32| [((value >> 8) & 0xff) as u8, ((value >> 16) & 0xff) as u8];
        if masks(state.stencil_ref_mask_bf) != masks(state.stencil_ref_mask) {
            differing_back_masks += 1;
        }
    }
    Ok((db.graphics_count(), stencil_enabled, differing_back_masks))
}

fn compile_dump_graphics(
    vk: &backend::VkBackend,
    mut stages: Stages,
    state: FixedState,
    kind: &'static str,
    validate: bool,
) -> Result<DumpCompile, String> {
    let mesh = stages.iter().any(|(s, _, _)| *s == HwStage::Ms);
    let targets = declared_targets(&state, mesh)
        .ok_or_else(|| format!("declared targets unknown: formats {:?} depth {} topology type {} samples {}", state.rtv_formats, state.dsv_format, state.topology_type, state.samples))?;

    graphics_user_layout(&mut stages);
    let written = written_slots(&stages);
    let kinds = output_kinds(&targets, written);
    for (stage, _, opts) in &mut stages {
        if *stage == HwStage::Ps {
            opts.ps_output_kinds = kinds;
            opts.ps_dual_source = state.dual_source(&targets);
        }
    }
    leave_unread_outputs(&mut stages);
    let stage_hashes: Vec<(u32, bool, [u8; 32])> = stages
        .iter()
        .map(|(stage, code, opts)| {
            (
                hw_stage_to_vk(*stage),
                opts.wave64,
                shader_hash(code, opts),
            )
        })
        .collect();
    let key = hash_graphics_vk(&stage_hashes, &state);
    if let Some(cached) = radv_compile_cache().lock().unwrap().get(&key).cloned() {
        return cached.map(|()| DumpCompile {
            key,
            source_index: None,
            kind,
            fresh: false,
            compile: std::time::Duration::ZERO,
            compile_cpu: std::time::Duration::ZERO,
            stages: Vec::new(),
        });
    }

    let mut vk_stages: Vec<(u32, bool, Vec<u32>)> = Vec::with_capacity(stages.len());
    let mut infos = Vec::with_capacity(stages.len());
    for (stage, code, opts) in stages {
        let (words, info) = translate_dump_stage(stage, &code, &opts, validate)?;
        infos.push(info);
        vk_stages.push((hw_stage_to_vk(stage), opts.wave64, words));
    }
    let t = std::time::Instant::now();
    let cpu = thread_cpu();
    let compiled = if TRANSLATE_ONLY.load(Ordering::Relaxed) {
        Ok(())
    } else {
        let bits: Vec<u32> = vk_stages.iter().map(|(stage, ..)| *stage).collect();
        vk_stages
            .iter()
            .zip(objects::links(&bits))
            .zip(infos.iter_mut())
            .try_for_each(|(((stage, wave64, words), link), info)| {
                info.isa = compile_dump_object(vk, words, *stage, link, *wave64)?;
                Ok(())
            })
    };
    let compile = t.elapsed();
    let compile_cpu = thread_cpu().saturating_sub(cpu);
    radv_compile_cache()
        .lock()
        .unwrap()
        .entry(key)
        .or_insert_with(|| compiled.clone());
    compiled.map(|()| DumpCompile {
        key,
        source_index: None,
        kind,
        fresh: true,
        compile,
        compile_cpu,
        stages: infos,
    })
}

fn graphics_kind(stages: &Stages) -> &'static str {
    let has = |wanted: &[HwStage]| stages.iter().any(|(s, _, _)| wanted.contains(s));
    let ps = has(&[HwStage::Ps]);
    match (has(&[HwStage::Ms]), has(&[HwStage::Hs, HwStage::Ls]), has(&[HwStage::Vs, HwStage::Es, HwStage::Gs])) {
        (true, _, _) if ps && has(&[HwStage::As]) => "as+ms+ps",
        (true, _, _) if has(&[HwStage::As]) => "as+ms",
        (true, _, _) if ps => "ms+ps",
        (true, _, _) => "ms",
        (_, true, _) if ps => "tess+ps",
        (_, true, _) => "tess",
        (_, _, true) if ps => "vs+ps",
        (_, _, true) => "vs",
        _ => "ps",
    }
}

fn dump_stream(dir: &std::path::Path) -> Result<StreamPso, String> {
    let desc = std::fs::read(dir.join("desc.bin")).map_err(|e| format!("desc.bin: {e}"))?;
    let pieces: HashMap<usize, Vec<u8>> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let word = name.strip_prefix('w')?.split_once('_')?.0.parse().ok()?;
            Some((word, std::fs::read(entry.path()).ok()?))
        })
        .collect();
    let names = std::fs::read_to_string(dir.join("semantics.txt")).unwrap_or_default();
    let layout = |at: usize| {
        let raw = pieces.get(&(at / 8))?;
        let names: Vec<&str> = names.lines().collect();
        let count = raw.len() / 32;
        let mut out = (count as u32).to_le_bytes().to_vec();
        for (e, name) in raw.as_chunks::<32>().0.iter().zip(names.iter().chain(std::iter::repeat(&""))) {
            out.extend_from_slice(&e[8..32]);
            out.extend_from_slice(&(name.len() as u32).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        Some(out)
    };
    let stream = parse_stream(&desc, |at| pieces.get(&(at / 8)).map(Vec::as_slice), layout)?;
    stream_pso(&stream, false)
}

#[doc(hidden)]
pub struct PooledPso {
    pso: Box<PipelineState>,
    targets: Option<Targets>,
}

impl PooledPso {
    #[doc(hidden)]
    pub fn first_use(&self) -> bool {
        if self.pso.compute {
            self.pso.compute_bound(false).is_some()
        } else {
            self.targets.is_some_and(|t| self.pso.graphics_bound(&t).is_some())
        }
    }
}

#[doc(hidden)]
pub fn create_dump_pso(dir: &std::path::Path) -> Result<PooledPso, String> {
    let name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name.starts_with("218_") {
        let packet = find_dump_piece(dir, 1).ok_or("missing 218 w1 packet")?;
        let hash = find_dump_piece(dir, 3).unwrap_or_default();
        let code = find_dump_piece(dir, 5).ok_or("missing 218 w5 code")?;
        let meta = find_dump_piece(dir, 7).ok_or("missing 218 w7 meta")?;
        let root_flags = std::fs::read(dir.join("rts0.bin"))
            .ok()
            .and_then(|b| crate::root::blob_flags(&b))
            .map(|(f, _)| f);
        let cs = pengvin_shader::fspx_compute_slices(&packet, &hash, &code, &meta, root_flags)
            .map_err(|e| format!("fspx_compute_slices failed: {e}"))?;
        let pso = build_compute_pso(cs, false);
        return Ok(PooledPso {
            pso: Box::new(pso),
            targets: None,
        });
    }
    if name.starts_with("2b0_") {
        return Ok(match dump_stream(dir)? {
            StreamPso::Compute(cs) => {
                let pso = build_compute_pso(cs, false);
                PooledPso {
                    pso: Box::new(pso),
                    targets: None,
                }
            }
            StreamPso::Graphics(stages, state) => {
                let targets = declared_targets(&state, stages.iter().any(|(s, ..)| *s == HwStage::Ms));
                let pso = build_graphics_pso(stages, state, false);
                PooledPso {
                    pso: Box::new(pso),
                    targets,
                }
            }
        });
    }
    let header = find_dump_piece(dir, 1).ok_or("missing 1c8 w1 header")?;
    let ps = find_dump_piece(dir, 5).zip(find_dump_piece(dir, 7));
    let vs = find_dump_piece(dir, 9).zip(find_dump_piece(dir, 11));
    let ms = find_dump_piece(dir, 13).zip(find_dump_piece(dir, 15));
    let (stages, mut state, _) = build_native_graphics_from_slices(
        &header,
        ps.as_ref().map(|(c, m)| (c.as_slice(), m.as_slice())),
        vs.as_ref().map(|(c, m)| (c.as_slice(), m.as_slice())),
        ms.as_ref().map(|(c, m)| (c.as_slice(), m.as_slice())),
    )
    .ok_or("no valid graphics stages in 1c8 dump")?;
    if let Some(block) = find_dump_piece(dir, 3) {
        state.declare_native(&block);
    }
    let targets = declared_targets(&state, stages.iter().any(|(s, ..)| *s == HwStage::Ms));
    let pso = build_graphics_pso(stages, state, false);
    Ok(PooledPso {
        pso: Box::new(pso),
        targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_heartbeat_separates_exact_and_delta_binary_hits() {
        let misses = Misses::new();
        misses.note(Made::Binary, std::time::Duration::from_micros(120));
        misses.note(Made::DeltaBinary, std::time::Duration::from_micros(340));
        misses.note(Made::Compiled, std::time::Duration::from_millis(7));

        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        assert_eq!(load(&misses.binaries), 2);
        assert_eq!(load(&misses.binary_us), 460);
        assert_eq!(load(&misses.exact_binaries), 1);
        assert_eq!(load(&misses.exact_binary_us), 120);
        assert_eq!(load(&misses.delta_binaries), 1);
        assert_eq!(load(&misses.delta_binary_us), 340);
        assert_eq!(load(&misses.count), 1);
        assert_eq!(load(&misses.ms), 7);
        assert_eq!(load(&misses.longest_ms), 7);
    }

    #[test]
    fn a_stage_the_title_shared_by_spirv_is_stored_under_its_own_key() {
        // (made, kept after the title, stored when absent, stored when present)
        let cases = [
            (Made::Compiled, true, true, true),
            (Made::DeltaBinary, true, true, false),
            (Made::Shared, true, true, false),
            (Made::Registry, false, true, false),
            (Made::Binary, false, false, false),
        ];
        for (made, kept, absent, present) in cases {
            assert_eq!(kept_after_title(made), kept, "{made:?} kept after the title");
            assert_eq!(needs_storing(made, false), absent, "{made:?} stored when absent");
            assert_eq!(needs_storing(made, true), present, "{made:?} stored when present");
        }
        let misses = Misses::new();
        misses.note(Made::Shared, std::time::Duration::from_micros(90));
        assert_eq!(misses.spirv_shared.load(Ordering::Relaxed), 1);
        assert_eq!(misses.spirv_shared_us.load(Ordering::Relaxed), 90);
        assert_eq!(misses.shared.load(Ordering::Relaxed), 0, "a SPIR-V share is not an in-memory hit of its key");
    }

    #[test]
    fn a_shipped_slope_register_becomes_the_vulkan_slope_radv_writes_back() {
        let state = |clamp: f32, scale: f32, offset: f32| native::RenderState {
            blend: [0; 8],
            color_control: 0,
            target_mask: 0,
            clip_cntl: 0,
            mode_cntl: 0,
            poly_offset: [clamp.to_bits(), scale.to_bits(), offset.to_bits()],
            depth_control: 0,
            stencil_control: 0,
            stencil_ref_mask: 0,
            stencil_ref_mask_bf: 0,
            conservative_cntl: 0x10_0000,
        };
        let shadow = FixedState::from_render_state(&state(0.003, 29.0, 0.0), 0, 0, 0);
        assert_eq!(shadow.depth_bias(), (0.0, 0.003, 1.8125));
        let decal = FixedState::from_render_state(&state(0.0, 16.0, 1.0), 0, 0, 0);
        assert_eq!(decal.depth_bias(), (1.0, 0.0, 1.0));
        // RADV writes slope_factor * 16 to the register: the console's value comes back.
        assert_eq!(shadow.depth_bias().2 * 16.0, 29.0);
    }

    #[test]
    fn a_light_proxy_header_rasterizes_conservatively() {
        let state = |conservative_cntl: u32| native::RenderState {
            blend: [0; 8],
            color_control: 0,
            target_mask: 0,
            clip_cntl: 0,
            mode_cntl: 0,
            poly_offset: [0; 3],
            depth_control: 0,
            stencil_control: 0,
            stencil_ref_mask: 0,
            stencil_ref_mask_bf: 0,
            conservative_cntl,
        };
        let proxy = FixedState::from_render_state(&state(0xe0_0441), 0, 0, 0);
        assert_eq!(u32_at(&proxy.rasterizer, 40), 1);
        let other = FixedState::from_render_state(&state(0x10_0000), 0, 0, 0);
        assert_eq!(u32_at(&other.rasterizer, 40), 0);
    }

    #[test]
    fn a_streamed_topology_type_carries_its_strip_cut_above_the_type() {
        // Two of the title's streams give 0x13 for a triangle pipeline, as the native header packs it.
        let stream: Vec<u8> = [14u32, 0x13].iter().flat_map(|w| w.to_le_bytes()).collect();
        let parsed = parse_stream(&stream, |_| None, |_| None).unwrap();
        assert_eq!(parsed.state.topology_type, 3);
        assert_eq!(parsed.state.strip_cut, 0xffff);
    }

}

#[cfg(test)]
mod asked_tests {
    use super::*;

    #[test]
    fn canonical_derived_patches_replay_single_and_chained_derivations_exactly() {
        let mut base_state = FixedState {
            bias_units: Some(1.5),
            stencil_back_masks: Some([0xaa, 0x55]),
            rtv_count: 1,
            ..FixedState::default()
        };
        base_state.rtv_formats[0] = 28;
        let base_pso = build_graphics_pso(
            vec![(
                HwStage::Ps,
                vec![0x00, 0x00, 0x81, 0xbf],
                SpirvTranslateOptions {
                    stage: HwStage::Ps,
                    ..SpirvTranslateOptions::default()
                },
            )],
            base_state.clone(),
            true,
        );

        let make_patch = |kind: u32, payload: &[u8], garbage: u8| {
            let mut p = vec![garbage; DERIVED_PATCH];
            p[..4].copy_from_slice(&kind.to_le_bytes());
            p[4..4 + payload.len()].copy_from_slice(payload);
            p
        };

        let mut depth = [0u8; 52];
        depth[0..4].copy_from_slice(&1u32.to_le_bytes());
        depth[16] = 0x0f;
        let mut blend = [0u8; 328];
        blend[4..8].copy_from_slice(&1u32.to_le_bytes());
        blend[8 + 36] = 0x7;
        let mut p1 = Vec::new();
        p1.extend_from_slice(&make_patch(0, &depth, 0xcc));
        p1.extend_from_slice(&make_patch(2, &blend, 0xdd));
        p1.extend_from_slice(&make_patch(5, &[], 0xee));

        let mid = replay_derived(&base_pso, &p1).expect("step 1 derived");
        assert_eq!(mid.derived_parts, Some((1 << 0) | (1 << 2)));
        let mid_state = &mid.graphics_template().unwrap().state;
        assert_eq!(mid_state.bias_units, Some(1.5), "unpatched part 1 preserves bias_units");
        assert_eq!(mid_state.stencil_back_masks, None, "patched part 0 clears stencil_back_masks");

        let replayed_mid = replay_derived(&base_pso, &canonical_patches(mid_state, mid.derived_parts.unwrap())).unwrap();
        assert_eq!(
            &*replayed_mid.graphics_template().unwrap().state,
            &**mid_state,
            "canonical single-step patches replay identical FixedState"
        );
        let targets = Targets {
            colors: [37, 0, 0, 0, 0, 0, 0, 0],
            count: 1,
            samples: 1,
            topology_type: 3,
            ..Targets::default()
        };
        assert_eq!(mid.variant_key(&targets), replayed_mid.variant_key(&targets));

        let mut rast = [0u8; 44];
        rast[0..4].copy_from_slice(&2u32.to_le_bytes());
        rast[4..8].copy_from_slice(&1u32.to_le_bytes());
        let mut blend2 = blend;
        blend2[8 + 36] = 0x3;
        let mut p2 = Vec::new();
        p2.extend_from_slice(&make_patch(1, &rast, 0xaa));
        p2.extend_from_slice(&make_patch(3, &0x00ff_00ffu32.to_le_bytes(), 0xbb));
        p2.extend_from_slice(&make_patch(2, &blend2, 0x99));

        let leaf = replay_derived(&mid, &p2).expect("step 2 derived");
        assert_eq!(leaf.derived_parts, Some(0x0f));
        let leaf_state = &leaf.graphics_template().unwrap().state;
        assert_eq!(leaf_state.bias_units, None, "patched part 1 clears bias_units");

        let replayed_leaf = replay_derived(&base_pso, &canonical_patches(leaf_state, leaf.derived_parts.unwrap())).unwrap();
        assert_eq!(
            &*replayed_leaf.graphics_template().unwrap().state,
            &**leaf_state,
            "canonical chained patches replay identical FixedState directly from root"
        );
        assert_eq!(leaf.variant_key(&targets), replayed_leaf.variant_key(&targets));
    }
}
