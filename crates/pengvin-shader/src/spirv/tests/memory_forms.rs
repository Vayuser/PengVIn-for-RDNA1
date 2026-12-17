use std::collections::BTreeMap;

use super::*;
use crate::gfx10::exec::{APPROX, Host, Machine, OPAQUE, Program, Wave};

const BASE: u64 = 0x1000_0000;
const WORDS: usize = 512;
const OUT: u64 = 0x2000_0000;
const OUT_WORDS: usize = 8;
const OUT_VGPR: u8 = 30;

fn typed_pool() -> Vec<u32> {
    let mut pool = vec![
        0, 1, 2, 0x7f, 0x80, 0x81, 0xff, 0x100, 0x1ff, 0x200, 0x3ff, 0x400, 0x7ff, 0x7fff, 0x8000, 0x8001, 0xffff,
        0x1_0000, 0x7fff_ffff, 0x8000_0000, 0x8000_0001, u32::MAX,
        -129_i32 as u32, -128_i32 as u32, -513_i32 as u32, -32769_i32 as u32, -32768_i32 as u32,
        0x7c00_fc00, 0x7c01_fc01, 0x7e00_fe00, 0x7dff_7fff, 0x0001_8001, 0x03ff_0400, 0x3c00_bc00, 0x7bff_fbff,
        0x8081_7f00, 0x7f80_ff01, 0x0180_fe7f, 0x8000_7fff, 0x8001_7ffe, 0xffc0_07c1, 0x7c1f_83e0,
        0x7fc0_0000, 0x7f80_0001, 0xffc1_2345, 0x7fa0_0000,
    ];
    for f in [
        0.0_f32, -0.0, 1.0, -1.0, 0.5, -0.5, 0.999_999_94, 1.000_000_1, 2.0, 255.0, 255.5, 256.0, -128.5, -129.0, 127.5,
        65535.0, 65535.5, 65536.0, -32768.5, -32769.0, 1023.5, 1024.0, 511.5, -512.5, 3.5, 4.0, 4.0e9, (1u64 << 32) as f32,
        -3.0e9, (1u32 << 31) as f32, 1.0e-40, f32::MIN_POSITIVE, 65504.0, 65520.0, 65519.99, 1.0e30, 6.0e-5, 5.9e-8,
        2.98e-8, 3.0e-8, f32::INFINITY, f32::NEG_INFINITY,
    ] {
        pool.push(f.to_bits());
    }
    for max in [3.0_f32, 127.0, 255.0, 511.0, 1023.0, 32767.0, 65535.0] {
        for k in [0, 1, 2, max as u32 / 2, max as u32 - 1] {
            let tie = ((k as f32 + 0.5) / max).to_bits();
            for bits in [tie - 1, tie, tie + 1] {
                pool.extend([bits, bits | 0x8000_0000]);
            }
        }
    }
    pool
}

fn words_of(pooled: usize) -> impl Fn(usize, usize) -> u32 {
    let pool = typed_pool();
    let mut seed = 0x2545_f491_u32;
    let random: Vec<u32> = (0..4096)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        })
        .collect();
    move |at, round| if round < pooled { pool[(at + round * 61) % pool.len()] } else { random[(at + round * 257) % random.len()] }
}

fn held(reg: u8) -> u32 {
    0xc0de_0000 | u32::from(reg)
}

fn s_mov(reg: u8, value: u32) -> Vec<u32> {
    assemble("s_mov_b32", Some(Arg::S(reg)), &[Arg::Lit(value)], Mods::default()).unwrap()
}

fn v_mov(reg: u8, value: u32) -> Vec<u32> {
    assemble("v_mov_b32", Some(Arg::V(reg)), &[Arg::Lit(value)], Mods::default()).unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exec {
    All,
    Lane0,
    Off,
}

fn around(sgprs: &[(u8, u32)], vgprs: &[(u8, u32)], exec: Exec, access: &[u32], shown: &[u8], wave64: bool) -> Vec<u8> {
    let mut insts: Vec<Vec<u32>> = sgprs.iter().map(|&(r, x)| s_mov(r, x)).collect();
    insts.extend(vgprs.iter().map(|&(r, x)| v_mov(r, x)));
    let lanes = match exec {
        Exec::All => None,
        Exec::Lane0 => Some(1),
        Exec::Off => Some(0),
    };
    if let Some(lo) = lanes {
        insts.push(s_mov(126, lo));
        if wave64 {
            insts.push(s_mov(127, 0));
        }
    }
    insts.push(access.to_vec());
    if lanes.is_some() {
        insts.push(s_mov(126, u32::MAX));
        if wave64 {
            insts.push(s_mov(127, u32::MAX));
        }
    }
    insts.push(v_mov(OUT_VGPR, OUT as u32));
    insts.push(v_mov(OUT_VGPR + 1, (OUT >> 32) as u32));
    for (k, &reg) in shown.iter().enumerate() {
        // global_store_dword v[30:31], v<reg>, off offset:4k
        insts.push(vec![0xdc70_8000 | (4 * k as u32), 0x007d_0000 | (u32::from(reg) << 8) | u32::from(OUT_VGPR)]);
    }
    program(&insts)
}

/// Where the title's memory is: at its own addresses, or rebased into an arena that answers at
/// every address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Memory {
    Identity,
    Arena,
}

const ARENA: u64 = 1 << 37;

fn translate_on(code: &[u8], wave64: bool, memory: Memory) -> Vec<u32> {
    let target = match memory {
        Memory::Identity => Target::default(),
        Memory::Arena => Target { descriptors: crate::spirv::Descriptors::Indexed, addresses: crate::spirv::Addresses::Rebased, ..Target::default() },
    };
    translate(code, wave64, target)
}

/// A host whose `PackHalf2x16` rounds to nearest (NVIDIA's): the evaluator's rounds toward zero, as RADV's
/// does, so on this host a module may not use it at all for its values to say anything.
fn pack_half_to_nearest() -> Target {
    Target { pack_half_not_rtz: true, ..Target::default() }
}

fn translate(code: &[u8], wave64: bool, target: Target) -> Vec<u32> {
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64,
        workgroup_size: [if wave64 { 64 } else { 32 }, 1, 1],
        full_buffers: true,
        target,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(code, &opts).unwrap();
    assert!(!compiled.uses_raw_desc, "the full translation");
    if target.pack_half_not_rtz {
        let packs = spirv_ops(&compiled.words).filter(|&(op, a)| op == OP_EXT_INST && a.get(3) == Some(&GLSL_PACK_HALF_2X16)).count();
        assert_eq!(packs, 0, "PackHalf2x16 on a host where it rounds to nearest");
    }
    compiled.words
}

struct Input {
    words: Vec<u32>,
    bytes: Vec<u8>,
    memory: HashMap<u64, u32>,
}

impl Input {
    fn new(words: Vec<u32>) -> Self {
        let mut memory = HashMap::with_capacity(words.len() + OUT_WORDS);
        for (k, &word) in words.iter().enumerate() {
            memory.insert(BASE + 4 * k as u64, word);
        }
        for k in 0..OUT_WORDS as u64 {
            memory.insert(OUT + 4 * k, 0xdead_beef);
        }
        Self { bytes: words_to_bytes(&words), words, memory }
    }
}

fn load_inputs() -> [Input; ROUNDS] {
    let value = words_of(2);
    std::array::from_fn(|round| Input::new((0..WORDS).map(|k| value(k, round)).collect()))
}

struct Regions<'a>(&'a [u8]);

impl Host for Regions<'_> {
    fn read(&mut self, at: u64, out: &mut [u8]) -> bool {
        Bytes(BASE, self.0).read(at, out) || Bytes(OUT, &[0xef; 4 * OUT_WORDS]).read(at, out)
    }
}

struct Run {
    out: [(u32, bool); OUT_WORDS],
    memory: HashMap<u64, u32>,
    undefined: BTreeSet<u64>,
    v: [(u32, u8); 32],
    writes: BTreeMap<u64, (u8, u8, u64)>,
}

fn run_on(module: &[u32], program: &Program, input: &Input, memory: Memory) -> Run {
    EVAL_SPACE.set(if memory == Memory::Arena { ARENA } else { 0 });
    let mut mem = input.memory.clone();
    let undefined = eval_spirv_lane0_traced(module, &mut mem);
    EVAL_SPACE.set(0);
    let out = std::array::from_fn(|k| {
        let at = OUT + 4 * k as u64;
        (mem[&at], (at..at + 4).any(|b| undefined.contains(&b)))
    });
    let mut wave = Wave::new(0);
    // Lane 0 alone, as the evaluator runs it: no access reads another lane, and 63 lanes fewer
    // keep the suite fast. The program's own EXEC writes still turn the others on and off.
    wave.s[126] = 1;
    let mut host = Regions(&input.bytes);
    let mut cpu = Machine::new(program, wave, &mut host);
    cpu.run().unwrap_or_else(|e| panic!("interpreter: {e}"));
    Run {
        out,
        memory: mem,
        undefined,
        v: std::array::from_fn(|r| (cpu.wave.v[r][0], cpu.wave.vt[r][0])),
        writes: cpu.fx.writes,
    }
}

fn check((want, taint): (u32, u8), (got, undefined): (u32, bool), what: impl FnOnce() -> String) {
    if taint & (OPAQUE | APPROX) == 0 {
        assert!(got == want && !undefined, "{}: translation {got:08x} (undefined={undefined}), interpreter {want:08x}", what());
    }
}

fn element_bytes(format: u32) -> u32 {
    match format {
        1..=6 => 1,
        7..=19 => 2,
        20..=61 => 4,
        62..=71 => 8,
        72..=74 => 12,
        _ => 16,
    }
}

struct Case {
    what: &'static str,
    oob: u32,
    stride: fn(u32) -> u32,
    records: fn(u32) -> u32,
    sel: [u32; 4],
    idxen: bool,
    offen: bool,
    index: u32,
    voffset: u32,
    offset: u16,
    soffset: Option<u32>,
    exec: Exec,
    inside: bool,
}

const XYZW: [u32; 4] = [4, 5, 6, 7];

fn case(what: &'static str, oob: u32, stride: fn(u32) -> u32, records: fn(u32) -> u32, index: u32) -> Case {
    let inside = true;
    Case { what, oob, stride, records, sel: XYZW, idxen: true, offen: false, index, voffset: 0, offset: 0, soffset: None, exec: Exec::All, inside }
}

fn outside(case: Case) -> Case {
    Case { inside: false, ..case }
}

fn typed_cases() -> [Case; 19] {
    let e = |e: u32| e;
    let eight = |_| 8;
    [
        case("OOB_SELECT 1, index in range", 1, e, eight, 3),
        outside(case("OOB_SELECT 1, index = NUM_RECORDS", 1, e, eight, 8)),
        outside(Case { sel: [4, 5, 6, 1], ..case("OOB_SELECT 1, NUM_RECORDS 0, SEL_1 W", 1, e, |_| 0, 0) }),
        Case { sel: [1, 0, 7, 4], ..case("OOB_SELECT 1, selectors 1 0 W X", 1, e, eight, 1) },
        Case { sel: [7, 6, 5, 4], ..case("OOB_SELECT 1, selectors W Z Y X", 1, e, eight, 2) },
        Case { sel: [2, 3, 4, 5], ..case("OOB_SELECT 1, reserved selectors 2 3", 1, e, eight, 2) },
        outside(Case { sel: [1, 0, 7, 4], ..case("OOB_SELECT 1, out of range, selectors 1 0 W X", 1, e, eight, 9) }),
        Case {
            offen: true,
            voffset: 4,
            soffset: Some(64),
            ..case("OOB_SELECT 0, voffset + element = stride, soffset past it", 0, |e| e + 4, eight, 2)
        },
        outside(Case { offen: true, voffset: 8, ..case("OOB_SELECT 0, voffset + element past stride", 0, |e| e + 4, eight, 2) }),
        Case { offset: 4, ..case("OOB_SELECT 0, offset + element = stride", 0, |e| e + 4, eight, 5) },
        outside(case("OOB_SELECT 0, index = NUM_RECORDS", 0, e, eight, 8)),
        outside(case("OOB_SELECT 0, stride 0", 0, |_| 0, eight, 0)),
        case("OOB_SELECT 2, index past NUM_RECORDS 1", 2, e, |_| 1, 100),
        outside(case("OOB_SELECT 2, NUM_RECORDS 0", 2, e, |_| 0, 0)),
        Case {
            idxen: false,
            offen: true,
            voffset: 12,
            offset: 4,
            soffset: Some(8),
            ..case("OOB_SELECT 3, offset + element = NUM_RECORDS", 3, e, |e| 24 + e, 0)
        },
        outside(Case {
            idxen: false,
            offen: true,
            voffset: 12,
            offset: 4,
            soffset: Some(8),
            ..case("OOB_SELECT 3, offset + element one past NUM_RECORDS", 3, e, |e| 23 + e, 0)
        }),
        Case { offset: 4, ..case("OOB_SELECT 3, by index, the index unchecked", 3, e, |e| 4 + e, 50) },
        Case { exec: Exec::Lane0, ..case("OOB_SELECT 1, lane 0 alone on", 1, e, eight, 3) },
        outside(Case { exec: Exec::Off, ..case("OOB_SELECT 1, no lane on", 1, e, eight, 3) }),
    ]
}

impl Case {
    fn registers(&self, format: u32, vsharp_format: u32) -> (Vec<(u8, u32)>, Vec<(u8, u32)>) {
        let e = element_bytes(format);
        let swizzle = self.sel.iter().enumerate().fold(0, |bits, (i, v)| bits | v << (3 * i));
        let vsharp = [BASE as u32, (BASE >> 32) as u32 | (self.stride)(e) << 16, (self.records)(e), swizzle | vsharp_format << 12 | 1 << 24 | self.oob << 28];
        let mut sgprs: Vec<(u8, u32)> = (4..8).zip(vsharp).collect();
        if let Some(soffset) = self.soffset {
            sgprs.push((10, soffset));
        }
        let vgprs = match (self.idxen, self.offen) {
            (true, true) => vec![(0, self.index), (1, self.voffset)],
            (true, false) => vec![(0, self.index)],
            (false, true) => vec![(0, self.voffset)],
            (false, false) => vec![],
        };
        (sgprs, vgprs)
    }

    fn bits(&self) -> (u32, u32) {
        let w0 = u32::from(self.idxen) << 13 | u32::from(self.offen) << 12 | u32::from(self.offset);
        (w0, if self.soffset.is_some() { 10 } else { 0x80 })
    }
}

const ROUNDS: usize = 3;

/// Wave64 for every case; wave32 too where EXEC is written, the one place the size enters, and
/// for the first case.
fn waves(index: usize, case: &Case) -> &'static [bool] {
    if case.exec != Exec::All || index == 0 { &[true, false] } else { &[true] }
}

/// `tbuffer_load_format_*` v[4:...], v0 / v[0:1], s[4:7], soffset: the format is the instruction's.
fn mtbuf_load(op: u32, format: u32, case: &Case) -> Vec<u32> {
    let (w0, soffset) = case.bits();
    vec![0xe800_0000 | format << 19 | (op & 7) << 16 | w0, soffset << 24 | (op >> 3) << 21 | 1 << 16 | 4 << 8]
}

fn element(buffer: &[u32], at: u64, bytes: u32) -> String {
    let byte = |k: u64| buffer.get(((at + k) / 4) as usize).map_or(0, |w| w >> (8 * ((at + k) % 4)) & 0xff);
    (0..u64::from(bytes)).rev().map(|k| format!("{:02x}", byte(k))).collect()
}

fn check_load(
    case: &Case,
    form: &str,
    format: u32,
    vsharp_format: u32,
    access: &[u32],
    shown: &[u8],
    waves: &[bool],
    inputs: &[Input],
    memory: Memory,
) {
    let bytes = element_bytes(format);
    let (sgprs, mut vgprs) = case.registers(format, vsharp_format);
    vgprs.extend(shown.iter().map(|&r| (r, held(r))));
    let at = u64::from(case.index) * u64::from((case.stride)(bytes))
        + u64::from(case.voffset.wrapping_add(u32::from(case.offset)).wrapping_add(case.soffset.unwrap_or(0)));
    for &wave64 in waves {
        let code = around(&sgprs, &vgprs, case.exec, access, shown, wave64);
        let module = translate_on(&code, wave64, memory);
        let program = Program::new(&code, wave64).unwrap().with_vgprs(32);
        for (round, input) in inputs.iter().take(if case.inside { ROUNDS } else { 1 }).enumerate() {
            let r = run_on(&module, &program, input, memory);
            for (k, &reg) in shown.iter().enumerate() {
                check(r.v[usize::from(reg)], r.out[k], || {
                    format!(
                        "{form} format {format}, {} sel={:?} (wave{}), round {round}: v{reg}, element {}",
                        case.what, case.sel, if wave64 { 64 } else { 32 }, element(&input.words, at, bytes)
                    )
                });
            }
        }
    }
}

/// Every numeric type, every element layout once, and the formats that are none.
const REPRESENTATIVE_FORMATS: [u32; 21] = [0, 1, 2, 3, 4, 5, 6, 13, 22, 29, 36, 38, 45, 50, 61, 64, 71, 74, 77, 78, 79];

#[test]
fn tbuffer_loads_follow_the_interpreter() {
    let inputs = load_inputs();
    std::thread::scope(|s| {
        let inputs = &inputs;
        for (op, form) in [
            (0, "tbuffer_load_format_x"),
            (1, "tbuffer_load_format_xy"),
            (2, "tbuffer_load_format_xyz"),
            (3, "tbuffer_load_format_xyzw"),
        ] {
            s.spawn(move || {
                for format in REPRESENTATIVE_FORMATS {
                    let vsharp = (format * 7 + 3) % 78;
                    for (i, c) in typed_cases().iter().enumerate() {
                        check_load(c, form, format, vsharp, &mtbuf_load(op, format, c), &[4, 5, 6, 7, 8], waves(i, c), inputs, Memory::Identity);
                    }
                }
            });
        }
    });
}

/// On the arena a load is made whatever its guard says and its result chosen after: what lies
/// out of range, or under a lane that is off, must not come through.
#[test]
fn buffer_loads_follow_the_interpreter_on_the_arena() {
    // The identity tests cover the format/selector matrix. Exercise each width on the
    // arena with a live, out-of-range or masked lane, without multiplying those matrices.
    let value = words_of(2);
    let inputs = [Input::new((0..WORDS).map(|k| value(k, 0)).collect())];
    let inside = case("inside", 1, |e| e, |_| 8, 3);
    let past = outside(case("at NUM_RECORDS", 1, |e| e, |_| 8, 8));
    let off = outside(Case { exec: Exec::Off, ..case("masked", 1, |e| e, |_| 8, 3) });
    let reversed = Case { sel: [7, 6, 5, 4], ..case("reversed", 1, |e| e, |_| 8, 1) };
    let shown = &[4, 5, 6, 7, 8];
    for (format, c) in [(0, &inside), (1, &inside), (13, &past), (22, &off), (36, &inside),
                        (50, &reversed), (64, &past), (74, &inside), (77, &reversed)] {
        let op = if c.sel == XYZW && format < 36 { 0 } else { 3 };
        let name = if op == 0 { "x" } else { "xyzw" };
        check_load(c, name, format, (format * 7 + 3) % 78, &mtbuf_load(op, format, c), shown, &[true], &inputs, Memory::Arena);
        check_load(c, name, format, format, &mubuf(op, c), shown, &[false], &inputs, Memory::Arena);
    }
    for (op, name) in [(8, "ubyte"), (9, "sbyte"), (10, "ushort"), (11, "sshort"), (12, "dword"),
                       (13, "dwordx2"), (15, "dwordx3"), (14, "dwordx4")] {
        for c in [&inside, &past, &off] {
            check_load(c, name, 13, 13, &mubuf(op, c), shown, &[true], &inputs, Memory::Arena);
        }
    }
}

/// `buffer_store_format_*` v[4:...], v0 / v[0:1], s[4:7], soffset: the format is the V#'s.
fn mubuf(op: u32, case: &Case) -> Vec<u32> {
    let (w0, soffset) = case.bits();
    vec![0xe000_0000 | (op & 0x7f) << 18 | (op >> 7) << 25 | w0, soffset << 24 | 1 << 16 | 4 << 8]
}

const UNTOUCHED: u32 = 0xa5a5_a5a5;

fn buffer_store(op: u32, form: &str, n: usize, formats: &[u32], target: Target) {
    let value = words_of(2);
    let before = Input::new(vec![UNTOUCHED; WORDS]);
    for &format in formats {
        for (c, case) in typed_cases().into_iter().enumerate() {
            let (sgprs, vgprs) = case.registers(format, format);
            let shown = [4, 5, 6, 7, 8];
            for &wave64 in waves(c, &case) {
                for round in 0..if case.inside { ROUNDS } else { 1 } {
                    let data: [u32; 4] = std::array::from_fn(|k| value(13 * format as usize + 5 * c + k, round));
                    let mut vgprs = vgprs.clone();
                    vgprs.extend((4..8).zip(data.iter().copied()));
                    vgprs.push((8, held(8)));
                    let code = around(&sgprs, &vgprs, case.exec, &mubuf(op, &case), &shown, wave64);
                    let module = translate(&code, wave64, target);
                    let program = Program::new(&code, wave64).unwrap().with_vgprs(32);
                    let r = run_on(&module, &program, &before, Memory::Identity);
                    let what = |at: String| {
                        let given: Vec<String> = data[..n].iter().map(|w| format!("{w:08x}")).collect();
                        format!("{form} format {format}, {} (wave{}), stores {}: {at}", case.what, if wave64 { 64 } else { 32 }, given.join(" "))
                    };
                    for (k, &reg) in shown.iter().enumerate() {
                        check(r.v[usize::from(reg)], r.out[k], || what(format!("v{reg}")));
                    }
                    let range = BASE..BASE + 4 * WORDS as u64;
                    let mut written = r.writes.range(range.clone()).map(|(&at, _)| at & !3);
                    let span = written.next().map(|first| first..=written.next_back().unwrap_or(first));
                    for (&at, &word) in &r.memory {
                        if !range.contains(&at) {
                            continue;
                        }
                        if word == UNTOUCHED && r.undefined.is_empty()
                            && !span.as_ref().is_some_and(|span| span.contains(&at))
                        {
                            continue;
                        }
                        for (b, byte) in word.to_le_bytes().into_iter().enumerate() {
                            let addr = at + b as u64;
                            let &(want, taint, _) = r.writes.get(&addr).unwrap_or(&(UNTOUCHED as u8, 0, 0));
                            check((want.into(), taint), (byte.into(), r.undefined.contains(&addr)), || {
                                what(format!("buffer byte {}", addr - BASE))
                            });
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn buffer_format_stores_follow_the_interpreter() {
    buffer_format_stores_follow(Target::default());
}

fn buffer_format_stores_follow(target: Target) {
    std::thread::scope(|s| {
        for (op, form, channels) in [
            (4, "buffer_store_format_x", 1),
            (5, "buffer_store_format_xy", 2),
            (6, "buffer_store_format_xyz", 3),
        ] {
            s.spawn(move || buffer_store(op, form, channels, &REPRESENTATIVE_FORMATS, target));
        }
    });
}

/// A float channel of a typed store narrows toward zero, as the console's does, on a host whose
/// `PackHalf2x16` rounds to nearest (NVIDIA's) too.
#[test]
fn typed_stores_narrow_floats_toward_zero_where_pack_half_rounds_to_nearest() {
    buffer_format_stores_follow(pack_half_to_nearest());
}

#[test]
fn global_loads_on_the_arena_keep_the_destination_of_a_lane_that_is_off() {
    // global_load_dword, _ubyte, _sshort v4, v[2:3], off
    for (form, op) in [("global_load_dword", 0xdc30_8000u32), ("global_load_ubyte", 0xdc20_8000), ("global_load_sshort", 0xdc2c_8000)] {
        for exec in [Exec::All, Exec::Lane0, Exec::Off] {
            for wave64 in [false, true] {
                let vgprs = [(2, BASE as u32), (3, (BASE >> 32) as u32), (4, held(4))];
                let code = around(&[], &vgprs, exec, &[op, 0x047d_0002], &[4], wave64);
                let module = translate_on(&code, wave64, Memory::Arena);
                let program = Program::new(&code, wave64).unwrap().with_vgprs(32);
                let run = run_on(&module, &program, &Input::new(vec![0x8765_f0e1]), Memory::Arena);
                assert_eq!(run.out[0], (run.v[4].0, false), "{form}, {exec:?}, wave64 {wave64}");
            }
        }
    }
}

/// On the arena every load is made, kept or not. One the title keeps is at the element's own address,
/// as on `main`: a byte or short of its own size, dwords one at a time or the whole element at once;
/// every other is of an access placed at title address 0, the arena's start, aligned for every size.
/// Elements here sit at odd and half-aligned offsets, in range and not, with the lane on and off.
#[test]
fn loads_on_the_arena_are_the_elements_own_or_at_title_address_zero() {
    let odd = |_| 3;
    let cases = [
        Case { idxen: false, offen: true, voffset: 2, ..case("raw, in range at offset 2", 3, odd, |_| 64, 0) },
        Case { idxen: false, offen: true, voffset: 3, ..case("raw, in range at offset 3", 3, odd, |_| 64, 0) },
        Case { idxen: false, offen: true, voffset: 7, ..case("raw, the last byte of an 8-byte buffer", 3, odd, |_| 8, 0) },
        Case { idxen: false, offen: true, voffset: 17, ..case("raw, out of range at an odd offset", 3, odd, |_| 16, 0) },
        Case { idxen: false, offen: true, voffset: 3, exec: Exec::Off, ..case("raw, in range, the lane off", 3, odd, |_| 64, 0) },
        case("by index past NUM_RECORDS, an odd stride", 1, odd, |_| 8, 9),
    ];
    // (form, access, bytes of the element: None for the format's)
    type Access = fn(u32, &Case) -> (Vec<u32>, u32);
    let forms: [(&str, Access, Option<u32>); 7] = [
        ("buffer_load_ubyte", |f, c| (mubuf(0x08, c), f), Some(1)),
        ("buffer_load_ushort", |f, c| (mubuf(0x0a, c), f), Some(2)),
        ("buffer_load_sshort", |f, c| (mubuf(0x0b, c), f), Some(2)),
        ("buffer_load_dword", |f, c| (mubuf(0x0c, c), f), Some(4)),
        ("buffer_load_dwordx2", |f, c| (mubuf(0x0d, c), f), Some(8)),
        ("buffer_load_format_x", |f, c| (mubuf(0x00, c), f), None),
        ("tbuffer_load_format_x", |f, c| (mtbuf_load(0, f, c), 0), None),
    ];
    let mut wrong = Vec::new();
    for (form, access, size) in &forms {
        // Raw widths come from the opcode. Vary the format only for formatted loads.
        let formats: &[u32] = if size.is_some() { &[22] } else { &[1, 13, 22, 64, 74, 77] };
        for &format in formats {
            let e = element_bytes(format);
            let bytes = size.unwrap_or(e);
            // Check a half-aligned and an indexed address once per path; every width
            // still covers the odd address, last byte, out-of-range and masked lane.
            for (i, case) in cases.iter().enumerate() {
                if (i == 0 || i == 5) && format != 22 { continue; }
                let (access, vsharp_format) = access(format, case);
                let (sgprs, mut vgprs) = case.registers(format, vsharp_format);
                vgprs.extend((4..=8).map(|r| (r, held(r))));
                let code = around(&sgprs, &vgprs, case.exec, &access, &[4], false);
                let module = translate_on(&code, false, Memory::Arena);
                let at = BASE + u64::from(case.index) * u64::from((case.stride)(e)) + u64::from(case.voffset);
                let records = u64::from((case.records)(e));
                let kept = case.exec != Exec::Off
                    && if case.idxen { u64::from(case.index) < records } else { u64::from(case.voffset) + u64::from(bytes) <= records };
                let own: Vec<(u64, u64)> = match (kept, bytes) {
                    (false, _) => vec![],
                    (true, 1 | 2) => vec![(at, u64::from(bytes))],
                    (true, _) => (0..u64::from(bytes) / 4).map(|k| (at + 4 * k, 4)).chain([(at, u64::from(bytes))]).collect(),
                };
                EVAL_LOADS.set(Some(Vec::new()));
                let mut mem = HashMap::new();
                EVAL_SPACE.set(ARENA);
                eval_spirv_lane0_traced(&module, &mut mem);
                EVAL_SPACE.set(0);
                let loads = EVAL_LOADS.take().unwrap();
                let stray: Vec<String> = loads
                    .iter()
                    // an access placed at title address 0 reads its dwords from there on
                    .filter(|&&(addr, n)| !(addr + n <= 16 && addr % n == 0) && !own.contains(&(addr, n)))
                    .map(|(addr, n)| format!("{n} bytes at {addr:#x}"))
                    .collect();
                if !stray.is_empty() {
                    wrong.push(format!("{form} format {format}, {}: {}", case.what, stray.join(", ")));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} accesses load elsewhere:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn only_whole_buffer_elements_rebase_as_a_span_at_the_arena_end() {
    let case = case("last dword", 3, |_| 0, |_| 8, 0);
    let (mut sgprs, vgprs) = case.registers(62, 62); // 32_32_UINT
    sgprs[0].1 = (ARENA - 4) as u32;
    sgprs[1].1 = ((ARENA - 4) >> 32) as u32;
    // buffer_load_dwordx2 and buffer_load_format_xy
    for (op, bytes, expected) in [(0x0d, 8, [1, 2]), (0x01, 8, [1, 2]), (0x0d, 4, [9, 0])] {
        sgprs[2].1 = bytes;
        let code = around(&sgprs, &vgprs, Exec::All, &mubuf(op, &case), &[4, 5], false);
        let module = translate_on(&code, false, Memory::Arena);
        let mut mem = HashMap::from([(ARENA - 4, 9), (0, 1), (4, 2)]);
        EVAL_SPACE.set(ARENA);
        eval_spirv_lane0(&module, &mut mem);
        EVAL_SPACE.set(0);
        assert_eq!([mem[&OUT], mem[&(OUT + 4)]], expected, "op {op:#x}, {bytes} bytes");
    }
}

#[test]
fn buffer_load_with_dynamic_oob_select_disabled_skips_offset_end_check() {
    // Arrange: load V# dynamically via s_load_dwordx4 so `known.oob_select` is None and
    // `guards` (called for multi-word raw loads) emits the runtime `checks_offset` select.
    // OOB_SELECT=2 (disabled) sets `checks_offset = false` and `limit = u32::MAX`; with
    // `voffset = u32::MAX - 7`, `limit - byte_off == 7 < 8`, so word 1 of `buffer_load_dwordx2`
    // must still succeed when `checks_offset` is false.
    const DESC: u64 = 0x1000_0000;
    const TARGET: u64 = 0x2_0000_0000;
    const VOFF: u32 = 0xffff_fff8;
    let base_va = TARGET - u64::from(VOFF);
    let mem = HashMap::from([
        (DESC, base_va as u32),
        (DESC + 4, (base_va >> 32) as u32),
        (DESC + 8, 1),           // num_records > 0 so has_records is true
        (DESC + 12, 2u32 << 28), // OOB_SELECT = 2 (disabled)
        (TARGET, 0x1234_5678),
        (TARGET + 4, 0x9abc_def0),
    ]);
    // s_load_dwordx4 s[4:7], s[8:9], 0x0 (SMEM op 0x02, sdata=4/4=1, sbase=8/2=4)
    let load_vsharp = [0xF408_0104u32, 0xFA00_0000];
    let c = Case {
        idxen: false,
        offen: true,
        voffset: VOFF,
        ..case("dynamic oob_select=2 near u32::MAX", 2, |_| 0, |_| 1, 0)
    };
    let mut body = Vec::from(load_vsharp);
    body.extend(mubuf(0x0d, &c)); // buffer_load_dwordx2 v[4:5], v0, s[4:7], 0 offen
    let sgprs = [(8, DESC as u32), (9, (DESC >> 32) as u32)];
    let vgprs = [(0, VOFF), (4, held(4)), (5, held(5))];
    let code = around(&sgprs, &vgprs, Exec::All, &body, &[4, 5], false);

    // Act & Assert
    for memory in [Memory::Identity, Memory::Arena] {
        let mut run_mem = mem.clone();
        let module = translate_on(&code, false, memory);
        if memory == Memory::Arena {
            EVAL_SPACE.set(ARENA);
        }
        eval_spirv_lane0(&module, &mut run_mem);
        EVAL_SPACE.set(0);
        assert_eq!(
            [run_mem[&OUT], run_mem[&(OUT + 4)]],
            [0x1234_5678, 0x9abc_def0],
            "{memory:?}: buffer_load_dwordx2 with runtime OOB_SELECT=2 must not fail limit - byte_off < 8"
        );
    }
}

/// A global load in a lane that is off: where the planner declines the lane region (here, for a
/// probe point after the load), the load is made with the lane off. It is made at title address 0,
/// whatever the lane's address registers hold, and the lane's register keeps its value.
#[test]
fn a_global_load_in_a_lane_that_is_off_reads_at_title_address_zero() {
    use crate::spirv::{ComputeProbe, PROBE_REGS, Probe, ProbeGroup};
    // global_load_dword v4, v[2:3], off
    let load = [0xdc30_8000u32, 0x047d_0002];
    for exec in [Exec::Lane0, Exec::Off] {
        let vgprs = [(2, BASE as u32 + 3), (3, (BASE >> 32) as u32), (4, held(4))];
        let code = around(&[], &vgprs, exec, &load, &[4], false);
        let words: Vec<u32> = code.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let after = 4 * words.windows(2).position(|w| w == load).unwrap() as u32;
        let probe = ComputeProbe { ring: 0x3000_0000, after, group: ProbeGroup::Each([0, 0, 0]), regs: [None; PROBE_REGS] };
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            workgroup_size: [32, 1, 1],
            full_buffers: true,
            target: Target { descriptors: crate::spirv::Descriptors::Indexed, addresses: crate::spirv::Addresses::Rebased, ..Target::default() },
            probe: Some(Probe::Compute(probe)),
            ..ShaderOptions::default()
        };
        let module = translate_gfx10_to_spirv(&code, &opts).unwrap().words;
        // the word at BASE + 3, the probe's ring, the output, and title address 0
        let mut mem: HashMap<u64, u32> = [(BASE, 0x8765_f0e1), (BASE + 4, 0x4321_0000), (0, 0x0bad_0bad)].into_iter().collect();
        mem.extend((0..64u64).map(|k| (0x3000_0000 + 4 * k, 0)));
        mem.extend((0..OUT_WORDS as u64).map(|k| (OUT + 4 * k, 0xdead_beef)));
        EVAL_SPACE.set(ARENA);
        EVAL_LOADS.set(Some(Vec::new()));
        eval_spirv_lane0_traced(&module, &mut mem);
        let loads = EVAL_LOADS.take().unwrap();
        EVAL_SPACE.set(0);
        let (want_v4, want_loads) = match exec {
            Exec::Off => (held(4), vec![(0, 4)]),
            _ => (0x2100_0087, vec![(BASE + 3, 4)]),
        };
        assert_eq!(mem[&OUT], want_v4, "{exec:?}");
        assert!(loads.iter().all(|l| want_loads.contains(l) || l.0 >= 0x3000_0000), "{exec:?}: {loads:x?}");
    }
}

#[test]
fn buffer_load_format_x_follows_the_interpreter() {
    let inputs = load_inputs();
    for format in REPRESENTATIVE_FORMATS {
        let load = |c: &Case, waves: &[bool], inputs: &[Input]| {
            check_load(c, "buffer_load_format_x", format, format, &mubuf(0, c), &[4, 5, 6], waves, inputs, Memory::Identity);
        };
        for sel_x in 0..8 {
            let mut c = case("sel_x sweep", 0, |e| e, |_| 16, 1);
            c.sel = [sel_x, 5, 6, 7];
            load(&c, &[false], &inputs[..1]);
        }
        for (i, c) in typed_cases().iter().enumerate() {
            load(c, waves(i, c), &inputs);
        }
    }
}

#[test]
fn gfx10_format_channels_fit_inside_single_32bit_words() {
    for fmt in 0..=78u32 {
        let entry = super::super::mem::gfx10_format_entry(fmt);
        let widths = [entry & 0x3f, (entry >> 6) & 0x3f, (entry >> 12) & 0x3f, (entry >> 18) & 0x3f];
        let count = (entry >> 28) & 0x7;
        let total: u32 = widths.iter().sum();
        assert!(
            matches!(total, 0 | 8 | 16 | 32 | 64 | 96 | 128),
            "format {fmt}: unexpected total width {total}"
        );
        let mut offset = 0u32;
        for (c, &w) in widths.iter().enumerate() {
            if (c as u32) < count {
                assert!(w > 0, "format {fmt} ch {c}: zero width inside count");
                assert_eq!(
                    offset / 32,
                    (offset + w - 1) / 32,
                    "format {fmt} ch {c}: crosses 32-bit word boundary (offset={offset}, width={w})"
                );
            }
            offset += w;
        }
    }
}

#[test]
fn buffer_load_format_x_outlines_non_coherent_and_coherent_helpers() {
    use super::super::ops;
    let mut c = case("outlined", 0, |e| e, |_| 16, 0);
    c.idxen = true;
    let (sgprs, vgprs) = c.registers(77, 77);
    let mut load_non_glc = mubuf(0, &c);
    let mut load_glc = mubuf(0, &c);
    load_glc[0] |= 1 << 14; // GLC -> coherent
    // Include an inline multi-component dynamic load (`buffer_load_format_xy`) in the entry point
    // so the validator verifies `fmt_table_var` / `norm_inv_var` stay scoped per function.
    let mut load_xy = mubuf(1, &c);
    let mut access = Vec::new();
    access.append(&mut load_xy);
    access.append(&mut load_non_glc);
    access.append(&mut load_glc);
    let code = around(&sgprs, &vgprs, c.exec, &access, &[4], false);
    let target = super::super::Target {
        descriptors: super::super::Descriptors::Indexed,
        addresses: super::super::Addresses::Rebased,
        ..super::super::Target::default()
    };
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        full_buffers: true,
        target,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    super::assert_spirv_valid(&compiled.as_bytes());

    let mut names: HashMap<u32, String> = HashMap::new();
    let mut called: BTreeSet<u32> = BTreeSet::new();
    let mut defs: HashMap<u32, (u32, Vec<u32>)> = HashMap::new();
    let mut cur_fn: Option<u32> = None;
    let mut fn_phys_loads: HashMap<u32, Vec<(u32, u32)>> = HashMap::new();
    let mut fn_first_param: HashMap<u32, u32> = HashMap::new();
    let mut fn_blocks: HashMap<u32, usize> = HashMap::new();
    let mut fn_switches: HashMap<u32, usize> = HashMap::new();

    for (op, args) in spirv_ops(&compiled.words) {
        match op {
            ops::OP_NAME if args.len() >= 2 => {
                let bytes: Vec<u8> = args[1..]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .take_while(|&b| b != 0)
                    .collect();
                if let Ok(s) = String::from_utf8(bytes) {
                    names.insert(args[0], s);
                }
            }
            ops::OP_FUNCTION => {
                cur_fn = Some(args[1]);
            }
            ops::OP_FUNCTION_END => {
                cur_fn = None;
            }
            ops::OP_LABEL => {
                if let Some(f) = cur_fn {
                    *fn_blocks.entry(f).or_default() += 1;
                }
            }
            ops::OP_SWITCH => {
                if let Some(f) = cur_fn {
                    *fn_switches.entry(f).or_default() += 1;
                }
            }
            ops::OP_FUNCTION_PARAMETER => {
                if let Some(f) = cur_fn {
                    fn_first_param.entry(f).or_insert(args[1]);
                }
            }
            ops::OP_FUNCTION_CALL => {
                called.insert(args[2]);
            }
            ops::OP_LOAD => {
                defs.insert(args[1], (op, args[2..].to_vec()));
                if let Some(f) = cur_fn
                    && args.len() >= 4
                {
                    let mask = args[3];
                    if mask & ops::MEM_ACCESS_ALIGNED != 0 {
                        fn_phys_loads.entry(f).or_default().push((args[2], mask));
                    }
                }
            }
            ops::OP_ACCESS_CHAIN
            | ops::OP_CONVERT_U_TO_PTR
            | ops::OP_I_ADD
            | ops::OP_I_SUB
            | ops::OP_U_LESS_THAN_EQUAL
            | ops::OP_SELECT
            | ops::OP_U_CONVERT
            | ops::OP_SHIFT_RIGHT_LOGICAL
                if args.len() >= 2 =>
            {
                defs.insert(args[1], (op, args[2..].to_vec()));
            }
            _ => {}
        }
    }

    let plain_fn = names
        .iter()
        .find_map(|(&id, n)| (n == "formatted_load_x").then_some(id))
        .expect("missing formatted_load_x helper");
    let coh_fn = names
        .iter()
        .find_map(|(&id, n)| (n == "formatted_load_x_coherent").then_some(id))
        .expect("missing formatted_load_x_coherent helper");
    assert!(called.contains(&plain_fn), "formatted_load_x must be called");
    assert!(called.contains(&coh_fn), "formatted_load_x_coherent must be called");
    for (label, f) in [("formatted_load_x", plain_fn), ("formatted_load_x_coherent", coh_fn)] {
        assert_eq!(fn_blocks.get(&f).copied().unwrap_or(0), 1, "{label} should be a single block on Rebased");
        assert_eq!(fn_switches.get(&f).copied().unwrap_or(0), 0, "{label} should have no OpSwitch on Rebased");
    }

    let plain_loads = fn_phys_loads.get(&plain_fn).expect("plain helper loads");
    let coh_loads = fn_phys_loads.get(&coh_fn).expect("coherent helper loads");
    assert_eq!(plain_loads.len(), 3, "expected u8/u16/u32 loads in formatted_load_x");
    assert_eq!(coh_loads.len(), 3, "expected u8/u16/u32 loads in formatted_load_x_coherent");
    let coh_bits = ops::MEM_ACCESS_VOLATILE | ops::MEM_ACCESS_MAKE_POINTER_VISIBLE;
    assert!(
        plain_loads.iter().all(|&(_, mask)| mask & coh_bits == 0),
        "non-coherent helper must not set coherent/volatile memory operands"
    );
    assert!(
        coh_loads.iter().all(|&(_, mask)| mask & coh_bits != 0),
        "coherent helper must set coherent/volatile memory operands"
    );

    // Verify the 32/64/96/128-bit load rebases `elem_va` once against dynamic `bits >> 3` before
    // adding the selected word byte offset (preserving whole-element rebasing on straddling reads).
    let param_va = fn_first_param[&plain_fn];
    let has_whole_elem_rebase = plain_loads.iter().any(|&(ptr, _)| {
        let Some((ops::OP_ACCESS_CHAIN, ac)) = defs.get(&ptr) else { return false };
        let Some((ops::OP_CONVERT_U_TO_PTR, c2p)) = defs.get(&ac[0]) else { return false };
        let Some((ops::OP_I_ADD, add_arena)) = defs.get(&c2p[0]) else { return false };
        let Some((ops::OP_SELECT, sel_kept)) = defs.get(&add_arena[1]) else { return false };
        let Some((ops::OP_I_ADD, add_word)) = defs.get(&sel_kept[1]) else { return false };
        let Some((ops::OP_SELECT, sel)) = defs.get(&add_word[0]) else { return false };
        if sel[1] != param_va {
            return false;
        }
        let Some((ops::OP_U_LESS_THAN_EQUAL, ule)) = defs.get(&sel[0]) else { return false };
        if ule[0] != param_va {
            return false;
        }
        let Some((ops::OP_I_SUB, sub)) = defs.get(&ule[1]) else { return false };
        let Some((ops::OP_U_CONVERT, conv)) = defs.get(&sub[1]) else { return false };
        matches!(defs.get(&conv[0]), Some((ops::OP_SHIFT_RIGHT_LOGICAL, _)))
    });
    assert!(
        has_whole_elem_rebase,
        "32/64/96/128-bit arm must rebase elem_va against dynamic bits >> 3 before adding word offset"
    );
}

#[test]
fn buffer_load_format_x_d16_and_normalized_values() {
    let mut buffer = vec![0u32; WORDS];
    // Element 0 at BASE:
    // word 0 = 0xFF80_0040 (bytes: 0x40, 0x00, 0x80, 0xFF; half0=0x0040, half1=0xFF80; f16 1.0=0x3c00, 2.0=0x4000)
    // word 1 = 0xCAFE_BABE
    buffer[0] = 0xFF80_0040;
    buffer[1] = 0xCAFE_BABE;
    // Element 1 at BASE + 16: word 4 = 0x4000_3c00 (f16 X=1.0, Y=2.0), word 5 = 0x8000_7FFF (snorm16 X=+1.0, Y=-1.0)
    buffer[4] = 0x4000_3C00;
    buffer[5] = 0x8000_7FFF;

    let run_one = |op: u32, fmt: u32, sel_x: u32, idx: u32, stride_override: Option<u32>| -> u32 {
        let mut c = case("direct", 0, |e| e, |_| 16, idx);
        c.idxen = true;
        c.sel = [sel_x, 5, 6, 7];
        let (mut sgprs, mut vgprs) = c.registers(fmt, fmt);
        if let Some(st) = stride_override {
            sgprs[1].1 = (BASE >> 32) as u32 | (st << 16);
        }
        vgprs.push((4, held(4)));
        let code = around(&sgprs, &vgprs, c.exec, &mubuf(op, &c), &[4], false);
        let module = translate(&code, false, Target::default());
        super::assert_spirv_valid(&module.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>());
        let mut mem: HashMap<u64, u32> = HashMap::new();
        for (k, &w) in buffer.iter().enumerate() {
            mem.insert(BASE + 4 * k as u64, w);
        }
        mem.insert(OUT, 0xdead_beef);
        eval_spirv_lane0(&module, &mut mem);
        mem[&OUT]
    };

    // 8_8_8_8_UNORM (fmt 56), channel W (sel=7) = 0xFF -> 1.0f32
    assert_eq!(run_one(0, 56, 7, 0, None), 1.0f32.to_bits());
    // 16_16_SNORM (fmt 24) at BASE+20 (word 5 = 0x8000_7FFF), channel Y (sel=5) = -32768 -> -1.0f32
    assert_eq!(run_one(0, 24, 5, 5, Some(4)), (-1.0f32).to_bits());
    // 32_32_UINT (fmt 62), channel Y (sel=5) -> word 1 = 0xCAFE_BABE
    assert_eq!(run_one(0, 62, 5, 0, None), 0xCAFE_BABE);
    // buffer_load_format_d16_x (op 0x80): explicit SEL_1 -> f16 1.0 (0x3c00) on float, 1 on uint
    assert_eq!(run_one(0x80, 22, 1, 0, None) & 0xffff, 0x3C00);
    assert_eq!(run_one(0x80, 20, 1, 0, None) & 0xffff, 1);
    // buffer_load_format_d16_x: missing W (sel=7) on 2-channel 16_16_FLOAT (fmt 29) & 16_16_UINT (fmt 27)
    assert_eq!(run_one(0x80, 29, 7, 0, None) & 0xffff, 0x3C00);
    assert_eq!(run_one(0x80, 27, 7, 0, None) & 0xffff, 1);
    // buffer_load_format_d16_x: 16_16_FLOAT (fmt 29) at BASE+16 (word 4 = 0x4000_3C00), channel Y -> f16 2.0 (0x4000)
    assert_eq!(run_one(0x80, 29, 5, 4, Some(4)) & 0xffff, 0x4000);
}
