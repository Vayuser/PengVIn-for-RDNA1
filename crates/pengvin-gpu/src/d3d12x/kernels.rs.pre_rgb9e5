use std::sync::{Arc, OnceLock};

use crate::d3d12x::backend;
use crate::d3d12x::objects::{self, Bound};
use crate::vk::retile::spv::*;

const CAP_INT64: u32 = 11;
const SC_FUNCTION: u32 = 7;
const SC_PUSH_CONSTANT: u32 = 9;
const OP_STORE: u16 = 62;
const OP_SELECT: u16 = 169;
const OP_LOGICAL_NOT: u16 = 168;
const OP_UDIV: u16 = 134;
const OP_UGREATER_THAN: u16 = 172;
const OP_BITWISE_OR: u16 = 197;
const OP_ATOMIC_IADD: u16 = 234;
const SCOPE_DEVICE: u32 = 1;
pub(crate) const MESH_GROUPS: u32 = 65535;
/// The most vertices or indices one draw record runs over all its instances.
pub(crate) const DRAW_WORK: u32 = 1 << 26;
pub(crate) const DISPATCH_SIDE: u32 = 65535;
/// `maxComputeWorkGroupCount[0]` on NVIDIA's driver and NVK, the lowest of the drivers we run
/// on (RADV's is 2^32 - 1).
pub(crate) const DISPATCH_X: u32 = 0x7fff_ffff;
pub(crate) const DRAW_RECORD: u64 = 20;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kernel {
    DispatchRecords,
    GatherQueries,
    Predicate,
    MeshRecords,
    DrawRecords,
    Pack4,
    Unpack4,
}

pub(crate) fn bound(kernel: Kernel) -> Option<&'static Arc<Bound>> {
    static BOUND: [OnceLock<Option<Arc<Bound>>>; 7] = [const { OnceLock::new() }; 7];
    BOUND[kernel as usize].get_or_init(|| make(kernel, false)).as_ref()
}

/// The records kernel that reads its [`RecordArgs`] from a table of them, the workgroup's y picking the row:
/// one dispatch runs a whole batch of records, where [`bound`]'s takes its arguments as push constants.
pub(crate) fn bound_tabled(kernel: Kernel) -> Option<&'static Arc<Bound>> {
    static BOUND: [OnceLock<Option<Arc<Bound>>>; 3] = [const { OnceLock::new() }; 3];
    let at = match kernel {
        Kernel::DispatchRecords => 0,
        Kernel::DrawRecords => 1,
        Kernel::MeshRecords => 2,
        _ => return None,
    };
    BOUND[at].get_or_init(|| make(kernel, true)).as_ref()
}

fn make(kernel: Kernel, tabled: bool) -> Option<Arc<Bound>> {
    let vk = backend::get()?;
    let (code, what) = match kernel {
        Kernel::DispatchRecords => (dispatch_records(tabled), "an indirect dispatch's records read"),
        Kernel::GatherQueries => (gather_queries(), "query results gathered"),
        Kernel::Predicate => (predicate(), "a predicate read"),
        Kernel::MeshRecords => (mesh_records(tabled), "an indirect mesh draw's records read"),
        Kernel::DrawRecords => (draw_records(tabled), "an indirect draw's records read"),
        Kernel::Pack4 => (pack4(), "texels packed to 4 bits"),
        Kernel::Unpack4 => (unpack4(), "texels unpacked from 4 bits"),
    };
    let bound = objects::internal_compute(vk, &code)
        .inspect_err(|why| tracing::error!(%why, "internal compute stage object creation failed"))
        .ok()?;
    let what = if tabled { format!("{what}, a batch at once") } else { what.to_owned() };
    for &shader in bound.shaders() {
        crate::vk::probe::ours(&what, false, shader, false);
    }
    Some(bound)
}

/// The fields of [`RecordArgs`], as [`K::new`] lays them out: every records kernel takes these.
const RECORD_FIELDS: [bool; 7] = [true, true, true, true, false, false, false];
pub(crate) const RECORD_ROW: u64 = size_of::<RecordArgs>() as u64;
const _: () = assert!(size_of::<RecordArgs>() == size_of::<MeshArgs>());

pub(crate) mod stat {
    pub(crate) const WIDE: usize = 2;
    pub(crate) const REFUSED: usize = 3;
    pub(crate) const ODD_AT: usize = 14;
    pub(crate) const ODD: usize = 16;
    pub(crate) const WORDS: usize = 32;
}

#[repr(C)]
pub(crate) struct RecordArgs {
    pub source: u64,
    pub destination: u64,
    pub count: u64,
    pub stats: u64,
    pub stride: u32,
    pub max: u32,
    pub words: u32,
    pub pad: u32,
}

#[repr(C)]
pub(crate) struct Packed4Args {
    pub source: u64,
    pub destination: u64,
    pub pairs: u32,
    pub pad: u32,
}

#[repr(C)]
pub(crate) struct MeshArgs {
    pub source: u64,
    pub destination: u64,
    pub count: u64,
    pub stats: u64,
    pub stride: u32,
    pub max: u32,
    pub most: u32,
    pub pad: u32,
}

#[repr(C)]
pub(crate) struct GatherArgs {
    pub table: u64,
    pub scratch: u64,
    pub entries: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GatherEntry {
    pub destination: u64,
    pub list: u64,
    pub count: u32,
    pub binary: u32,
}

#[repr(C)]
pub(crate) struct PredicateArgs {
    pub source: u64,
    pub destination: u64,
    pub render_if_zero: u32,
    pub pad: u32,
}

struct K {
    b: Builder,
    t_void: u32,
    t_bool: u32,
    t_u32: u32,
    t_u64: u32,
    t_uvec3: u32,
    t_fn: u32,
    p_pc_u32: u32,
    p_pc_u64: u32,
    p_mem_u32: u32,
    p_mem_u64: u32,
    p_fn_u32: u32,
    p_fn_u64: u32,
    args: u32,
    fields: Vec<(u32, bool)>,
    table: Option<Vec<(u64, bool)>>,
    gid: u32,
    main: u32,
}

impl K {
    fn new(fields: &[bool], local: u32) -> Self {
        let mut b = Builder::new();
        b.cap(CAP_SHADER);
        b.cap(CAP_INT64);
        b.cap(CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES);
        b.memory_model(ADDR_PHYSICAL_STORAGE_BUFFER_64, MEM_GLSL450);
        let t_void = b.ty_void();
        let t_bool = b.ty_bool();
        let t_u32 = b.ty_uint(32);
        let t_u64 = b.ty_uint(64);
        let t_uvec3 = b.ty_vec(t_u32, 3);
        let t_fn = b.ty_fn(t_void, &[]);
        let types: Vec<u32> = fields.iter().map(|&wide| if wide { t_u64 } else { t_u32 }).collect();
        let t_block = b.ty_struct(&types);
        b.decorate(t_block, DEC_BLOCK, &[]);
        let mut offset = 0;
        for (k, &wide) in fields.iter().enumerate() {
            b.member_decorate(t_block, k as u32, DEC_OFFSET, &[offset]);
            offset += if wide { 8 } else { 4 };
        }
        let p_block = b.ty_ptr(SC_PUSH_CONSTANT, t_block);
        let p_pc_u32 = b.ty_ptr(SC_PUSH_CONSTANT, t_u32);
        let p_pc_u64 = b.ty_ptr(SC_PUSH_CONSTANT, t_u64);
        let p_mem_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u32);
        let p_mem_u64 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u64);
        let p_fn_u32 = b.ty_ptr(SC_FUNCTION, t_u32);
        let p_fn_u64 = b.ty_ptr(SC_FUNCTION, t_u64);
        let p_in_uvec3 = b.ty_ptr(SC_INPUT, t_uvec3);
        let args = b.global_var(p_block, SC_PUSH_CONSTANT);
        let gid = b.global_var(p_in_uvec3, SC_INPUT);
        b.decorate(gid, DEC_BUILTIN, &[BUILTIN_GLOBAL_INVOCATION_ID]);
        let fields = fields
            .iter()
            .enumerate()
            .map(|(k, &wide)| (b.const_u32(t_u32, k as u32), wide))
            .collect();
        let main = b.id();
        b.entry_point_main(EXEC_GL_COMPUTE, main, &[args, gid]);
        b.local_size(main, local, 1, 1);
        Self {
            b,
            t_void,
            t_bool,
            t_u32,
            t_u64,
            t_uvec3,
            t_fn,
            p_pc_u32,
            p_pc_u64,
            p_mem_u32,
            p_mem_u64,
            p_fn_u32,
            p_fn_u64,
            args,
            fields,
            table: None,
            gid,
            main,
        }
    }

    /// A kernel taking `fields` from a row of a table whose address is the one push constant, the row
    /// the workgroup's y: as [`K::new`]'s would take them, laid out the same.
    fn tabled(fields: &[bool], local: u32) -> Self {
        let mut k = Self::new(&[true], local);
        let mut at = 0;
        k.table = Some(
            fields
                .iter()
                .map(|&wide| {
                    let field = (at, wide);
                    at += if wide { 8 } else { 4 };
                    field
                })
                .collect(),
        );
        k
    }

    fn records(fields: &[bool], local: u32, tabled: bool) -> Self {
        if tabled { Self::tabled(fields, local) } else { Self::new(fields, local) }
    }

    fn begin(&mut self) {
        let entry = self.b.id();
        self.b.inst(OP_FUNCTION, &[self.t_void, self.main, 0, self.t_fn]);
        self.b.inst(OP_LABEL, &[entry]);
    }

    fn end(mut self) -> Vec<u32> {
        self.b.inst(OP_RETURN, &[]);
        self.b.inst(OP_FUNCTION_END, &[]);
        self.b.finish()
    }

    fn arg(&mut self, n: usize) -> u32 {
        if let Some(&(at, wide)) = self.table.as_ref().map(|table| &table[n]) {
            let (index, _) = self.fields[0];
            let pc = self.b.op_res(OP_ACCESS_CHAIN, self.p_pc_u64, &[self.args, index]);
            let table = self.b.op_res(OP_LOAD, self.t_u64, &[pc]);
            let id = self.b.op_res(OP_LOAD, self.t_uvec3, &[self.gid]);
            let row = self.b.op_res(OP_COMPOSITE_EXTRACT, self.t_u32, &[id, 1]);
            let start = self.offset(table, row, RECORD_ROW);
            let field = self.u64c(at);
            let address = self.add64(start, field);
            return if wide { self.load64(address) } else { self.load32(address) };
        }
        let (index, wide) = self.fields[n];
        let (ptr, ty) = if wide { (self.p_pc_u64, self.t_u64) } else { (self.p_pc_u32, self.t_u32) };
        let at = self.b.op_res(OP_ACCESS_CHAIN, ptr, &[self.args, index]);
        self.b.op_res(OP_LOAD, ty, &[at])
    }

    fn invocation(&mut self) -> u32 {
        let id = self.b.op_res(OP_LOAD, self.t_uvec3, &[self.gid]);
        self.b.op_res(OP_COMPOSITE_EXTRACT, self.t_u32, &[id, 0])
    }

    fn u32c(&mut self, v: u32) -> u32 {
        self.b.const_u32(self.t_u32, v)
    }

    fn u64c(&mut self, v: u64) -> u32 {
        self.b.const_u64(self.t_u64, v)
    }

    fn widen(&mut self, v: u32) -> u32 {
        self.b.op_res(OP_UCONVERT, self.t_u64, &[v])
    }

    fn add64(&mut self, a: u32, b: u32) -> u32 {
        self.b.op_res(OP_IADD, self.t_u64, &[a, b])
    }

    fn offset(&mut self, base: u32, index: u32, scale: u64) -> u32 {
        let wide = self.widen(index);
        let scale = self.u64c(scale);
        let bytes = self.b.op_res(OP_IMUL, self.t_u64, &[wide, scale]);
        self.add64(base, bytes)
    }

    fn load32(&mut self, address: u32) -> u32 {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u32, &[address]);
        self.b.op_res(OP_LOAD, self.t_u32, &[at, MEM_ACCESS_ALIGNED, 4])
    }

    fn load64(&mut self, address: u32) -> u32 {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u64, &[address]);
        self.b.op_res(OP_LOAD, self.t_u64, &[at, MEM_ACCESS_ALIGNED, 8])
    }

    fn store32(&mut self, address: u32, value: u32) {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u32, &[address]);
        self.b.inst(OP_STORE, &[at, value, MEM_ACCESS_ALIGNED, 4]);
    }

    fn store64(&mut self, address: u32, value: u32) {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u64, &[address]);
        self.b.inst(OP_STORE, &[at, value, MEM_ACCESS_ALIGNED, 8]);
    }

    fn label(&mut self, id: u32) {
        self.b.inst(OP_LABEL, &[id]);
    }

    fn branch(&mut self, to: u32) {
        self.b.inst(OP_BRANCH, &[to]);
    }

    fn select_if(&mut self, condition: u32, then: u32, merge: u32) {
        self.b.inst(OP_SELECTION_MERGE, &[merge, 0]);
        self.b.inst(OP_BRANCH_CONDITIONAL, &[condition, then, merge]);
    }

    fn id(&mut self) -> u32 {
        self.b.id()
    }

    fn op(&mut self, op: u16, ty: u32, operands: &[u32]) -> u32 {
        self.b.op_res(op, ty, operands)
    }
}

struct Records {
    record: u32,
    out: u32,
    copy: u32,
    clear: u32,
    inner: u32,
    done: u32,
}

fn records(k: &mut K, source: u32, destination: u32, count_at: u32, stride: u32, max: u32, out_bytes: u64) -> Records {
    let body = k.id();
    let read = k.id();
    let counted = k.id();
    let copy = k.id();
    let clear = k.id();
    let inner = k.id();
    let done = k.id();
    let i = k.invocation();
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[i, max]);
    k.select_if(in_range, body, done);
    k.label(body);
    let nowhere = k.u64c(0);
    let has_count = k.op(OP_INOT_EQUAL, k.t_bool, &[count_at, nowhere]);
    k.select_if(has_count, read, counted);
    k.label(read);
    let count = k.load32(count_at);
    let fewer = k.op(OP_ULESS_THAN, k.t_bool, &[count, max]);
    let given = k.op(OP_SELECT, k.t_u32, &[fewer, count, max]);
    k.branch(counted);
    k.label(counted);
    let n = k.op(OP_PHI, k.t_u32, &[given, read, max, body]);
    let live = k.op(OP_ULESS_THAN, k.t_bool, &[i, n]);
    let out = k.offset(destination, i, out_bytes);
    let wide_i = k.widen(i);
    let wide_stride = k.widen(stride);
    let bytes = k.op(OP_IMUL, k.t_u64, &[wide_i, wide_stride]);
    let record = k.add64(source, bytes);
    k.b.inst(OP_SELECTION_MERGE, &[inner, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[live, copy, clear]);
    Records { record, out, copy, clear, inner, done }
}

fn measure(k: &mut K, stats: u32, record: u32, words: [u32; 5], wide: u32, refused: Option<u32>) {
    let odd_block = k.id();
    let measured = k.id();
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let cell = |k: &mut K, index: usize| {
        let delta = k.u64c(4 * index as u64);
        k.add64(stats, delta)
    };
    let c32 = k.u64c(32);
    let low = k.op(OP_UCONVERT, k.t_u32, &[record]);
    let high = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u64, &[record, c32]);
    let high = k.op(OP_UCONVERT, k.t_u32, &[high]);
    let odd = match refused {
        Some(refused) => k.op(OP_LOGICAL_OR, k.t_bool, &[wide, refused]),
        None => wide,
    };
    k.select_if(odd, odd_block, measured);
    k.label(odd_block);
    for (index, condition) in [(stat::WIDE, Some(wide)), (stat::REFUSED, refused)].into_iter().filter_map(|(index, condition)| Some((index, condition?))) {
        let n = k.op(OP_SELECT, k.t_u32, &[condition, one, zero]);
        let at = cell(k, index);
        let p_mem_u32 = k.p_mem_u32;
        let at = k.op(OP_CONVERT_UTOPTR, p_mem_u32, &[at]);
        let scope = k.u32c(SCOPE_DEVICE);
        let relaxed = k.u32c(0);
        k.op(OP_ATOMIC_IADD, k.t_u32, &[at, scope, relaxed, n]);
    }
    for (n, value) in [low, high].into_iter().enumerate() {
        let to = cell(k, stat::ODD_AT + n);
        k.store32(to, value);
    }
    for (w, &word) in words.iter().enumerate() {
        let to = cell(k, stat::ODD + w);
        k.store32(to, word);
    }
    k.branch(measured);
    k.label(measured);
}

fn not_flat(k: &mut K, y: u32, z: u32) -> u32 {
    let one = k.u32c(1);
    let y = k.op(OP_INOT_EQUAL, k.t_bool, &[y, one]);
    let z = k.op(OP_INOT_EQUAL, k.t_bool, &[z, one]);
    k.op(OP_LOGICAL_OR, k.t_bool, &[y, z])
}

fn load_words(k: &mut K, record: u32, n: usize) -> Vec<u32> {
    (0..n)
        .map(|w| {
            let delta = k.u64c(4 * w as u64);
            let from = k.add64(record, delta);
            k.load32(from)
        })
        .collect()
}

fn dispatch_records(tabled: bool) -> Vec<u32> {
    let mut k = K::records(&RECORD_FIELDS, 64, tabled);
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let stride = k.arg(4);
    let max = k.arg(5);
    let zero = k.u32c(0);
    let r = records(&mut k, source, destination, count_at, stride, max, 12);
    k.label(r.copy);
    let groups = load_words(&mut k, r.record, 3);
    let most_x = k.u32c(DISPATCH_X);
    let side = k.u32c(DISPATCH_SIDE);
    let long_x = k.op(OP_UGREATER_THAN, k.t_bool, &[groups[0], most_x]);
    let long_y = k.op(OP_UGREATER_THAN, k.t_bool, &[groups[1], side]);
    let long_z = k.op(OP_UGREATER_THAN, k.t_bool, &[groups[2], side]);
    let long_yz = k.op(OP_LOGICAL_OR, k.t_bool, &[long_y, long_z]);
    let over = k.op(OP_LOGICAL_OR, k.t_bool, &[long_x, long_yz]);
    let wide = not_flat(&mut k, groups[1], groups[2]);
    measure(&mut k, stats, r.record, [groups[0], groups[1], groups[2], zero, zero], wide, Some(over));
    for (w, &group) in groups.iter().enumerate() {
        let run = k.op(OP_SELECT, k.t_u32, &[over, zero, group]);
        let delta = k.u64c(4 * w as u64);
        let to = k.add64(r.out, delta);
        k.store32(to, run);
    }
    k.branch(r.inner);
    k.label(r.clear);
    for w in 0..3u64 {
        let delta = k.u64c(4 * w);
        let to = k.add64(r.out, delta);
        k.store32(to, zero);
    }
    k.branch(r.inner);
    k.label(r.inner);
    k.branch(r.done);
    k.label(r.done);
    k.end()
}

fn draw_records(tabled: bool) -> Vec<u32> {
    let mut k = K::records(&RECORD_FIELDS, 64, tabled);
    let fifth = k.id();
    let joined = k.id();
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let stride = k.arg(4);
    let max = k.arg(5);
    let words = k.arg(6);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let r = records(&mut k, source, destination, count_at, stride, max, DRAW_RECORD);
    k.label(r.copy);
    let mut word = [0u32; 5];
    word[..4].copy_from_slice(&load_words(&mut k, r.record, 4));
    let four = k.u32c(4);
    let indexed = k.op(OP_ULESS_THAN, k.t_bool, &[four, words]);
    k.select_if(indexed, fifth, joined);
    k.label(fifth);
    let c16 = k.u64c(16);
    let from = k.add64(r.record, c16);
    let last = k.load32(from);
    k.branch(joined);
    k.label(joined);
    word[4] = k.op(OP_PHI, k.t_u32, &[last, fifth, zero, r.copy]);
    let count = word[0];
    let none = k.op(OP_ULESS_THAN, k.t_bool, &[count, one]);
    let divisor = k.op(OP_SELECT, k.t_u32, &[none, one, count]);
    let work = k.u32c(DRAW_WORK);
    let cap = k.op(OP_UDIV, k.t_u32, &[work, divisor]);
    let cut = k.op(OP_ULESS_THAN, k.t_bool, &[cap, word[1]]);
    let instances = k.op(OP_SELECT, k.t_u32, &[cut, cap, word[1]]);
    measure(&mut k, stats, r.record, word, cut, None);
    for (w, value) in [count, instances, word[2], word[3], word[4]].into_iter().enumerate() {
        let delta = k.u64c(4 * w as u64);
        let to = k.add64(r.out, delta);
        k.store32(to, value);
    }
    k.branch(r.inner);
    k.label(r.clear);
    for w in 0..5u64 {
        let delta = k.u64c(4 * w);
        let to = k.add64(r.out, delta);
        k.store32(to, zero);
    }
    k.branch(r.inner);
    k.label(r.inner);
    k.branch(r.done);
    k.label(r.done);
    k.end()
}

fn mesh_records(tabled: bool) -> Vec<u32> {
    let mut k = K::records(&RECORD_FIELDS, 64, tabled);
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let stride = k.arg(4);
    let max = k.arg(5);
    let most = k.arg(6);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let r = records(&mut k, source, destination, count_at, stride, max, 12);
    let c4 = k.u64c(4);
    let c8 = k.u64c(8);
    k.label(r.copy);
    let groups = load_words(&mut k, r.record, 3);
    let too_many = k.op(OP_ULESS_THAN, k.t_bool, &[most, groups[0]]);
    let wide = not_flat(&mut k, groups[1], groups[2]);
    measure(&mut k, stats, r.record, [groups[0], groups[1], groups[2], zero, zero], wide, Some(too_many));
    let run = k.op(OP_SELECT, k.t_u32, &[too_many, zero, groups[0]]);
    k.store32(r.out, run);
    let out_y = k.add64(r.out, c4);
    k.store32(out_y, one);
    let out_z = k.add64(r.out, c8);
    k.store32(out_z, one);
    k.branch(r.inner);
    k.label(r.clear);
    k.store32(r.out, zero);
    let out_y = k.add64(r.out, c4);
    k.store32(out_y, one);
    let out_z = k.add64(r.out, c8);
    k.store32(out_z, one);
    k.branch(r.inner);
    k.label(r.inner);
    k.branch(r.done);
    k.label(r.done);
    k.end()
}

fn gather_queries() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 64);
    let body = k.id();
    let header = k.id();
    let check = k.id();
    let step = k.id();
    let next = k.id();
    let exit = k.id();
    let done = k.id();
    k.begin();
    let p_fn_u32 = k.p_fn_u32;
    let p_fn_u64 = k.p_fn_u64;
    let j_var = k.op(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);
    let sum_var = k.op(OP_VARIABLE, p_fn_u64, &[SC_FUNCTION]);
    let table = k.arg(0);
    let scratch = k.arg(1);
    let entries = k.arg(2);
    let i = k.invocation();
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[i, entries]);
    k.select_if(in_range, body, done);
    k.label(body);
    let entry = k.offset(table, i, 24);
    let destination = k.load64(entry);
    let c8 = k.u64c(8);
    let list_at = k.add64(entry, c8);
    let list = k.load64(list_at);
    let c16 = k.u64c(16);
    let count_at = k.add64(entry, c16);
    let count = k.load32(count_at);
    let c20 = k.u64c(20);
    let binary_at = k.add64(entry, c20);
    let binary = k.load32(binary_at);
    let zero32 = k.u32c(0);
    let zero64 = k.u64c(0);
    let one32 = k.u32c(1);
    let one64 = k.u64c(1);
    k.b.inst(OP_STORE, &[j_var, zero32]);
    k.b.inst(OP_STORE, &[sum_var, zero64]);
    k.branch(header);
    k.label(header);
    k.b.inst(OP_LOOP_MERGE, &[exit, next, 0]);
    k.branch(check);
    k.label(check);
    let j = k.op(OP_LOAD, k.t_u32, &[j_var]);
    let more = k.op(OP_ULESS_THAN, k.t_bool, &[j, count]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[more, step, exit]);
    k.label(step);
    let slot_at = k.offset(list, j, 4);
    let slot = k.load32(slot_at);
    let value_at = k.offset(scratch, slot, 8);
    let value = k.load64(value_at);
    let sum = k.op(OP_LOAD, k.t_u64, &[sum_var]);
    let sum = k.add64(sum, value);
    k.b.inst(OP_STORE, &[sum_var, sum]);
    k.branch(next);
    k.label(next);
    let j_next = k.op(OP_IADD, k.t_u32, &[j, one32]);
    k.b.inst(OP_STORE, &[j_var, j_next]);
    k.branch(header);
    k.label(exit);
    let total = k.op(OP_LOAD, k.t_u64, &[sum_var]);
    let is_binary = k.op(OP_INOT_EQUAL, k.t_bool, &[binary, zero32]);
    let any = k.op(OP_INOT_EQUAL, k.t_bool, &[total, zero64]);
    let flag = k.op(OP_SELECT, k.t_u64, &[any, one64, zero64]);
    let result = k.op(OP_SELECT, k.t_u64, &[is_binary, flag, total]);
    k.store64(destination, result);
    k.branch(done);
    k.label(done);
    k.end()
}

fn predicate() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 1);
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let if_zero = k.arg(2);
    let low = k.load32(source);
    let four = k.u64c(4);
    let high_at = k.add64(source, four);
    let high = k.load32(high_at);
    let either = k.op(OP_BITWISE_OR, k.t_u32, &[low, high]);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let set = k.op(OP_INOT_EQUAL, k.t_bool, &[either, zero]);
    let wants_zero = k.op(OP_INOT_EQUAL, k.t_bool, &[if_zero, zero]);
    let clear = k.op(OP_LOGICAL_NOT, k.t_bool, &[set]);
    let render = k.op(OP_SELECT, k.t_bool, &[wants_zero, clear, set]);
    let value = k.op(OP_SELECT, k.t_u32, &[render, one, zero]);
    k.store32(destination, value);
    k.end()
}

fn to4(k: &mut K, texel: u32, shift: u32) -> u32 {
    let at = k.u32c(shift);
    let ff = k.u32c(0xff);
    let fifteen = k.u32c(15);
    let half = k.u32c(127);
    let full = k.u32c(255);
    let x = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[texel, at]);
    let x = k.op(OP_BITWISE_AND, k.t_u32, &[x, ff]);
    let x = k.op(OP_IMUL, k.t_u32, &[x, fifteen]);
    let x = k.op(OP_IADD, k.t_u32, &[x, half]);
    k.op(OP_UDIV, k.t_u32, &[x, full])
}

/// One R8G8B8A8_UNORM texel as A4R4G4B4_UNORM_PACK16: A in bits 12-15, R 8-11, G 4-7, B 0-3.
fn pack_texel(k: &mut K, texel: u32) -> u32 {
    let mut out = k.u32c(0);
    for (from, to) in [(0, 8), (8, 4), (16, 0), (24, 12)] {
        let c = to4(k, texel, from);
        let to = k.u32c(to);
        let c = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[c, to]);
        out = k.op(OP_BITWISE_OR, k.t_u32, &[out, c]);
    }
    out
}

fn unpack_texel(k: &mut K, half: u32) -> u32 {
    let mut out = k.u32c(0);
    let f = k.u32c(0xf);
    let seventeen = k.u32c(17);
    for (from, to) in [(8, 0), (4, 8), (0, 16), (12, 24)] {
        let at = k.u32c(from);
        let c = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[half, at]);
        let c = k.op(OP_BITWISE_AND, k.t_u32, &[c, f]);
        let c = k.op(OP_IMUL, k.t_u32, &[c, seventeen]);
        let to = k.u32c(to);
        let c = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[c, to]);
        out = k.op(OP_BITWISE_OR, k.t_u32, &[out, c]);
    }
    out
}

fn pack4() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 64);
    let body = k.id();
    let merge = k.id();
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let pairs = k.arg(2);
    let i = k.invocation();
    let live = k.op(OP_ULESS_THAN, k.t_bool, &[i, pairs]);
    k.select_if(live, body, merge);
    k.label(body);
    let first = k.offset(source, i, 8);
    let four = k.u64c(4);
    let second = k.add64(first, four);
    let a = k.load32(first);
    let b = k.load32(second);
    let a = pack_texel(&mut k, a);
    let b = pack_texel(&mut k, b);
    let sixteen = k.u32c(16);
    let b = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[b, sixteen]);
    let word = k.op(OP_BITWISE_OR, k.t_u32, &[a, b]);
    let out = k.offset(destination, i, 4);
    k.store32(out, word);
    k.branch(merge);
    k.label(merge);
    k.end()
}

fn unpack4() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 64);
    let body = k.id();
    let merge = k.id();
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let pairs = k.arg(2);
    let i = k.invocation();
    let live = k.op(OP_ULESS_THAN, k.t_bool, &[i, pairs]);
    k.select_if(live, body, merge);
    k.label(body);
    let at = k.offset(source, i, 4);
    let word = k.load32(at);
    let ffff = k.u32c(0xffff);
    let sixteen = k.u32c(16);
    let low = k.op(OP_BITWISE_AND, k.t_u32, &[word, ffff]);
    let high = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[word, sixteen]);
    let a = unpack_texel(&mut k, low);
    let b = unpack_texel(&mut k, high);
    let first = k.offset(destination, i, 8);
    let four = k.u64c(4);
    let second = k.add64(first, four);
    k.store32(first, a);
    k.store32(second, b);
    k.branch(merge);
    k.label(merge);
    k.end()
}

#[cfg(test)]
mod tests {
    #[test]
    fn kernels_are_valid_spirv() {
        type Kernel = (&'static str, fn() -> Vec<u32>);
        let kernels: [Kernel; 10] = [
            ("dispatch_records", || super::dispatch_records(false)),
            ("dispatch_records tabled", || super::dispatch_records(true)),
            ("gather_queries", super::gather_queries),
            ("predicate", super::predicate),
            ("mesh_records", || super::mesh_records(false)),
            ("mesh_records tabled", || super::mesh_records(true)),
            ("draw_records", || super::draw_records(false)),
            ("draw_records tabled", || super::draw_records(true)),
            ("pack4", super::pack4),
            ("unpack4", super::unpack4),
        ];
        let validators = kernels.map(|(name, make)| {
            let words = make();
            assert_eq!(words[0], 0x0723_0203, "{name}: SPIR-V magic");
            let mut child = std::process::Command::new("spirv-val")
                .args(["--target-env", "vulkan1.3", "-"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn spirv-val");
            {
                use std::io::Write;
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                child.stdin.take().unwrap().write_all(&bytes).unwrap();
            }
            (name, child)
        });
        for (name, child) in validators {
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "spirv-val failed for {name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    /// A batch's records run as one dispatch over a table of their arguments write what each would alone,
    /// output and stats: records of every length, with and without a count, a count past `max` included.
    #[test]
    #[ignore = "hardware: Vulkan compute with buffer device addresses"]
    fn a_table_of_records_writes_what_each_record_would_alone() {
        use crate::vk::VkContext;
        use crate::vk::harness::Runner;
        use super::{RECORD_ROW, RecordArgs};

        let runner = Runner::new(VkContext::global().expect("Vulkan")).expect("harness runner");
        let source = runner.buffer(1 << 20).expect("source");
        // SAFETY: the buffer is host-visible and `1 << 20` bytes.
        let words = unsafe { std::slice::from_raw_parts_mut(source.mapped.cast::<u32>(), (1 << 20) / 4) };
        for (i, w) in words.iter_mut().enumerate() {
            let mixed = (i as u32).wrapping_mul(2_654_435_761) >> 20;
            *w = if i % 17 == 0 { mixed << 12 } else { mixed % 300 };
        }
        let count_at = source.device_address + 4;
        words[1] = 5;
        // (stride, max, a count, `words` or `most`)
        let records: [(u32, u32, bool, u32); 8] = [(12, 1, false, 4), (16, 3, false, 5), (20, 100, true, 4), (12, 4, true, 5), (32, 700, false, 5), (12, 64, false, 4), (24, 65, true, 4), (20, 2, true, 5)];
        let flat = |bytes: &[u8]| bytes.to_vec();
        for (name, make) in [("dispatch", super::dispatch_records as fn(bool) -> Vec<u32>), ("draw", super::draw_records), ("mesh", super::mesh_records)] {
            let alone = runner.pipeline(&make(false), true).expect("pipeline");
            let tabled = runner.pipeline(&make(true), true).expect("tabled pipeline");
            let page = 1u64 << 15;
            let out = [runner.buffer(8 * page as usize).expect("out"), runner.buffer(8 * page as usize).expect("out")];
            let stats = [runner.buffer(8 * 4096).expect("stats"), runner.buffer(8 * 4096).expect("stats")];
            let args = |pass: usize, k: usize| {
                let (stride, max, counted, last) = records[k];
                RecordArgs {
                    source: source.device_address + 4096 * k as u64,
                    destination: out[pass].device_address + page * k as u64,
                    count: if counted { count_at } else { 0 },
                    stats: stats[pass].device_address + 4096 * k as u64,
                    stride,
                    max,
                    words: last,
                    pad: 0,
                }
            };
            let push = |args: &[u8]| {
                let mut push = [0u32; 64];
                for (w, chunk) in push.iter_mut().zip(args.chunks(4)) {
                    *w = u32::from_le_bytes(chunk.try_into().expect("four bytes"));
                }
                push
            };
            for k in 0..records.len() {
                let args = args(0, k);
                // SAFETY: `RecordArgs` is `repr(C)` words with no padding.
                let bytes = unsafe { std::slice::from_raw_parts((&raw const args).cast::<u8>(), size_of::<RecordArgs>()) };
                runner.dispatch_title(alone, &push(bytes), [records[k].1.div_ceil(64), 1, 1]).expect("alone");
            }
            let table = runner.buffer(records.len() * RECORD_ROW as usize).expect("table");
            for k in 0..records.len() {
                let args = args(1, k);
                // SAFETY: the table is host-visible and holds a row for every record.
                unsafe { table.mapped.add(k * RECORD_ROW as usize).cast::<RecordArgs>().write_unaligned(args) };
            }
            let widest = records.iter().map(|r| r.1.div_ceil(64)).max().unwrap_or(0);
            runner.dispatch_title(tabled, &push(&table.device_address.to_le_bytes()), [widest, records.len() as u32, 1]).expect("tabled");
            // SAFETY: both passes are done and the buffers host-visible.
            let read = |b: &crate::vk::VkBufferAlloc| unsafe { flat(std::slice::from_raw_parts(b.mapped, b.size as usize)) };
            assert!(read(&out[0]) == read(&out[1]), "{name}: the tabled run's records differ from each alone");
            let (a, b) = (read(&stats[0]), read(&stats[1]));
            // Which odd record a block keeps is the last wave's to store it, alone or not: the counts are what's exact.
            let sample = |w: usize| (super::stat::ODD_AT..super::stat::ODD + 5).contains(&(w % 1024));
            let differ: Vec<usize> = (0..a.len() / 4).filter(|&w| !sample(w) && a[4 * w..4 * w + 4] != b[4 * w..4 * w + 4]).collect();
            assert!(differ.is_empty(), "{name}: the tabled run's stats differ from each alone at words {differ:?}");
            assert!(read(&out[0]).iter().any(|&b| b != 0), "{name}: nothing was written");
            runner.destroy(alone);
            runner.destroy(tabled);
        }
    }
}
