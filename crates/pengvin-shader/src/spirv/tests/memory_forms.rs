use std::collections::BTreeMap;

use super::*;
use crate::gfx10::exec::{APPROX, Host, Machine, OPAQUE, Program, Wave};

const BASE: u64 = 0x1000_0000;
const WORDS: usize = 512;
const OUT: u64 = 0x2000_0000;
const OUT_WORDS: usize = 8;
const OUT_VGPR: u8 = 30;

/// Words that reach the edges of every typed conversion: the same words as pengvin-gpu's
/// `vk::instructions::typed_pool` (pengvin-gpu's suite), which this crate cannot reach.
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

fn translate(code: &[u8], wave64: bool) -> Vec<u32> {
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64,
        workgroup_size: [if wave64 { 64 } else { 32 }, 1, 1],
        full_buffers: true,
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(code, &opts).unwrap();
    assert!(!compiled.uses_raw_desc, "the full translation");
    compiled.words
}

struct Regions(Vec<(u64, Vec<u8>)>);

impl Host for Regions {
    fn read(&mut self, at: u64, out: &mut [u8]) -> bool {
        self.0.iter().any(|(base, bytes)| {
            let Some(from) = at.checked_sub(*base).and_then(|n| usize::try_from(n).ok()) else { return false };
            let Some(src) = from.checked_add(out.len()).and_then(|end| bytes.get(from..end)) else { return false };
            out.copy_from_slice(src);
            true
        })
    }
}

struct Run {
    out: [(u32, bool); OUT_WORDS],
    buffer: Vec<u8>,
    undefined: BTreeSet<u64>,
    v: Vec<(u32, u8)>,
    writes: BTreeMap<u64, (u8, u8)>,
}

fn run(module: &[u32], code: &[u8], wave64: bool, buffer: &[u32]) -> Run {
    let mut mem: HashMap<u64, u32> = HashMap::new();
    for (k, &w) in buffer.iter().enumerate() {
        mem.insert(BASE + 4 * k as u64, w);
    }
    for k in 0..OUT_WORDS as u64 {
        mem.insert(OUT + 4 * k, 0xdead_beef);
    }
    let undefined = eval_spirv_lane0_traced(module, &mut mem);
    let out = std::array::from_fn(|k| {
        let at = OUT + 4 * k as u64;
        (mem[&at], (at..at + 4).any(|b| undefined.contains(&b)))
    });
    let bytes: Vec<u8> = (0..buffer.len() as u64).flat_map(|k| mem[&(BASE + 4 * k)].to_le_bytes()).collect();

    let p = Program::new(code, wave64).unwrap().with_vgprs(32);
    let mut wave = Wave::new(0);
    // Lane 0 alone, as the evaluator runs it: no access reads another lane, and 63 lanes fewer
    // keep the suite fast. The program's own EXEC writes still turn the others on and off.
    wave.s[126] = 1;
    let mut host = Regions(vec![
        (BASE, buffer.iter().flat_map(|w| w.to_le_bytes()).collect()),
        (OUT, vec![0xef; 4 * OUT_WORDS]),
    ]);
    let mut cpu = Machine::new(&p, wave, &mut host);
    cpu.run().unwrap_or_else(|e| panic!("interpreter: {e}"));
    Run {
        out,
        buffer: bytes,
        undefined,
        v: (0..32).map(|r| (cpu.wave.v[r][0], cpu.wave.vt[r][0])).collect(),
        writes: cpu.fx.writes.iter().map(|(&at, &(byte, t, _))| (at, (byte, t))).collect(),
    }
}

#[derive(Default)]
struct Tally {
    rows: usize,
    compared: usize,
    kept: usize,
    approx: usize,
    opaque: usize,
    covered: BTreeSet<u32>,
    seen: BTreeSet<u32>,
    wrong: Vec<String>,
}

impl Tally {
    fn check(&mut self, format: u32, given: bool, (want, taint): (u32, u8), (got, undefined): (u32, bool), what: impl FnOnce() -> String) {
        self.seen.insert(format);
        if taint & OPAQUE != 0 {
            self.opaque += 1;
            return;
        }
        if taint & APPROX != 0 {
            self.approx += 1;
            return;
        }
        if given {
            self.compared += 1;
            self.covered.insert(format);
        } else {
            self.kept += 1;
        }
        if got != want || undefined {
            let host = if undefined { " (the host may give other bits)" } else { "" };
            self.wrong.push(format!("{}: translation {got:08x}{host}, interpreter {want:08x}", what()));
        }
    }

    fn summary(&self, form: &str) -> String {
        let skipped: Vec<u32> = self.seen.difference(&self.covered).copied().collect();
        format!(
            "{form}: {} rows, {} values given compared, {} kept compared, {} skipped APPROX, {} skipped OPAQUE; formats compared {}; formats with nothing given compared {skipped:?}; {} differ",
            self.rows, self.compared, self.kept, self.approx, self.opaque, self.covered.len(), self.wrong.len()
        )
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

fn typed_cases() -> Vec<Case> {
    let e = |e: u32| e;
    let eight = |_| 8;
    vec![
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
fn waves(case: &Case) -> &'static [bool] {
    if case.exec != Exec::All || case.what == typed_cases()[0].what { &[true, false] } else { &[true] }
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

fn tbuffer_load(op: u32, form: &str, n: usize, formats: &[u32]) -> Tally {
    let value = words_of(2);
    let mut tally = Tally::default();
    for &format in formats {
        let e = element_bytes(format);
        for case in typed_cases() {
            let (sgprs, mut vgprs) = case.registers(format, (format * 7 + 3) % 78);
            let shown: Vec<u8> = (4..=8).collect();
            vgprs.extend(shown.iter().map(|&r| (r, held(r))));
            let at = u64::from(case.index) * u64::from((case.stride)(e))
                + u64::from(case.voffset.wrapping_add(u32::from(case.offset)).wrapping_add(case.soffset.unwrap_or(0)));
            for &wave64 in waves(&case) {
                let code = around(&sgprs, &vgprs, case.exec, &mtbuf_load(op, format, &case), &shown, wave64);
                let module = translate(&code, wave64);
                for round in 0..if case.inside { ROUNDS } else { 1 } {
                    let buffer: Vec<u32> = (0..WORDS).map(|at| value(at, round)).collect();
                    let r = run(&module, &code, wave64, &buffer);
                    tally.rows += 1;
                    for (k, &reg) in shown.iter().enumerate() {
                        let what = || {
                            format!(
                                "{form} format {format}, {} (wave{}), round {round}: v{reg}{}, element {}",
                                case.what,
                                if wave64 { 64 } else { 32 },
                                if k < n { format!(" (channel {k})") } else { " (past the last channel)".into() },
                                element(&buffer, at, e)
                            )
                        };
                        let given = k < n && case.exec != Exec::Off;
                        tally.check(format, given, r.v[usize::from(reg)], r.out[k], what);
                    }
                }
            }
        }
    }
    tally
}

fn assert_follows(form: &str, tally: &Tally) {
    assert!(tally.wrong.is_empty(), "{}\n{}", tally.summary(form), tally.wrong.join("\n"));
}

/// Every numeric type, every element layout once, and the formats that are none.
const REPRESENTATIVE_FORMATS: [u32; 21] = [0, 1, 2, 3, 4, 5, 6, 13, 22, 29, 36, 38, 45, 50, 61, 64, 71, 74, 77, 78, 79];

#[test]
fn tbuffer_loads_follow_the_interpreter() {
    tbuffer_loads_follow(&REPRESENTATIVE_FORMATS);
}

fn tbuffer_loads_follow(formats: &[u32]) {
    std::thread::scope(|s| {
        for (op, form, channels) in [
            (0, "tbuffer_load_format_x", 1),
            (1, "tbuffer_load_format_xy", 2),
            (2, "tbuffer_load_format_xyz", 3),
            (3, "tbuffer_load_format_xyzw", 4),
        ] {
            s.spawn(move || assert_follows(form, &tbuffer_load(op, form, channels, formats)));
        }
    });
}

/// `buffer_store_format_*` v[4:...], v0 / v[0:1], s[4:7], soffset: the format is the V#'s.
fn mubuf(op: u32, case: &Case) -> Vec<u32> {
    let (w0, soffset) = case.bits();
    vec![0xe000_0000 | (op & 0x7f) << 18 | (op >> 7) << 25 | w0, soffset << 24 | 1 << 16 | 4 << 8]
}

const UNTOUCHED: u32 = 0xa5a5_a5a5;

fn buffer_store(op: u32, form: &str, n: usize, formats: &[u32]) -> Tally {
    let value = words_of(2);
    let mut tally = Tally::default();
    let before = vec![UNTOUCHED; WORDS];
    for &format in formats {
        for (c, case) in typed_cases().into_iter().enumerate() {
            let (sgprs, vgprs) = case.registers(format, format);
            let shown: Vec<u8> = (4..=8).collect();
            for &wave64 in waves(&case) {
                for round in 0..if case.inside { ROUNDS } else { 1 } {
                    let data: Vec<u32> = (0..4).map(|k| value(13 * format as usize + 5 * c + k, round)).collect();
                    let mut vgprs = vgprs.clone();
                    vgprs.extend((4..8).zip(data.iter().copied()));
                    vgprs.push((8, held(8)));
                    let code = around(&sgprs, &vgprs, case.exec, &mubuf(op, &case), &shown, wave64);
                    let module = translate(&code, wave64);
                    let r = run(&module, &code, wave64, &before);
                    tally.rows += 1;
                    let what = |at: String| {
                        let given: Vec<String> = data[..n].iter().map(|w| format!("{w:08x}")).collect();
                        format!("{form} format {format}, {} (wave{}), stores {}: {at}", case.what, if wave64 { 64 } else { 32 }, given.join(" "))
                    };
                    for (k, &reg) in shown.iter().enumerate() {
                        tally.check(format, false, r.v[usize::from(reg)], r.out[k], || what(format!("v{reg}")));
                    }
                    for (k, &byte) in r.buffer.iter().enumerate() {
                        let at = BASE + k as u64;
                        let undefined = r.undefined.contains(&at);
                        match r.writes.get(&at) {
                            Some(&(want, taint)) => {
                                tally.check(format, true, (u32::from(want), taint), (u32::from(byte), undefined), || what(format!("buffer byte {k}")));
                            }
                            None if u32::from(byte) == UNTOUCHED & 0xff && !undefined => tally.kept += 1,
                            None => tally.check(format, false, (UNTOUCHED & 0xff, 0), (u32::from(byte), undefined), || what(format!("buffer byte {k}"))),
                        }
                    }
                }
            }
        }
    }
    tally
}

#[test]
fn buffer_format_stores_follow_the_interpreter() {
    buffer_format_stores_follow(&REPRESENTATIVE_FORMATS);
}

fn buffer_format_stores_follow(formats: &[u32]) {
    std::thread::scope(|s| {
        for (op, form, channels) in [
            (4, "buffer_store_format_x", 1),
            (5, "buffer_store_format_xy", 2),
            (6, "buffer_store_format_xyz", 3),
        ] {
            s.spawn(move || assert_follows(form, &buffer_store(op, form, channels, formats)));
        }
    });
}
