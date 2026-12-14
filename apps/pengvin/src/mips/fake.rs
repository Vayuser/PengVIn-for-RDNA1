use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pengvin_game::hooks::{
    CallSite, Function, Mips, MipsCalls, MipsGlobals, ViewFill, ViewLayout, ViewTexture,
};
use pengvin_gpu::streamed::{
    Content, HANDLE, Kind, Loaded, Note, Plain, PlainLayout, Range, ReadError,
};

use super::{At, Layer, State};

type Answer = Box<dyn FnMut(&[u64]) -> u64>;

thread_local! {
    static CALLS: RefCell<Vec<(&'static str, Vec<u64>)>> = const { RefCell::new(Vec::new()) };
    static ANSWERS: RefCell<HashMap<&'static str, Answer>> = RefCell::new(HashMap::new());
    static LAYER: RefCell<Model> = RefCell::new(Model::default());
}

pub(super) fn answer(name: &'static str, f: impl FnMut(&[u64]) -> u64 + 'static) {
    ANSWERS.with(|a| a.borrow_mut().insert(name, Box::new(f)));
}

pub(super) fn calls() -> Vec<(&'static str, Vec<u64>)> {
    CALLS.with(|c| c.borrow().clone())
}

pub(super) fn calls_of(name: &str) -> Vec<Vec<u64>> {
    CALLS.with(|c| {
        c.borrow()
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, a)| a.clone())
            .collect()
    })
}

pub(super) fn reset() {
    CALLS.with(|c| c.borrow_mut().clear());
    layer(|l| l.said.clear());
}

pub(super) fn clear() {
    reset();
    ANSWERS.with(|a| a.borrow_mut().clear());
    layer(|l| *l = Model::default());
}

pub(super) fn names() -> Vec<&'static str> {
    CALLS.with(|c| c.borrow().iter().map(|(n, _)| *n).collect())
}

fn record(name: &'static str, args: &[u64]) -> u64 {
    CALLS.with(|c| c.borrow_mut().push((name, args.to_vec())));
    let f = ANSWERS.with(|a| a.borrow_mut().remove(name));
    match f {
        Some(mut f) => {
            // The answer is taken out while it runs: it may write title memory, never call a stand-in.
            let value = f(args);
            ANSWERS.with(|a| {
                a.borrow_mut().entry(name).or_insert(f);
            });
            value
        }
        None => 0,
    }
}

macro_rules! stand_ins {
    ($($name:ident($($a:ident),*);)*) => {
        $(
            extern "win64" fn $name($($a: u64),*) -> u64 {
                record(stringify!($name), &[$($a),*])
            }
        )*
    };
}

stand_ins! {
    pool_release(a);
    round_size(a);
    file_offset(a, b);
    file_object(a);
    read(a, b, c, d, e);
    issued_seq();
    create_texture(a, b, c, d, e, f, g, h, i, j);
    name_hash(a);
    take_storage(a, b);
    release_ref(a);
    set_min_mip(a, b, c);
    slot_set_min_mip(a, b);
    level_bytes(a, b);
    requested_bytes(a, b);
    push_free(a);
    d3d_desc(a, b, c, d);
    view_alloc(a);
    create_srv(a, b, c);
    view_desc(a, b);
    create_placed_srv(a, b, c);
    publish_record(a, b);
    dict_ready(a);
    texture_by_hash(a, b);
    readback_item(a);
    item_free_dest(a);
    item_free(a);
    bits_per_element(a);
    linear_offset(a, b, c, d);
    tls_init();
    place_base(a, b);
    needs_state_track(a);
    alloc_state_track(a, b, c, d);
    plain_size(a);
    create_resource(a, b);
    view_init(a);
    view_params_clamp(a, b, c);
    cpu_address_of(a, b);
    release_parts(a);
    readback_sync_level(a, b, c);
    new16(a);
    item_free_source(a);
    array_reserve(a, b);
    row_pitch(a, b, c);
    slice_pitch(a, b);
    level_extent(a, b, c);
    level_depth(a, b, c);
    archetype_drawable(a);
    alloc_aligned(a, b);
    free(a);
    getter();
    resource_address(a);
    resource_describe(a, b);
    virtual_free(a, b, c);
    texel(a, b, c, d, e, f, g, h, i);
    layout_plain_size(a);
}

pub(super) struct Memory {
    arena: Box<[u128]>,
    next: usize,
}

impl Memory {
    pub(super) fn new() -> Self {
        Self {
            arena: vec![0u128; 1 << 14].into_boxed_slice(),
            next: 0,
        }
    }
    pub(super) fn alloc(&mut self, bytes: usize) -> usize {
        let at = self.arena.as_mut_ptr() as usize + self.next;
        self.next += bytes.div_ceil(16).max(1) * 16;
        assert!(
            self.next <= self.arena.len() * 16,
            "the tests' title memory is full"
        );
        at
    }
}

fn function(rva: usize) -> Function {
    Function {
        rva,
        entry: &[0x90, 0x90, 0x90, 0x90, 0xC3],
        rip_relative: &[],
    }
}

pub(super) fn mips(memory: &mut Memory) -> Mips {
    let calls = MipsCalls {
        pool_release: pool_release as *const () as usize,
        round_size: round_size as *const () as usize,
        file_offset: file_offset as *const () as usize,
        file_object: file_object as *const () as usize,
        read: read as *const () as usize,
        issued_seq: issued_seq as *const () as usize,
        create_texture: create_texture as *const () as usize,
        name_hash: name_hash as *const () as usize,
        take_storage: take_storage as *const () as usize,
        release_ref: release_ref as *const () as usize,
        set_min_mip: set_min_mip as *const () as usize,
        slot_set_min_mip: slot_set_min_mip as *const () as usize,
        level_bytes: level_bytes as *const () as usize,
        requested_bytes: requested_bytes as *const () as usize,
        push_free: push_free as *const () as usize,
        d3d_desc: d3d_desc as *const () as usize,
        view_alloc: view_alloc as *const () as usize,
        create_srv: create_srv as *const () as usize,
        view_desc: view_desc as *const () as usize,
        create_placed_srv: create_placed_srv as *const () as usize,
        publish_record: publish_record as *const () as usize,
        dict_ready: dict_ready as *const () as usize,
        texture_by_hash: texture_by_hash as *const () as usize,
        readback_item: readback_item as *const () as usize,
        item_free_dest: item_free_dest as *const () as usize,
        item_free: item_free as *const () as usize,
        bits_per_element: bits_per_element as *const () as usize,
        linear_offset: linear_offset as *const () as usize,
        tls_init: tls_init as *const () as usize,
        place_base: place_base as *const () as usize,
        needs_state_track: needs_state_track as *const () as usize,
        alloc_state_track: alloc_state_track as *const () as usize,
        plain_size: plain_size as *const () as usize,
        create_resource: create_resource as *const () as usize,
        view_init: view_init as *const () as usize,
        view_params_clamp: view_params_clamp as *const () as usize,
        cpu_address_of: cpu_address_of as *const () as usize,
        release_parts: release_parts as *const () as usize,
        readback_sync_level: readback_sync_level as *const () as usize,
        new16: new16 as *const () as usize,
        item_free_source: item_free_source as *const () as usize,
        array_reserve: array_reserve as *const () as usize,
        row_pitch: row_pitch as *const () as usize,
        slice_pitch: slice_pitch as *const () as usize,
        level_extent: level_extent as *const () as usize,
        level_depth: level_depth as *const () as usize,
        archetype_drawable: archetype_drawable as *const () as usize,
        alloc_aligned: alloc_aligned as *const () as usize,
        free: free as *const () as usize,
    };
    let globals = MipsGlobals {
        classes: memory.alloc(56 * 16),
        slots: memory.alloc(8),
        jobs_pending: memory.alloc(8),
        jobs_reading: memory.alloc(8),
        jobs_reading_tail: memory.alloc(8),
        tracked: memory.alloc(2),
        readback_done: memory.alloc(1),
        readback_dict: memory.alloc(4),
        readback_texture: memory.alloc(8),
        readback_item: memory.alloc(8),
        readback_table: memory.alloc(16 * 64),
        readback_hash: 0xC4A9_C59F_29BB_24DD,
        tls_index: memory.alloc(4),
        loaded_vtable: memory.alloc(8),
        view_params_all: memory.alloc(16),
        virtual_free: memory.alloc(8),
        view_layouts: memory.alloc(8 * 20),
        layout_vtable: memory.alloc(64),
        default_view: memory.alloc(8),
        files: memory.alloc(8 * 4),
    };
    let getter = getter as *const () as usize;
    let fill = |i: usize, memory: &mut Memory| ViewFill {
        function: function(0x1000 * (i + 1)),
        view: memory.alloc(32),
        texture: if i.is_multiple_of(2) {
            ViewTexture::Global(memory.alloc(8))
        } else {
            ViewTexture::Getter {
                call: getter,
                thrice: i == 1,
            }
        },
        layout: if i == 5 {
            ViewLayout::ByHeight {
                height: 2112,
                at: 0,
                otherwise: 5,
            }
        } else {
            ViewLayout::Fixed(i)
        },
    };
    let fills = std::array::from_fn(|i| fill(i, memory));
    Mips {
        residency_update: function(0x12_2CE0),
        release_levels: function(0x12_1C70),
        release_ready: function(0x4FD_2620),
        drop_ready: function(0x4FD_26E0),
        swap_in: function(0x43C_4BF0),
        slot_free_memory: function(0x516_B5D0),
        gpu_address: function(0x4EC_C8F0),
        write_view: function(0x501_F530),
        rewrite_view: function(0x4EC_C510),
        readback_once: function(0x12_3730),
        init_loaded: function(0x32_5090),
        release: function(0x4FB_0460),
        fills,
        bc_level0: function(0x56E_1990),
        wind_levels: function(0x97_82F0),
        rows_from_memory: function(0x404_D770),
        ramp_address: CallSite {
            rva: 0x77_A75D,
            bytes: &[0xE8, 1, 2, 3, 4],
        },
        ramp_layout: CallSite {
            rva: 0x77_A876,
            bytes: &[0xE8, 5, 6, 7, 8],
        },
        calls,
        globals,
    }
}

pub(super) fn object(memory: &mut Memory, slot: usize, f: usize) -> usize {
    let vtable = memory.alloc(slot + 8);
    let object = memory.alloc(0x80);
    // SAFETY: both in the tests' title memory.
    unsafe {
        super::put::<usize>(vtable + slot, f);
        super::put::<usize>(object, vtable);
    }
    object
}

pub(super) fn resource_address_fn() -> usize {
    resource_address as *const () as usize
}
pub(super) fn resource_describe_fn() -> usize {
    resource_describe as *const () as usize
}
pub(super) fn virtual_free_fn() -> usize {
    virtual_free as *const () as usize
}
pub(super) fn texel_fn() -> usize {
    texel as *const () as usize
}
pub(super) fn layout_plain_size_fn() -> usize {
    layout_plain_size as *const () as usize
}

fn tls_block() -> Option<usize> {
    TLS.with(|t| *t.borrow())
}

thread_local! {
    static TLS: RefCell<Option<usize>> = const { RefCell::new(None) };
}

pub(super) fn set_tls_block(block: Option<usize>) {
    TLS.with(|t| *t.borrow_mut() = block);
}

pub(super) fn at_over(m: Mips) -> At {
    At {
        m,
        base: 0,
        layer: LAYER_CALLS,
        tls_block,
        state: State::default(),
    }
}

#[derive(Clone, Debug)]
pub(super) enum Said {
    HandOut(Range),
    SetLevels(u64, u32),
    ReadInto(u64, u64, u64),
    Issued(u64),
    ReadsPending(u64),
    Release(u64),
    HandOutLoaded {
        texture: usize,
        desc: [u32; 14],
        bytes: Vec<u8>,
        row_prefix: usize,
    },
    Level(u64, u32, u32),
    TryLevel(u64, u32, u32),
    CachedLevel0,
    RowPrefix(u64, usize),
    Note(Note),
}

#[derive(Clone)]
pub(super) enum Try {
    Ready(Plain),
    NotYet,
    Dead,
}

#[derive(Default)]
pub(super) struct Model {
    pub(super) said: Vec<Said>,
    pub(super) count: u64,
    pub(super) next: Option<u64>,
    pub(super) kinds: HashMap<u64, Kind>,
    pub(super) pending: HashSet<u64>,
    pub(super) shown: HashMap<u64, u32>,
    pub(super) levels: HashMap<(u64, u32), Plain>,
    pub(super) slices: HashMap<(u64, u32, u32), Plain>,
    pub(super) refusals: HashMap<(u64, u32, u32), fn() -> ReadError>,
    pub(super) tries: HashMap<(u64, u32), Try>,
    pub(super) prefixes: HashMap<u64, Arc<[u8]>>,
    pub(super) contents: HashMap<u64, u64>,
    pub(super) answered: HashSet<u64>,
    pub(super) buffers: Vec<Box<[u8]>>,
    pub(super) asked_hold: Vec<[u32; 14]>,
}

pub(super) fn layer<R>(f: impl FnOnce(&mut Model) -> R) -> R {
    LAYER.with(|l| f(&mut l.borrow_mut()))
}

pub(super) fn said() -> Vec<Said> {
    layer(|l| l.said.clone())
}

fn say(what: Said) {
    layer(|l| l.said.push(what));
}

fn new_handle(l: &mut Model, kind: Kind) -> u64 {
    if let Some(next) = l.next.take() {
        return next;
    }
    l.count += 1;
    let handle = HANDLE | l.count;
    l.kinds.insert(handle, kind);
    handle
}

fn hand_out(range: &Range) -> u64 {
    say(Said::HandOut(*range));
    layer(|l| new_handle(l, range.kind))
}
fn hand_out_named(range: &Range, content: Content) -> u64 {
    say(Said::HandOut(*range));
    layer(|l| {
        let handle = new_handle(l, range.kind);
        l.contents.insert(handle, content.name_hash);
        handle
    })
}
fn wants_reads(handle: u64) -> bool {
    layer(|l| !l.answered.contains(&handle))
}
fn set_levels(handle: u64, first: u32) {
    say(Said::SetLevels(handle, first));
}
fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    say(Said::ReadInto(handle, offset, len));
    layer(|l| {
        let mut buffer = vec![0u8; len.max(1) as usize].into_boxed_slice();
        let at = buffer.as_mut_ptr();
        l.buffers.push(buffer);
        at
    })
}
fn issued(handle: u64) {
    say(Said::Issued(handle));
}
fn reads_pending(handle: u64) -> bool {
    say(Said::ReadsPending(handle));
    layer(|l| l.pending.contains(&handle))
}
fn shown(handle: u64) -> Option<u32> {
    layer(|l| l.shown.get(&handle).copied())
}
fn kind(handle: u64) -> Option<Kind> {
    layer(|l| l.kinds.get(&handle).copied())
}
fn release(handle: u64) {
    say(Said::Release(handle));
    layer(|l| l.kinds.remove(&handle));
}
fn can_hold(desc: &[u32; 14]) -> bool {
    layer(|l| l.asked_hold.push(*desc));
    true
}
fn hand_out_loaded(loaded: &Loaded) -> u64 {
    say(Said::HandOutLoaded {
        texture: loaded.texture,
        desc: loaded.desc,
        bytes: loaded.bytes.to_vec(),
        row_prefix: loaded.row_prefix,
    });
    layer(|l| new_handle(l, Kind::Loaded))
}
fn level(handle: u64, level: u32, slice: u32) -> Result<Plain, ReadError> {
    say(Said::Level(handle, level, slice));
    if let Some(refusal) = layer(|l| l.refusals.get(&(handle, level, slice)).copied()) {
        return Err(refusal());
    }
    layer(|l| {
        l.slices
            .get(&(handle, level, slice))
            .or_else(|| l.levels.get(&(handle, level)))
            .cloned()
    })
    .ok_or(ReadError::NotShown { handle })
}
fn try_level(handle: u64, level: u32, slice: u32) -> Result<Option<Plain>, ReadError> {
    say(Said::TryLevel(handle, level, slice));
    match layer(|l| l.tries.get(&(handle, level)).cloned()) {
        Some(Try::Ready(plain)) => Ok(Some(plain)),
        Some(Try::NotYet) => Ok(None),
        Some(Try::Dead) | None => Err(ReadError::NotShown { handle }),
    }
}
fn cached_level0(handle: u64) -> Result<Arc<Plain>, ReadError> {
    say(Said::CachedLevel0);
    layer(|l| l.levels.get(&(handle, 0)).cloned())
        .map(Arc::new)
        .ok_or(ReadError::NotShown { handle })
}
fn row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    say(Said::RowPrefix(handle, len));
    layer(|l| l.prefixes.get(&handle).cloned())
}
fn note(what: Note) {
    say(Said::Note(what));
}

const LAYER_CALLS: Layer = Layer {
    hand_out,
    hand_out_named,
    wants_reads,
    set_levels,
    read_into,
    issued,
    reads_pending,
    shown,
    kind,
    release,
    can_hold,
    hand_out_loaded,
    level,
    try_level,
    cached_level0,
    row_prefix,
    note,
};

pub(super) fn plain(width: u32, height: u32, element: u32, first: u8) -> Plain {
    let row = u64::from(width * element);
    let size = row * u64::from(height);
    Plain {
        layout: PlainLayout {
            mip: 0,
            slice: 0,
            width,
            height,
            depth: 1,
            element_bytes: element,
            block: 1,
            row_pitch: row,
            rows: height,
            slice_pitch: size,
            size,
        },
        bytes: (0..size).map(|i| first.wrapping_add(i as u8)).collect(),
    }
}
