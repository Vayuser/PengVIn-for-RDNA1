use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use pengvin_probe::Mutex;

use crate::vk::host::Descriptors;
use super::object_store;
use super::pipeline::{self, CompactCompute, Targets};

const USES: &str = "first-use.bin";
const MASKED: &str = "first-use-masked.bin";
pub(crate) const ROOTS: &str = "native-roots.bin";
const ORIGINS: &str = "origins.bin";
const STAGES: &str = "native-stages.bin";
const USES_MAGIC: &[u8; 8] = b"PVUSES02";
const MASKED_MAGIC: &[u8; 8] = b"PVUSEM02";
const ROOTS_MAGIC: &[u8; 8] = b"PVROOT01";
const ORIGINS_MAGIC: &[u8; 8] = b"PVORIG01";
const STAGES_MAGIC: &[u8; 8] = b"PVSTAG01";
const PRECOMPILED: &str = "first-uses-precompiled.bin";
const PRECOMPILED_MAGIC: &[u8; 8] = b"PVPREC01";
const SHIPPED_USES: &[u8] = include_bytes!("../../../../first-uses/first-use.bin");
const SHIPPED_MASKED: &[u8] = include_bytes!("../../../../first-uses/first-use-masked.bin");
const SHIPPED_ROOTS: &[u8] = include_bytes!("../../../../first-uses/native-roots.bin");
const SHIPPED_ORIGINS: &[u8] = include_bytes!("../../../../first-uses/origins.bin");
const TARGETS: usize = 1 + 4 * 12;
const USE_RECORD: usize = 1 + 32 + 32 + TARGETS;
const ROOT_RECORD: usize = 37;
const STAGE_RECORD: usize = 32 + 16;
const ORIGIN_HEAD: usize = 32 + 1 + 4;

pub(crate) const GRAPHICS: u8 = 0;
pub(crate) const COMPUTE: u8 = 1;
pub(crate) const COUNTED: u8 = 2;
const COUNTED_GRAPHICS: u8 = 3;

pub(crate) const NATIVE: u8 = 0;
pub(crate) const STREAM: u8 = 1;
pub(crate) const DERIVED: u8 = 2;
pub(crate) const PLAIN_GRAPHICS: u8 = 3;
pub(crate) const PLAIN_COMPUTE: u8 = 4;

pub(crate) struct Use {
    pub kind: u8,
    pub key: [u8; 32],
    pub origin: Option<[u8; 32]>,
    pub targets: Targets,
}

pub(crate) struct Origin {
    id: [u8; 32],
    kind: u8,
    payload: Box<[u8]>,
    base: Option<Arc<Origin>>,
}

impl Origin {
    pub(crate) fn native(source: [u8; 32]) -> Arc<Self> {
        Arc::new(Self {
            id: source,
            kind: NATIVE,
            payload: Box::default(),
            base: None,
        })
    }

    pub(crate) fn recorded(kind: u8, payload: Vec<u8>) -> Arc<Self> {
        let id = origin_id(kind, &payload);
        let known = JOURNAL
            .get()
            .is_some_and(|j| j.lock().unwrap_or_else(|e| e.into_inner()).origins.contains(&id));
        Arc::new(Self {
            id,
            kind,
            payload: if known { Box::default() } else { payload.into() },
            base: None,
        })
    }

    pub(crate) fn derived(base: &Arc<Origin>, patches: &[u8]) -> Arc<Self> {
        let mut payload = Vec::with_capacity(32 + patches.len());
        payload.extend_from_slice(&base.id);
        payload.extend_from_slice(patches);
        Arc::new(Self {
            id: origin_id(DERIVED, &payload),
            kind: DERIVED,
            payload: payload.into(),
            base: Some(Arc::clone(base)),
        })
    }

    pub(crate) fn id(&self) -> [u8; 32] {
        self.id
    }
}

fn origin_id(kind: u8, payload: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"pipeline origin");
    h.update(&[kind]);
    h.update(payload);
    *h.finalize().as_bytes()
}

pub(crate) enum Pending {
    Graphics(Box<pipeline::FirstGraphics>, Option<Arc<Origin>>),
    Compute(Arc<CompactCompute>, bool, Option<Arc<Origin>>),
    Root([u8; 32], Option<u32>, Option<[u8; 16]>),
}

struct Journal {
    uses: HashMap<[u8; 32], bool>,
    earlier: HashSet<[u8; 32]>,
    roots: HashMap<[u8; 32], Option<u32>>,
    origins: HashSet<[u8; 32]>,
    stages: HashSet<[u8; 32]>,
    uses_ok: bool,
    masked_ok: bool,
    roots_ok: bool,
    origins_ok: bool,
    stages_ok: bool,
}

static JOURNAL: OnceLock<Mutex<Journal>> = OnceLock::new();
static PENDING: Mutex<(Vec<Pending>, bool)> = Mutex::new((Vec::new(), false));

#[derive(Default, PartialEq)]
pub(crate) struct UsesSnapshot {
    plain: Option<Vec<u8>>,
    masked: Option<Vec<u8>>,
}

fn fixed(size: usize) -> impl Fn(&[u8]) -> usize {
    move |body| body.len() / size * size
}

fn origins_whole(body: &[u8]) -> usize {
    let mut at = 0;
    while let Some(head) = body.get(at..at + ORIGIN_HEAD) {
        let len = u32::from_le_bytes(head[33..37].try_into().unwrap()) as usize;
        if body.len() - at - ORIGIN_HEAD < len {
            break;
        }
        at += ORIGIN_HEAD + len;
    }
    at
}

/// The sibling lock file serializes the journal's initialization, repair, appends and
/// rewrites across processes. It is never renamed, unlike the journal files.
const LOCK: &str = "first-use.lock";

fn locked<T>(dir: &std::path::Path, f: impl FnOnce() -> T) -> std::io::Result<T> {
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(LOCK))?;
    lock.lock()?;
    Ok(f())
}

fn records(name: &str, magic: &[u8; 8], whole: impl Fn(&[u8]) -> usize) -> (Vec<u8>, bool) {
    records_in(&super::object_store::shaders_dir(), name, magic, whole)
}

pub(super) fn records_in(
    dir: &Path,
    name: &str,
    magic: &[u8; 8],
    whole: impl Fn(&[u8]) -> usize,
) -> (Vec<u8>, bool) {
    let path = dir.join(name);
    locked(dir, || from_open(&path, magic, whole, File::open(&path))).unwrap_or_default()
}

fn from_open(
    path: &Path,
    magic: &[u8; 8],
    whole: impl Fn(&[u8]) -> usize,
    opened: std::io::Result<File>,
) -> (Vec<u8>, bool) {
    let file = match opened {
        // Only create on NotFound; recreating on other open errors (e.g. EACCES) would truncate an existing journal.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return (Vec::new(), false),
        Ok(file) => Some(file),
    };
    open_journal(path, magic, whole, file)
}

fn open_journal(
    path: &std::path::Path,
    magic: &[u8; 8],
    whole: impl Fn(&[u8]) -> usize,
    mut file: Option<impl Read>,
) -> (Vec<u8>, bool) {
    let mut data = Vec::new();
    if let Some(mut f) = file.take() {
        // std retains partial bytes on read error; falling through would `set_len`-truncate a good journal.
        if f.read_to_end(&mut data).is_err() {
            return (Vec::new(), false);
        }
    }
    let ok = (|| {
        if data.starts_with(magic) {
            let end = magic.len() + whole(&data[magic.len()..]);
            data.truncate(end);
            let f = std::fs::OpenOptions::new().write(true).open(path).ok()?;
            f.set_len(end as u64).ok()
        } else {
            data.clear();
            let mut f = File::create(path).ok()?;
            f.write_all(magic).ok()
        }
    })()
    .is_some();
    if data.len() >= magic.len() {
        data.drain(..magic.len());
    } else {
        data.clear();
    }
    (data, ok)
}

fn append_batches(batches: &[(&str, &[u8])]) {
    append_batches_in(&super::object_store::shaders_dir(), batches);
}

pub(super) fn append_fixed(dir: &Path, name: &str, magic: &[u8; 8], stride: usize, bytes: &[u8]) -> bool {
    locked(dir, || {
        let mut file = std::fs::OpenOptions::new().read(true).append(true).open(dir.join(name)).ok()?;
        let mut header = [0; 8];
        file.read_exact(&mut header).ok()?;
        if &header != magic {
            return None;
        }
        let len = file.metadata().ok()?.len();
        let partial = len.checked_sub(header.len() as u64)? % stride as u64;
        let end = len - partial;
        if partial != 0 {
            file.set_len(end).ok()?;
        }
        if file.write_all(bytes).is_err() {
            let _ = file.set_len(end);
            return None;
        }
        Some(())
    }).ok().flatten().is_some()
}

fn append_batches_in(dir: &Path, batches: &[(&str, &[u8])]) {
    let _ = locked(dir, || {
        for (name, out) in batches {
            if out.is_empty() {
                continue;
            }
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .append(true)
                .open(dir.join(name))
            {
                let _ = f.write_all(out);
            }
        }
    });
}

fn read_only(name: &str, magic: &[u8; 8]) -> Vec<u8> {
    let data = std::fs::read(super::object_store::shaders_dir().join(name)).unwrap_or_default();
    if data.starts_with(magic) {
        data[magic.len()..].to_vec()
    } else {
        Vec::new()
    }
}

fn key(bytes: &[u8]) -> [u8; 32] {
    bytes[..32].try_into().unwrap()
}

fn word(bytes: &[u8], k: usize) -> u32 {
    u32::from_le_bytes(bytes[4 * k..4 * k + 4].try_into().unwrap())
}

/// The topology word of a use drawn through our rect stage, as journals have held it since `U80j`.
const RECT_RECORD: u32 = 5;

fn targets_bytes(t: &Targets) -> [u8; TARGETS] {
    let mut out = [0u8; TARGETS];
    out[0] = t.count;
    let rest = [t.depth, t.stencil, t.samples, if t.rect { RECT_RECORD } else { t.topology_type }];
    for (k, w) in t.colors.iter().chain(&rest).enumerate() {
        out[1 + 4 * k..5 + 4 * k].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn targets_from(bytes: &[u8]) -> Option<Targets> {
    let w = &bytes[1..];
    let colors: [u32; 8] = std::array::from_fn(|k| word(w, k));
    (usize::from(bytes[0]) <= colors.len()).then(|| Targets {
        colors,
        count: bytes[0],
        mesh_statistics: false,
        mesh_rows: false,
        depth: word(w, 8),
        stencil: word(w, 9),
        samples: word(w, 10),
        topology_type: match word(w, 11) {
            RECT_RECORD => super::backend::topology_type(super::backend::VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST),
            topology_type => topology_type,
        },
        rect: word(w, 11) == RECT_RECORD,
        masked: false,
    })
}

fn parse_use(r: &[u8], masked: bool) -> Option<Use> {
    let origin = key(&r[33..65]);
    Some(Use {
        kind: if r[0] == COUNTED_GRAPHICS { GRAPHICS } else { r[0] },
        key: key(&r[1..33]),
        origin: (origin != [0; 32]).then_some(origin),
        targets: Targets {
            masked,
            mesh_statistics: r[0] == COUNTED_GRAPHICS,
            ..targets_from(&r[65..USE_RECORD])?
        },
    })
}

fn parse_uses<'a>(name: &'static str, body: &'a [u8]) -> impl Iterator<Item = Use> + 'a {
    let masked = name == MASKED;
    let records = body.as_chunks::<USE_RECORD>().0.iter();
    let unread = records.clone().filter(|r| parse_use(*r, masked).is_none()).count();
    if unread != 0 {
        tracing::warn!(
            unread,
            of = records.len(),
            "{name} holds records that name more colour targets than a pipeline has: left out"
        );
    }
    records.filter_map(move |r| parse_use(r, masked))
}

fn use_bytes(out: &mut Vec<u8>, kind: u8, key: &[u8; 32], origin: Option<[u8; 32]>, targets: &Targets) {
    out.push(if targets.mesh_statistics { COUNTED_GRAPHICS } else { kind });
    out.extend_from_slice(key);
    out.extend_from_slice(&origin.unwrap_or([0; 32]));
    out.extend_from_slice(&targets_bytes(targets));
}

fn parse_root(r: &[u8]) -> ([u8; 32], Option<u32>) {
    let flags = u32::from_le_bytes(r[33..37].try_into().unwrap());
    (key(&r[..32]), (r[32] != 0).then_some(flags))
}

fn stage_bytes(out: &mut Vec<u8>, source: &[u8; 32], stage: &[u8; 16]) {
    out.extend_from_slice(source);
    out.extend_from_slice(stage);
}

fn parse_origins(body: &[u8]) -> impl Iterator<Item = ([u8; 32], u8, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let head = body.get(at..at + ORIGIN_HEAD)?;
        let len = u32::from_le_bytes(head[33..37].try_into().unwrap()) as usize;
        let payload = body.get(at + ORIGIN_HEAD..at + ORIGIN_HEAD + len)?;
        at += ORIGIN_HEAD + len;
        Some((key(head), head[32], payload))
    })
}

fn journal() -> &'static Mutex<Journal> {
    JOURNAL.get_or_init(|| {
        let mut known = HashMap::new();
        let (uses, uses_ok) = records(USES, USES_MAGIC, fixed(USE_RECORD));
        for u in parse_uses(USES, &uses) {
            *known.entry(u.key).or_insert(false) |= u.origin.is_some();
        }
        drop(uses);
        let (masked, masked_ok) = records(MASKED, MASKED_MAGIC, fixed(USE_RECORD));
        for u in parse_uses(MASKED, &masked) {
            *known.entry(u.key).or_insert(false) |= u.origin.is_some();
        }
        drop(masked);
        let (roots_raw, roots_ok) = records(ROOTS, ROOTS_MAGIC, fixed(ROOT_RECORD));
        let roots = roots_raw.as_chunks::<ROOT_RECORD>().0.iter().map(|r| parse_root(r)).collect();
        drop(roots_raw);
        let (origins_raw, origins_ok) = records(ORIGINS, ORIGINS_MAGIC, origins_whole);
        let origins = parse_origins(&origins_raw).map(|(id, _, _)| id).collect();
        drop(origins_raw);
        let (stages_raw, stages_ok) = records(STAGES, STAGES_MAGIC, fixed(STAGE_RECORD));
        let stages = stages_raw.as_chunks::<STAGE_RECORD>().0.iter().map(|r| key(r)).collect();
        drop(stages_raw);
        Mutex::new(Journal {
            earlier: known.keys().copied().collect(),
            uses: known,
            roots,
            origins,
            stages,
            uses_ok,
            masked_ok,
            roots_ok,
            origins_ok,
            stages_ok,
        })
    })
}

pub(crate) fn used_before(key: &[u8; 32]) -> bool {
    journal().lock().unwrap_or_else(|e| e.into_inner()).earlier.contains(key)
}

pub(crate) fn note(item: Pending) {
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    p.0.push(item);
    if !p.1 {
        p.1 = true;
        drop(p);
        super::compiler::submit_urgent(flush);
    }
}

fn chain(j: &mut Journal, origin: &Arc<Origin>, out: &mut Vec<u8>) {
    if origin.kind == NATIVE || j.origins.contains(&origin.id) {
        return;
    }
    if let Some(base) = &origin.base {
        chain(j, base, out);
    }
    j.origins.insert(origin.id);
    out.extend_from_slice(&origin.id);
    out.push(origin.kind);
    out.extend_from_slice(&(origin.payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&origin.payload);
}

fn flush() {
    let pending = {
        let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        p.1 = false;
        std::mem::take(&mut p.0)
    };
    let mut uses = Vec::new();
    let mut roots = Vec::new();
    for item in pending {
        match item {
            Pending::Graphics(first, origin) => {
                let key = first.key;
                let targets = first.targets();
                uses.push((GRAPHICS, key, origin, targets, Some(first)));
            }
            Pending::Compute(program, counted, origin) => uses.push((
                if counted { COUNTED } else { COMPUTE },
                pipeline::compact_compute_key(&program, counted),
                origin,
                Targets::default(),
                None,
            )),
            Pending::Root(source, flags, stage) => roots.push((source, flags, stage)),
        }
    }
    let mut j = journal().lock().unwrap_or_else(|e| e.into_inner());
    let mut used = Vec::new();
    let mut masked = Vec::new();
    let mut origins = Vec::new();
    for (kind, key, origin, targets, first) in uses {
        let had = j.uses.get(&key).copied();
        if had == Some(true) || had.is_some() && origin.is_none() {
            continue;
        }
        let origin = match (origin, first.and_then(|f| f.derived_patches())) {
            (Some(base), Some(patches)) => Some(Origin::derived(&base, &patches)),
            (origin, _) => origin,
        };
        j.uses.insert(key, origin.is_some());
        if let Some(origin) = &origin {
            chain(&mut j, origin, &mut origins);
        }
        let out = if targets.masked { &mut masked } else { &mut used };
        use_bytes(out, kind, &key, origin.map(|o| o.id), &targets);
    }
    let mut out = Vec::new();
    let mut stages = Vec::new();
    for (source, flags, stage) in roots {
        if let Some(stage) = stage
            && j.stages.insert(source)
        {
            stage_bytes(&mut stages, &source, &stage);
        }
        if j.roots.insert(source, flags) != Some(flags) {
            out.extend_from_slice(&source);
            out.push(u8::from(flags.is_some()));
            out.extend_from_slice(&flags.unwrap_or(0).to_le_bytes());
        }
    }
    let batches = [
        (ORIGINS, if j.origins_ok { origins } else { Vec::new() }),
        (USES, if j.uses_ok { used } else { Vec::new() }),
        (MASKED, if j.masked_ok { masked } else { Vec::new() }),
        (ROOTS, if j.roots_ok { out } else { Vec::new() }),
        (STAGES, if j.stages_ok { stages } else { Vec::new() }),
    ];
    drop(j);
    let batches: Vec<(&str, &[u8])> = batches
        .iter()
        .map(|(name, bytes)| (*name, bytes.as_slice()))
        .collect();
    append_batches(&batches);
    pipeline::flush_outputs();
}

fn raw_uses(dir: &std::path::Path) -> UsesSnapshot {
    let read = |name| match std::fs::read(dir.join(name)) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    };
    UsesSnapshot { plain: read(USES), masked: read(MASKED) }
}

fn use_body<'a>(data: &'a [u8], magic: &[u8; 8]) -> &'a [u8] {
    data.strip_prefix(magic).unwrap_or_default()
}

pub(crate) fn uses() -> (Vec<Use>, usize, UsesSnapshot) {
    uses_in(&super::object_store::shaders_dir(), [SHIPPED_USES, SHIPPED_MASKED])
}

fn uses_in(dir: &Path, [shipped_plain, shipped_masked]: [&[u8]; 2]) -> (Vec<Use>, usize, UsesSnapshot) {
    let snapshot = locked(dir, || raw_uses(dir)).unwrap_or_default();
    let body = use_body(snapshot.plain.as_deref().unwrap_or_default(), USES_MAGIC);
    let masked = use_body(snapshot.masked.as_deref().unwrap_or_default(), MASKED_MAGIC);
    let mut read = 0;
    let mut out: Vec<Use> = Vec::new();
    let mut at: HashMap<[u8; 32], usize> = HashMap::new();
    for u in parse_uses(USES, body).chain(parse_uses(MASKED, masked)) {
        read += 1;
        match at.get(&u.key) {
            Some(&i) => out[i].origin = out[i].origin.or(u.origin),
            None => {
                at.insert(u.key, out.len());
                out.push(u);
            }
        }
    }
    let shipped = parse_uses(USES, use_body(shipped_plain, USES_MAGIC))
        .chain(parse_uses(MASKED, use_body(shipped_masked, MASKED_MAGIC)));
    for u in shipped {
        match at.get(&u.key) {
            Some(&i) => out[i].origin = out[i].origin.or(u.origin),
            None => {
                at.insert(u.key, out.len());
                out.push(u);
            }
        }
    }
    (
        out,
        (body.len() + masked.len()) / USE_RECORD - read,
        snapshot,
    )
}

fn replace(dir: &std::path::Path, name: &str, out: &[u8]) -> std::io::Result<()> {
    let path = dir.join(name);
    if std::fs::read(&path).is_ok_and(|was| was == out) {
        return Ok(());
    }
    let fresh = dir.join(format!("{name}.new"));
    std::fs::write(&fresh, out)?;
    std::fs::rename(&fresh, &path)
}

pub(crate) fn rewrite_uses(
    cache: &Path,
    uses: &[Use],
    snapshot: &UsesSnapshot,
    seed: &[u8; 32],
    descriptors: Option<Descriptors>,
) -> std::io::Result<bool> {
    let dir = &object_store::shaders_in(cache);
    if JOURNAL.get().is_some() {
        return Err(std::io::Error::other("this process appends to the journal"));
    }
    if snapshot.plain.is_none() || snapshot.masked.is_none() {
        return Ok(false);
    }
    let mut out = Vec::with_capacity(USES_MAGIC.len() + uses.len() * USE_RECORD);
    out.extend_from_slice(USES_MAGIC);
    let mut masked = MASKED_MAGIC.to_vec();
    for u in uses {
        let out = if u.targets.masked { &mut masked } else { &mut out };
        use_bytes(out, u.kind, &u.key, u.origin, &u.targets);
    }
    locked(dir, || {
        let current = raw_uses(dir);
        if &current != snapshot {
            return Ok(false);
        }
        replace(dir, USES, &out)?;
        if masked.len() > MASKED_MAGIC.len() || dir.join(MASKED).exists() {
            replace(dir, MASKED, &masked)?;
        }
        keep_stamp(cache, USES_STAMP, &uses_stamp_in(dir, seed)?, descriptors)?;
        Ok(true)
    })?
}

pub(crate) fn new_since_last_precompile(built: &[[u8; 32]]) -> std::io::Result<Option<usize>> {
    let dir = super::object_store::shaders_dir();
    locked(&dir, || {
        let before = match std::fs::read(dir.join(PRECOMPILED)) {
            Ok(data) => Some(data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let (new, out) = against_precompiled(before.as_deref(), built);
        replace(&dir, PRECOMPILED, &out)?;
        Ok(new)
    })?
}

fn against_precompiled(before: Option<&[u8]>, built: &[[u8; 32]]) -> (Option<usize>, Vec<u8>) {
    let listed: Option<HashSet<[u8; 32]>> = before
        .and_then(|data| data.strip_prefix(PRECOMPILED_MAGIC.as_slice()))
        .map(|body| body.as_chunks::<32>().0.iter().copied().collect());
    let new = listed.map(|listed| built.iter().filter(|k| !listed.contains(*k)).count());
    let mut out = PRECOMPILED_MAGIC.to_vec();
    for k in built {
        out.extend_from_slice(k);
    }
    (new, out)
}

const USES_STAMP: &str = "first-uses.stamp";

fn uses_stamp_in(dir: &Path, seed: &[u8; 32]) -> std::io::Result<[u8; 32]> {
    let mut h = blake3::Hasher::new();
    h.update(seed);
    for (name, magic) in [(USES, USES_MAGIC), (MASKED, MASKED_MAGIC)] {
        let data = match std::fs::read(dir.join(name)) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        match data.strip_prefix(magic.as_slice()) {
            Some(body) => {
                let whole = &body[..fixed(USE_RECORD)(body)];
                if !whole.is_empty() {
                    h.update(name.as_bytes());
                    h.update(&(whole.len() as u64).to_le_bytes());
                    h.update(whole);
                }
            }
            None if data.is_empty() => {}
            None => {
                h.update(b"unknown ");
                h.update(name.as_bytes());
                h.update(&(data.len() as u64).to_le_bytes());
                h.update(&data);
            }
        }
    }
    Ok(*h.finalize().as_bytes())
}

pub(crate) fn unchanged_in(cache: &Path, seed: &[u8; 32]) -> bool {
    let dir = &object_store::shaders_in(cache);
    locked(dir, || {
        uses_stamp_in(dir, seed).is_ok_and(|stamp| stamp_matches(cache, USES_STAMP, &stamp))
    })
    .unwrap_or(false)
}

pub(super) fn stamp_matches(cache: &Path, name: &str, stamp: &[u8; 32]) -> bool {
    let Ok(data) = std::fs::read(object_store::objects_in(cache).join(name)) else { return false };
    match data.strip_prefix(stamp) {
        Some([0]) => true,
        Some([1]) => super::descriptors::indexed::literals_intact(&object_store::shaders_in(cache)),
        _ => false,
    }
}

pub(super) fn keep_stamp(
    cache: &Path,
    name: &str,
    stamp: &[u8; 32],
    descriptors: Option<Descriptors>,
) -> std::io::Result<()> {
    let Some(mode) = descriptors else { return Ok(()) };
    let mut data = stamp.to_vec();
    data.push(u8::from(mode == Descriptors::Indexed));
    replace(&object_store::objects_in(cache), name, &data)
}

// Console 16-bit depth+stencil (DXGI 118..=120) maps to D16_UNORM_S8_UINT where supported and falls back
// otherwise; reverse mapping is ambiguous with true 32-bit targets, so shipped journals record where D16_S8 exists.
pub(crate) fn host_targets(mut targets: Targets, support: crate::vk::image::FormatSupport) -> Targets {
    const D16_S8: u32 = 118;
    let recorded = crate::vk::ffi::VK_FORMAT_D16_UNORM_S8_UINT as u32;
    let here = crate::vk::image::dxgi_to_vk_format_for(D16_S8, support).map_or(recorded, |f| f as u32);
    for format in [&mut targets.depth, &mut targets.stencil] {
        if *format == recorded {
            *format = here;
        }
    }
    targets
}

#[allow(clippy::type_complexity)]
pub(crate) fn journals_in(
    dir: &Path,
) -> (Vec<Use>, HashMap<[u8; 32], Option<u32>>, HashMap<[u8; 32], (u8, usize, Option<[u8; 32]>)>) {
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap_or_default();
    let (plain, masked, roots, origins) = (read(USES), read(MASKED), read(ROOTS), read(ORIGINS));
    let uses = parse_uses(USES, use_body(&plain, USES_MAGIC))
        .chain(parse_uses(MASKED, use_body(&masked, MASKED_MAGIC)))
        .collect();
    let roots = use_body(&roots, ROOTS_MAGIC).as_chunks::<ROOT_RECORD>().0.iter().map(|r| parse_root(r)).collect();
    let origins = parse_origins(use_body(&origins, ORIGINS_MAGIC))
        .map(|(id, kind, payload)| {
            let base = (kind == DERIVED).then(|| payload.get(..32).map(key)).flatten();
            (id, (kind, payload.len(), base))
        })
        .collect();
    (uses, roots, origins)
}

pub(crate) fn native_stages(dir: &Path) -> HashMap<[u8; 32], [u8; 16]> {
    let data = std::fs::read(dir.join(STAGES)).unwrap_or_default();
    use_body(&data, STAGES_MAGIC)
        .as_chunks::<STAGE_RECORD>()
        .0
        .iter()
        .map(|r| (key(r), r[32..].try_into().unwrap()))
        .collect()
}

pub(crate) fn journal_faults(dir: &Path, read_uses: usize) -> Vec<String> {
    let mut faults = Vec::new();
    let (mut use_files, mut whole) = (0, 0);
    let files = [
        (USES, USES_MAGIC),
        (MASKED, MASKED_MAGIC),
        (ORIGINS, ORIGINS_MAGIC),
        (ROOTS, ROOTS_MAGIC),
        (STAGES, STAGES_MAGIC),
    ];
    for (name, magic) in files {
        let data = match std::fs::read(dir.join(name)) {
            Ok(data) if data.is_empty() => continue,
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                faults.push(format!("{name}: {e}"));
                continue;
            }
        };
        use_files += usize::from(name == USES || name == MASKED);
        let Some(body) = data.strip_prefix(magic) else {
            faults.push(format!("{name}: does not start with its magic"));
            continue;
        };
        if name == ORIGINS {
            let read: usize = parse_origins(body).map(|(_, _, payload)| ORIGIN_HEAD + payload.len()).sum();
            if read != body.len() {
                faults.push(format!("{name}: {} bytes after the last whole record", body.len() - read));
            }
            continue;
        }
        let size = match name {
            ROOTS => ROOT_RECORD,
            STAGES => STAGE_RECORD,
            _ => USE_RECORD,
        };
        if body.len() % size != 0 {
            faults.push(format!("{name}: {} bytes after the last whole record", body.len() % size));
        }
        if size != USE_RECORD {
            continue;
        }
        let left_out = body.as_chunks::<USE_RECORD>().0.iter().filter(|r| parse_use(*r, name == MASKED).is_none()).count();
        if left_out != 0 {
            faults.push(format!("{name}: {left_out} records the reader leaves out"));
        }
        whole += body.len() / USE_RECORD - left_out;
    }
    if use_files == 0 {
        faults.push(format!("no {USES} or {MASKED} in {}", dir.display()));
    } else if whole != read_uses {
        faults.push(format!("{whole} whole use records now, {read_uses} when the uses were read: written to meanwhile"));
    }
    faults
}

pub(crate) fn origin_records(dir: &Path) -> HashMap<[u8; 32], (u8, Vec<u8>)> {
    let data = std::fs::read(dir.join(ORIGINS)).unwrap_or_default();
    parse_origins(use_body(&data, ORIGINS_MAGIC)).map(|(id, kind, payload)| (id, (kind, payload.to_vec()))).collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MergeCount {
    pub uses: usize,
    pub kept: usize,
    pub same: usize,
    pub title_code: usize,
    pub unresolved: usize,
    pub origins_added: usize,
    pub roots_added: usize,
}

enum Resolved {
    Archive,
    Derived(Vec<[u8; 32]>),
    TitleCode,
    Unresolved,
}

fn resolve(
    origin: Option<[u8; 32]>,
    graphics: &HashSet<[u8; 32]>,
    compute: &HashSet<[u8; 32]>,
    roots: &HashMap<[u8; 32], Option<u32>>,
    origins: &HashMap<[u8; 32], (u8, &[u8])>,
) -> Resolved {
    let Some(o) = origin else { return Resolved::Unresolved };
    if compute.contains(&o) {
        return if roots.contains_key(&o) { Resolved::Archive } else { Resolved::Unresolved };
    }
    if graphics.contains(&o) {
        return Resolved::Archive;
    }
    let mut chain = Vec::new();
    let mut at = o;
    for _ in 0..64 {
        match origins.get(&at) {
            Some(&(DERIVED, payload)) if payload.len() >= 32 => {
                chain.push(at);
                at = key(payload);
                if graphics.contains(&at) {
                    chain.reverse();
                    return Resolved::Derived(chain);
                }
            }
            Some(&(STREAM | PLAIN_GRAPHICS | PLAIN_COMPUTE, _)) => return Resolved::TitleCode,
            _ => return Resolved::Unresolved,
        }
    }
    Resolved::Unresolved
}

pub(crate) fn merge_journals(
    inputs: &[&Path],
    graphics: &HashSet<[u8; 32]>,
    compute: &HashSet<[u8; 32]>,
    out: &Path,
) -> Result<Vec<MergeCount>, String> {
    let read = |dir: &Path, name: &str| match std::fs::read(dir.join(name)) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {e}", dir.join(name).display())),
    };
    let mut files = Vec::with_capacity(inputs.len());
    for dir in inputs {
        let plain = read(dir, USES)?;
        if !plain.starts_with(USES_MAGIC) {
            return Err(format!("{}: no {USES} with its magic", dir.display()));
        }
        files.push([plain, read(dir, MASKED)?, read(dir, ROOTS)?, read(dir, ORIGINS)?, read(dir, STAGES)?]);
    }

    let d16_s8 = crate::vk::ffi::VK_FORMAT_D16_UNORM_S8_UINT as u32;
    let mut roots: HashMap<[u8; 32], Option<u32>> = HashMap::new();
    let mut root_order = Vec::new();
    let mut roots_added = vec![0; inputs.len()];
    for (i, [plain, masked, root_bytes, _, _]) in files.iter().enumerate() {
        let graphics_uses = parse_uses(USES, use_body(plain, USES_MAGIC))
            .chain(parse_uses(MASKED, use_body(masked, MASKED_MAGIC)))
            .filter(|u| u.kind == GRAPHICS)
            .map(|u| u.targets.depth)
            .collect::<Vec<_>>();
        if !graphics_uses.is_empty() && !graphics_uses.contains(&d16_s8) {
            return Err(format!(
                "{}: no graphics use names D16_UNORM_S8_UINT ({d16_s8}): recorded where the format does not exist, not a journal to merge",
                inputs[i].display()
            ));
        }
        for (source, flags) in use_body(root_bytes, ROOTS_MAGIC).as_chunks::<ROOT_RECORD>().0.iter().map(|r| parse_root(r)) {
            match roots.get(&source) {
                Some(&had) if had != flags => {
                    return Err(format!(
                        "{}: root of source {} is {flags:?}, an earlier input has {had:?}",
                        inputs[i].display(),
                        hex(&source)
                    ));
                }
                Some(_) => {}
                None => {
                    roots.insert(source, flags);
                    root_order.push(source);
                    roots_added[i] += 1;
                }
            }
        }
    }

    let mut stages: HashMap<[u8; 32], &[u8]> = HashMap::new();
    let mut stages_bytes = STAGES_MAGIC.to_vec();
    for (i, [.., stage_bytes]) in files.iter().enumerate() {
        for record in use_body(stage_bytes, STAGES_MAGIC).as_chunks::<STAGE_RECORD>().0 {
            let (source, shader) = (key(record), &record[32..]);
            match stages.insert(source, shader) {
                Some(had) if had != shader => {
                    return Err(format!(
                        "{}: shader of source {} is {}, an earlier input has {}",
                        inputs[i].display(),
                        hex(&source),
                        hex(shader),
                        hex(had)
                    ));
                }
                Some(_) => {}
                None => stages_bytes.extend_from_slice(record),
            }
        }
    }

    let mut seen = HashSet::new();
    let mut origin_out: HashMap<[u8; 32], (u8, Vec<u8>)> = HashMap::new();
    let (mut plain_out, mut masked_out, mut origins_bytes) =
        (USES_MAGIC.to_vec(), MASKED_MAGIC.to_vec(), ORIGINS_MAGIC.to_vec());
    let mut counts = Vec::with_capacity(inputs.len());
    for (i, [plain, masked, _, origin_bytes, _]) in files.iter().enumerate() {
        let origins: HashMap<[u8; 32], (u8, &[u8])> = parse_origins(use_body(origin_bytes, ORIGINS_MAGIC))
            .map(|(id, kind, payload)| (id, (kind, payload)))
            .collect();
        let mut c = MergeCount { roots_added: roots_added[i], ..MergeCount::default() };
        let uses = parse_uses(USES, use_body(plain, USES_MAGIC)).chain(parse_uses(MASKED, use_body(masked, MASKED_MAGIC)));
        for u in uses {
            c.uses += 1;
            let chain = match resolve(u.origin, graphics, compute, &roots, &origins) {
                Resolved::Archive => Vec::new(),
                Resolved::Derived(chain) => chain,
                Resolved::TitleCode => {
                    c.title_code += 1;
                    continue;
                }
                Resolved::Unresolved => {
                    c.unresolved += 1;
                    continue;
                }
            };
            let mut records = Vec::with_capacity(chain.len());
            let mut base: Option<[u8; 32]> = None;
            for id in &chain {
                let (kind, payload) = origins[id];
                let mut payload = payload.to_vec();
                if let Some(b) = base {
                    payload[..32].copy_from_slice(&b);
                }
                pipeline::clear_patch_pads(&mut payload[32..]);
                let id = origin_id(kind, &payload);
                base = Some(id);
                records.push((id, kind, payload));
            }
            let origin = base.unwrap_or_else(|| u.origin.expect("a resolved use has an origin"));
            if !seen.insert((u.kind, origin, u.targets)) {
                c.same += 1;
                continue;
            }
            for (id, kind, payload) in records {
                let payload = payload.as_slice();
                match origin_out.get(&id) {
                    Some((k, p)) if (*k, p.as_slice()) != (kind, payload) => {
                        return Err(format!(
                            "{}: origin {} differs from an earlier input's record of it",
                            inputs[i].display(),
                            hex(&id)
                        ));
                    }
                    Some(_) => {}
                    None => {
                        origins_bytes.extend_from_slice(&id);
                        origins_bytes.push(kind);
                        origins_bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                        origins_bytes.extend_from_slice(payload);
                        origin_out.insert(id, (kind, payload.to_vec()));
                        c.origins_added += 1;
                    }
                }
            }
            let file = if u.targets.masked { &mut masked_out } else { &mut plain_out };
            use_bytes(file, u.kind, &u.key, Some(origin), &u.targets);
            c.kept += 1;
        }
        counts.push(c);
    }

    let mut roots_bytes = ROOTS_MAGIC.to_vec();
    for source in root_order {
        let flags = roots[&source];
        roots_bytes.extend_from_slice(&source);
        roots_bytes.push(u8::from(flags.is_some()));
        roots_bytes.extend_from_slice(&flags.unwrap_or(0).to_le_bytes());
    }
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    if stages.is_empty() {
        match std::fs::remove_file(out.join(STAGES)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", out.join(STAGES).display()));
            }
            _ => {}
        }
    } else {
        replace(out, STAGES, &stages_bytes).map_err(|e| format!("{}: {e}", out.join(STAGES).display()))?;
    }
    for (name, bytes) in [(ORIGINS, &origins_bytes), (ROOTS, &roots_bytes), (MASKED, &masked_out), (USES, &plain_out)] {
        replace(out, name, bytes).map_err(|e| format!("{}: {e}", out.join(name).display()))?;
    }
    Ok(counts)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn roots() -> HashMap<[u8; 32], Option<u32>> {
    let kept = read_only(ROOTS, ROOTS_MAGIC);
    let shipped = use_body(SHIPPED_ROOTS, ROOTS_MAGIC).as_chunks::<ROOT_RECORD>().0.iter().map(|r| parse_root(r));
    shipped.chain(kept.as_chunks::<ROOT_RECORD>().0.iter().map(|r| parse_root(r))).collect()
}

pub(crate) fn origins() -> HashMap<[u8; 32], (u8, Vec<u8>)> {
    let kept = read_only(ORIGINS, ORIGINS_MAGIC);
    let shipped = parse_origins(use_body(SHIPPED_ORIGINS, ORIGINS_MAGIC));
    shipped
        .chain(parse_origins(&kept))
        .map(|(id, kind, payload)| (id, (kind, payload.to_vec())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12x::precompile;

    #[test]
    fn precompile_skips_only_while_the_store_will_survive_opening() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path();
        let dir = object_store::shaders_in(cache);
        let objects = object_store::objects_in(cache);
        let literals = dir.join("literal-samplers.bin");
        let seed = *blake3::hash(b"pass").as_bytes();
        let check = |first, all| {
            let left = precompile::left(cache, precompile::Inputs::new("pass", None));
            assert_eq!((left.first_uses, left.all), (first, all));
        };
        let finish = |descriptors, all| {
            std::fs::create_dir_all(&objects).unwrap();
            assert!(rewrite_uses(cache, &[], &raw_uses(&dir), &seed, descriptors).unwrap());
            if all {
                keep_stamp(cache, precompile::COMPLETE, &seed, descriptors).unwrap();
            }
        };

        finish(Some(Descriptors::Native), true);
        check(false, false);
        std::fs::write(&literals, b"VLITSMP3").unwrap();
        finish(Some(Descriptors::Indexed), true);
        let mut data = b"VLITSMP3".to_vec();
        data.extend([0; 17]);
        std::fs::write(&literals, &data).unwrap();
        check(false, false);
        data[24] = 2;
        for damaged in [&data[..], &data[..24], b"bad magic"] {
            std::fs::write(&literals, damaged).unwrap();
            check(true, true);
        }
        std::fs::remove_file(&literals).unwrap();
        check(true, true);
        std::fs::write(&literals, b"VLITSMP3").unwrap();
        std::fs::remove_dir_all(&objects).unwrap();
        check(true, true);
        finish(None, true);
        check(true, true);
        finish(Some(Descriptors::Indexed), false);
        check(false, true);
    }
}
