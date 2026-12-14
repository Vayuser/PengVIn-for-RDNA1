//! A fixture is text. `#` starts a comment; every other line is a key and its values:
//!
//! ```text
//! program NAME              the rest of the line
//! wave64 false
//! vgprs 16                  as the console allocated them
//! float_mode 0xc0
//! rsrc1 0x40200041          COMPUTE_PGM_RSRC1 as the card runner sets it (bit 29: WGP mode)
//! rsrc2 0x8084              COMPUTE_PGM_RSRC2: user SGPRs, group ids, thread ids, LDS
//! threads 64 1 1            the thread group
//! groups 1024 1 1           the thread groups of the dispatch
//! user 00000000 00000010    the user SGPRs, at most 16 words
//! code 87                   then that many words, in hex
//! memory 0x1000001000 4096  a run of pages at its address, then its words in hex
//! zero 0x1000010000 65536   a run of pages that holds zeros
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::super::asm::{Arg, Mods, assemble, END};
use super::super::dispatch::{self, PAGE, Shadow};
use crate::gfx10::Encoding;
use crate::gfx10::exec::{FLOAT_MODE, OPAQUE, Program};
use crate::native::ComputeIo;
use crate::{ShaderOptions, ShaderStage, Target};

pub const MOST_USER_SGPRS: usize = 16;
pub const JOB_MAGIC: u32 = u32::from_le_bytes(*b"SPRG");
pub const JOB_VERSION: u32 = 1;
pub const MOST_DISPATCHES: u32 = 4096;
pub const STEPS: u64 = 1 << 26;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Whole {
    pub name: String,
    pub wave64: bool,
    pub vgprs: u16,
    pub float_mode: u8,
    pub rsrc1: u32,
    pub rsrc2: u32,
    pub threads: [u32; 3],
    pub groups: [u32; 3],
    pub user: Vec<u32>,
    pub code: Vec<u32>,
    pub memory: Vec<(u64, Vec<u8>)>,
}

/// COMPUTE_PGM_RSRC1 bit 29: a group's waves share a WGP (both CUs and their LDS), not one CU.
pub const WGP_MODE: u32 = 1 << 29;

/// COMPUTE_PGM_RSRC1 for `vgprs`: VGPR blocks, float mode, DX10_CLAMP and MEM_ORDERED as the card runner sets them.
/// WGP_MODE follows RADV (`radv_should_use_wgp_mode`, Mesa 26.3.1): only when the program has no LDS. A saved dispatch carries no console RSRC1, so this mode is not proven to be the console's.
pub fn rsrc1(vgprs: u16, float_mode: u8, wave64: bool, rsrc2: u32) -> u32 {
    let granule = if wave64 { 4 } else { 8 };
    let blocks = u32::from(vgprs.max(1)).div_ceil(granule) - 1;
    let wgp = if (ComputeIo { rsrc2, threads: [1, 1, 1] }).lds_bytes() == 0 { WGP_MODE } else { 0 };
    blocks | u32::from(float_mode) << 12 | 1 << 21 | wgp | 1 << 30
}

/// What the interpreter leaves in the fixture's memory: every run's bytes after the dispatch, in
/// the fixture's order, and for each byte 0 (not written), 1 (written, known) or 2 (written, but
/// what the interpreter knows of it is a stand-in, as after an image instruction).
pub struct Expected {
    pub after: Vec<u8>,
    pub mask: Vec<u8>,
    pub waves: u32,
    pub steps: u64,
}

pub const UNTOUCHED: u8 = 0;
pub const KNOWN: u8 = 1;
pub const UNKNOWN: u8 = 2;

impl Whole {
    pub fn io(&self) -> ComputeIo {
        ComputeIo { rsrc2: self.rsrc2, threads: self.threads }
    }

    pub fn push(&self) -> [u32; 64] {
        let mut push = [0u32; 64];
        push[..self.user.len()].copy_from_slice(&self.user);
        push
    }

    pub fn code_bytes(&self) -> Vec<u8> {
        self.code.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    pub fn program(&self) -> Result<Program, String> {
        Program::new(&self.code_bytes(), self.wave64)
            .map(|p| p.starting(self.float_mode).with_vgprs(self.vgprs))
            .map_err(|e| format!("the words do not decode: {e:?}"))
    }

    pub fn options(&self, target: Target) -> ShaderOptions {
        let io = self.io();
        ShaderOptions {
            stage: ShaderStage::Compute,
            wave64: self.wave64,
            vgprs: self.vgprs,
            float_mode: self.float_mode,
            workgroup_size: self.threads.map(|t| t.max(1)),
            lds_bytes: io.lds_bytes(),
            user_sgpr_count: io.user_sgprs().min(32),
            compute_rsrc2: self.rsrc2,
            target,
            ..ShaderOptions::default()
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.memory.iter().map(|r| r.1.len()).sum()
    }

    pub fn refusals(&self) -> Vec<String> {
        let mut out = Vec::new();
        let io = self.io();
        if usize::from(io.user_sgprs()) != self.user.len() {
            out.push(format!("rsrc2 says {} user SGPRs, the fixture has {}", io.user_sgprs(), self.user.len()));
        }
        if self.user.len() > MOST_USER_SGPRS {
            out.push(format!("{} user SGPRs: a gfx10 compute dispatch sets at most {MOST_USER_SGPRS}", self.user.len()));
        }
        if self.rsrc2 & 1 != 0 {
            out.push("scratch is enabled (rsrc2 bit 0): the card runner sets up no scratch ring".into());
        }
        if self.rsrc2 >> 6 & 1 != 0 {
            out.push("a trap handler is asked for (rsrc2 bit 6): the card runner has none".into());
        }
        if self.threads.contains(&0) || self.groups.contains(&0) {
            out.push(format!("an empty dispatch: threads {:?}, groups {:?}", self.threads, self.groups));
        }
        if io.lds_bytes() > 64 << 10 {
            out.push(format!("{} bytes of LDS: a thread group has at most 64 KiB", io.lds_bytes()));
        }
        let mut last_end = 0u64;
        for (at, bytes) in &self.memory {
            if at % PAGE as u64 != 0 || bytes.is_empty() || bytes.len() % PAGE != 0 {
                out.push(format!("memory at {at:#x} of {} bytes is not whole pages", bytes.len()));
            }
            if *at < last_end {
                out.push(format!("memory at {at:#x} overlaps or comes before the run ahead of it"));
            }
            last_end = at + bytes.len() as u64;
        }
        match self.program() {
            Err(e) => out.push(e),
            Ok(program) => {
                let images = program.insts.iter().filter(|i| i.encoding == Encoding::Mimg).count();
                if images > 0 {
                    out.push(format!(
                        "{images} image instructions: the capture holds no texels for the card to read, and the interpreter stands in for them with hashes"
                    ));
                }
            }
        }
        out
    }

    pub fn expect(&self, steps: u64) -> Result<Expected, String> {
        let program = self.program()?;
        let pages: BTreeMap<u64, &[u8]> = self
            .memory
            .iter()
            .flat_map(|(at, bytes)| bytes.as_chunks::<PAGE>().0.iter().enumerate().map(move |(k, p)| (at + (k * PAGE) as u64, p.as_slice())))
            .collect();
        let mut shadow = Shadow::new(|at, out: &mut [u8]| match pages.get(&at) {
            Some(page) => {
                out.copy_from_slice(&page[..out.len()]);
                true
            }
            None => false,
        });
        let ran = dispatch::Dispatch::new(&program, &self.io(), &self.push()).run(self.groups, &mut shadow, steps);
        if let Some(stuck) = &ran.stuck {
            return Err(format!("the interpreter stops in group {:?} wave {}: {}", stuck.group, stuck.wave, stuck.trap));
        }
        let mut after = Vec::with_capacity(self.memory_bytes());
        let mut mask = Vec::with_capacity(self.memory_bytes());
        for (at, bytes) in &self.memory {
            for (k, page) in bytes.as_chunks::<PAGE>().0.iter().enumerate() {
                let address = at + (k * PAGE) as u64;
                match shadow.written.get(&address) {
                    None => {
                        after.extend_from_slice(page);
                        mask.extend(std::iter::repeat_n(UNTOUCHED, PAGE));
                    }
                    Some(w) => {
                        for b in 0..PAGE {
                            if !w.has(b) {
                                after.push(page[b]);
                                mask.push(UNTOUCHED);
                            } else if w.taint[b] & OPAQUE != 0 {
                                after.push(page[b]);
                                mask.push(UNKNOWN);
                            } else {
                                after.push(w.bytes[b]);
                                mask.push(KNOWN);
                            }
                        }
                    }
                }
            }
        }
        let outside = shadow.written.keys().filter(|p| !pages.contains_key(p)).count();
        if outside > 0 {
            return Err(format!("the interpreter writes {outside} pages the fixture does not hold"));
        }
        Ok(Expected { after, mask, waves: ran.waves, steps: ran.steps })
    }

    /// The fixture as a job for the card runner's dispatch: `warmup` untimed dispatches and `iters` timed
    /// ones after the first, whose memory the runner writes out. Little-endian words: the magic,
    /// the version, rsrc1, rsrc2, rsrc3, wave64, threads (3), groups (3), the user SGPR count and
    /// 16 user words, warmup, iters, the code's words, the runs; then the code; then each run's
    /// address and length (two 64-bit words each) and bytes.
    pub fn job(&self, warmup: u32, iters: u32) -> Result<Vec<u8>, String> {
        if let Some(why) = self.refusals().into_iter().next() {
            return Err(why);
        }
        if iters == 0 || warmup.checked_add(iters).is_none_or(|n| n > MOST_DISPATCHES) {
            return Err(format!("1 to {MOST_DISPATCHES} dispatches a job, warm-up included: {warmup} + {iters}"));
        }
        let mut user = [0u32; MOST_USER_SGPRS];
        user[..self.user.len()].copy_from_slice(&self.user);
        let mut words = vec![JOB_MAGIC, JOB_VERSION, self.rsrc1, self.rsrc2, 0, u32::from(self.wave64)];
        words.extend(self.threads);
        words.extend(self.groups);
        words.push(self.user.len() as u32);
        words.extend(user);
        words.extend([warmup, iters, self.code.len() as u32, self.memory.len() as u32]);
        words.extend(&self.code);
        let mut out: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        for (at, bytes) in &self.memory {
            out.extend(at.to_le_bytes());
            out.extend((bytes.len() as u64).to_le_bytes());
            out.extend(bytes);
        }
        Ok(out)
    }

    pub fn text(&self) -> String {
        let mut t = String::new();
        let _ = writeln!(t, "program {}", self.name);
        let _ = writeln!(t, "wave64 {}", self.wave64);
        let _ = writeln!(t, "vgprs {}", self.vgprs);
        let _ = writeln!(t, "float_mode {:#x}", self.float_mode);
        let _ = writeln!(t, "rsrc1 {:#x}", self.rsrc1);
        let _ = writeln!(t, "rsrc2 {:#x}", self.rsrc2);
        let [x, y, z] = self.threads;
        let _ = writeln!(t, "threads {x} {y} {z}");
        let [x, y, z] = self.groups;
        let _ = writeln!(t, "groups {x} {y} {z}");
        let _ = writeln!(t, "user{}", self.user.iter().map(|w| format!(" {w:08x}")).collect::<String>());
        let _ = writeln!(t, "code {}", self.code.len());
        hex(&mut t, &self.code);
        for (at, bytes) in &self.memory {
            if bytes.iter().all(|&b| b == 0) {
                let _ = writeln!(t, "zero {at:#x} {}", bytes.len());
            } else {
                let _ = writeln!(t, "memory {at:#x} {}", bytes.len());
                let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
                hex(&mut t, &words);
            }
        }
        t
    }

    pub fn parse(text: &str) -> Result<Whole, String> {
        let mut lines = text
            .lines()
            .enumerate()
            .map(|(n, l)| (n + 1, l.split('#').next().unwrap_or("").trim()))
            .filter(|(_, l)| !l.is_empty());
        let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
        let mut w = Whole {
            name: String::new(),
            wave64: false,
            vgprs: 0,
            float_mode: FLOAT_MODE,
            rsrc1: 0,
            rsrc2: 0,
            threads: [0; 3],
            groups: [0; 3],
            user: Vec::new(),
            code: Vec::new(),
            memory: Vec::new(),
        };
        while let Some((n, line)) = lines.next() {
            let (key, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(k, r)| (k, r.trim()));
            let bad = |what: &str| format!("line {n}: {what}: {line}");
            let values: Vec<&str> = rest.split_whitespace().collect();
            let one = |values: &[&str]| -> Result<u64, String> {
                match values {
                    [v] => number(v).ok_or_else(|| bad("not a number")),
                    _ => Err(bad("one value")),
                }
            };
            let three = |values: &[&str]| -> Result<[u32; 3], String> {
                let n: Vec<u32> = values.iter().filter_map(|v| number(v).and_then(|v| u32::try_from(v).ok())).collect();
                <[u32; 3]>::try_from(n).ok().ok_or_else(|| bad("three numbers"))
            };
            if key != "memory" && key != "zero" && seen.insert(key, n).is_some() {
                return Err(bad("given twice"));
            }
            match key {
                "program" => w.name = rest.to_owned(),
                "wave64" => {
                    w.wave64 = match rest {
                        "true" => true,
                        "false" => false,
                        _ => return Err(bad("true or false")),
                    }
                }
                "vgprs" => w.vgprs = u16::try_from(one(&values)?).ok().filter(|&v| v <= 256).ok_or_else(|| bad("0 to 256"))?,
                "float_mode" => w.float_mode = u8::try_from(one(&values)?).ok().ok_or_else(|| bad("one byte"))?,
                "rsrc1" => w.rsrc1 = u32::try_from(one(&values)?).ok().ok_or_else(|| bad("one word"))?,
                "rsrc2" => w.rsrc2 = u32::try_from(one(&values)?).ok().ok_or_else(|| bad("one word"))?,
                "threads" => w.threads = three(&values)?,
                "groups" => w.groups = three(&values)?,
                "user" => w.user = values.iter().map(|v| u32::from_str_radix(v, 16).map_err(|e| bad(&format!("words in hex: {e}")))).collect::<Result<_, _>>()?,
                "code" => {
                    let count = one(&values)? as usize;
                    w.code = take_words(&mut lines, count).map_err(|e| format!("`code` at line {n}: {e}"))?;
                }
                "memory" | "zero" => {
                    let [at, len] = values[..] else { return Err(bad("an address and a length")) };
                    let (at, len) = number(at).zip(number(len)).ok_or_else(|| bad("an address and a length"))?;
                    if len == 0 || len % PAGE as u64 != 0 || at % PAGE as u64 != 0 {
                        return Err(bad("whole pages"));
                    }
                    let bytes = if key == "zero" {
                        vec![0u8; len as usize]
                    } else {
                        take_words(&mut lines, len as usize / 4).map_err(|e| format!("`memory` at line {n}: {e}"))?.iter().flat_map(|w| w.to_le_bytes()).collect()
                    };
                    if let Some((last, b)) = w.memory.last()
                        && at < last + b.len() as u64
                    {
                        return Err(bad("runs go in address order and do not overlap"));
                    }
                    w.memory.push((at, bytes));
                }
                _ => return Err(bad("not a fixture key")),
            }
        }
        for key in ["program", "wave64", "vgprs", "rsrc1", "rsrc2", "threads", "groups", "code"] {
            if !seen.contains_key(key) {
                return Err(format!("no `{key}` line"));
            }
        }
        Ok(w)
    }
}

fn hex(t: &mut String, words: &[u32]) {
    for line in words.chunks(8) {
        let _ = writeln!(t, "{}", line.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" "));
    }
}

fn take_words<'a>(lines: &mut impl Iterator<Item = (usize, &'a str)>, count: usize) -> Result<Vec<u32>, String> {
    let mut words = Vec::with_capacity(count);
    while words.len() < count {
        let Some((n, line)) = lines.next() else {
            return Err(format!("{} of {count} words before the end", words.len()));
        };
        for token in line.split_whitespace() {
            if words.len() == count {
                return Err(format!("line {n} goes past the {count} words"));
            }
            words.push(u32::from_str_radix(token, 16).map_err(|e| format!("line {n}: `{token}` is not a word in hex: {e}"))?);
        }
    }
    Ok(words)
}

fn number(v: &str) -> Option<u64> {
    match v.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => v.parse().ok(),
    }
}

struct Asm {
    words: Vec<u32>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize)>,
}

impl Asm {
    fn label(&mut self) -> usize {
        self.labels.push(None);
        self.labels.len() - 1
    }

    fn bind(&mut self, label: usize) {
        self.labels[label] = Some(self.words.len());
    }

    fn op(&mut self, name: &str, dst: Option<Arg>, src: &[Arg]) {
        let words = assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("cannot assemble {name} {dst:?} {src:?}"));
        self.words.extend(words);
    }

    fn branch(&mut self, sopp: u32, label: usize) {
        self.fixups.push((self.words.len(), label));
        self.words.push(sopp);
    }

    fn finish(mut self) -> Vec<u32> {
        for (at, label) in self.fixups {
            let target = self.labels[label].expect("a bound label");
            let rel = i16::try_from(target as isize - at as isize - 1).expect("a branch within simm16");
            self.words[at] |= u32::from(rel as u16);
        }
        self.words.push(END);
        self.words
    }
}

const S_WAITCNT_ALL: u32 = 0xBF8C_0000;
const S_BARRIER: u32 = 0xBF8A_0000;
const S_BRANCH_SCC1: u32 = 0xBF85_0000;
const S_BRANCH_EXECZ: u32 = 0xBF88_0000;
const EXEC_LO: u8 = 126;
const VCC_LO: u8 = 106;

fn s_load_x8(dst: u8, base: u8, offset: u32) -> [u32; 2] {
    [0xF400_0000 | 3 << 18 | u32::from(dst) << 6 | u32::from(base / 2), 0x7D << 25 | offset]
}

fn global_load(dst: u8, offset: u8, base: u8) -> [u32; 2] {
    [0xDC00_8000 | 12 << 18, u32::from(dst) << 24 | u32::from(base) << 16 | u32::from(offset)]
}

fn global_store(offset: u8, data: u8, base: u8, imm: u16) -> [u32; 2] {
    [0xDC00_8000 | 28 << 18 | u32::from(imm & 0xFFF), u32::from(base) << 16 | u32::from(data) << 8 | u32::from(offset)]
}

/// Where the synthetic program's memory lies: in the Vulkan harness's identity space
/// (4 MiB to 2^37) and above the 4 GiB amdgpu gives the card runner's own buffers first.
pub const SYNTHETIC_TABLE: u64 = 0x10_0000_0000;
pub const SYNTHETIC_LUT: u64 = SYNTHETIC_TABLE + PAGE as u64;
pub const SYNTHETIC_OUT: u64 = 0x10_0001_0000;
const LUT_WORDS: u32 = 1024;

pub fn synthetic(groups: u32, turns: u32) -> Whole {
    assert!(groups > 0 && turns > 0, "the loop takes at least one turn");
    let mut a = Asm { words: Vec::new(), labels: Vec::new(), fixups: Vec::new() };
    let (turn, other, join) = (a.label(), a.label(), a.label());
    // s[4:5] LUT, s[6:7] output, s8 turns, s9 LUT mask, s10 seed, s11 scale.
    a.words.extend(s_load_x8(4, 0, 0));
    a.op("v_lshl_add_u32", Some(Arg::V(1)), &[Arg::S(2), Arg::Code(128 + 6), Arg::V(0)]);
    a.op("s_mov_b32", Some(Arg::S(14)), &[Arg::Lit(0x9E37_79B9)]);
    a.op("s_mov_b32", Some(Arg::S(15)), &[Arg::Lit(0x0002_545F)]);
    a.words.push(S_WAITCNT_ALL);
    a.op("v_mul_lo_u32", Some(Arg::V(2)), &[Arg::V(1), Arg::S(14)]);
    a.op("v_xor_b32", Some(Arg::V(2)), &[Arg::S(10), Arg::V(2)]);
    a.op("v_cvt_f32_u32", Some(Arg::V(3)), &[Arg::V(1)]);
    a.op("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(128)]);
    a.op("s_mov_b32", Some(Arg::S(12)), &[Arg::S(8)]);
    a.bind(turn);
    a.op("v_lshrrev_b32", Some(Arg::V(5)), &[Arg::Code(128 + 7), Arg::V(2)]);
    a.op("v_and_b32", Some(Arg::V(5)), &[Arg::S(9), Arg::V(5)]);
    a.op("v_lshlrev_b32", Some(Arg::V(5)), &[Arg::Code(128 + 2), Arg::V(5)]);
    a.words.extend(global_load(6, 5, 4));
    a.op("v_alignbit_b32", Some(Arg::V(7)), &[Arg::V(2), Arg::V(2), Arg::Code(128 + 13)]);
    a.op("v_mad_u32_u24", Some(Arg::V(8)), &[Arg::V(2), Arg::S(15), Arg::V(1)]);
    a.words.push(S_WAITCNT_ALL);
    a.op("v_xor_b32", Some(Arg::V(2)), &[Arg::V(6), Arg::V(7)]);
    a.op("v_add_nc_u32", Some(Arg::V(2)), &[Arg::V(8), Arg::V(2)]);
    a.op("v_and_b32", Some(Arg::V(9)), &[Arg::Code(128 + 1), Arg::V(2)]);
    a.op("v_cmp_eq_u32", None, &[Arg::Code(128), Arg::V(9)]);
    a.op("s_and_saveexec_b32", Some(Arg::S(13)), &[Arg::S(VCC_LO)]);
    a.branch(S_BRANCH_EXECZ, other);
    a.op("v_mul_lo_u32", Some(Arg::V(10)), &[Arg::V(4), Arg::Code(128 + 3)]);
    a.op("v_add_nc_u32", Some(Arg::V(4)), &[Arg::V(10), Arg::V(6)]);
    a.op("v_fma_f32", Some(Arg::V(3)), &[Arg::V(3), Arg::S(11), Arg::Code(242)]);
    a.bind(other);
    a.op("s_andn2_b32", Some(Arg::S(EXEC_LO)), &[Arg::S(13), Arg::S(EXEC_LO)]);
    a.branch(S_BRANCH_EXECZ, join);
    a.op("v_xor_b32", Some(Arg::V(4)), &[Arg::V(6), Arg::V(4)]);
    a.op("v_alignbit_b32", Some(Arg::V(4)), &[Arg::V(4), Arg::V(4), Arg::Code(128 + 5)]);
    a.op("v_mul_f32", Some(Arg::V(3)), &[Arg::S(11), Arg::V(3)]);
    a.op("v_add_f32", Some(Arg::V(3)), &[Arg::Code(240), Arg::V(3)]);
    a.bind(join);
    a.op("s_mov_b32", Some(Arg::S(EXEC_LO)), &[Arg::S(13)]);
    a.op("v_min_f32", Some(Arg::V(3)), &[Arg::Lit(0x4780_0000), Arg::V(3)]);
    a.op("s_sub_u32", Some(Arg::S(12)), &[Arg::S(12), Arg::Code(128 + 1)]);
    a.op("s_cmp_lg_u32", None, &[Arg::S(12), Arg::Code(128)]);
    a.branch(S_BRANCH_SCC1, turn);
    a.op("v_lshlrev_b32", Some(Arg::V(11)), &[Arg::Code(128 + 2), Arg::V(0)]);
    a.op("ds_write_b32", None, &[Arg::V(11), Arg::V(2)]);
    a.words.push(S_WAITCNT_ALL);
    a.words.push(S_BARRIER);
    a.op("v_add_nc_u32", Some(Arg::V(12)), &[Arg::Code(128 + 1), Arg::V(0)]);
    a.op("v_and_b32", Some(Arg::V(12)), &[Arg::Code(128 + 63), Arg::V(12)]);
    a.op("v_lshlrev_b32", Some(Arg::V(12)), &[Arg::Code(128 + 2), Arg::V(12)]);
    a.op("ds_read_b32", Some(Arg::V(13)), &[Arg::V(12)]);
    a.words.push(S_WAITCNT_ALL);
    a.op("v_xor_b32", Some(Arg::V(2)), &[Arg::V(13), Arg::V(2)]);
    a.op("v_lshlrev_b32", Some(Arg::V(14)), &[Arg::Code(128 + 3), Arg::V(1)]);
    a.words.extend(global_store(14, 2, 6, 0));
    a.op("v_xor_b32", Some(Arg::V(15)), &[Arg::V(3), Arg::V(4)]);
    a.words.extend(global_store(14, 15, 6, 4));
    let code = a.finish();

    let threads = 64u32;
    let mut table = vec![0u8; PAGE];
    let entries = [
        SYNTHETIC_LUT as u32,
        (SYNTHETIC_LUT >> 32) as u32,
        SYNTHETIC_OUT as u32,
        (SYNTHETIC_OUT >> 32) as u32,
        turns,
        LUT_WORDS - 1,
        0x5EED_1234,
        1.000_1f32.to_bits(),
    ];
    for (k, e) in entries.iter().enumerate() {
        table[4 * k..4 * k + 4].copy_from_slice(&e.to_le_bytes());
    }
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut lut = Vec::with_capacity(4 * LUT_WORDS as usize);
    for _ in 0..LUT_WORDS {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        lut.extend((state as u32).to_le_bytes());
    }
    let out_bytes = (groups as usize * threads as usize * 8).next_multiple_of(PAGE);
    let mut first = table;
    first.extend(lut);
    let rsrc2 = 2 << 1 | 1 << 7 | 1 << 15;
    let vgprs = 16;
    Whole {
        name: format!("synthetic-walk, {groups} groups of {threads} threads, {turns} turns"),
        wave64: false,
        vgprs,
        float_mode: FLOAT_MODE,
        rsrc1: rsrc1(vgprs, FLOAT_MODE, false, rsrc2),
        rsrc2,
        threads: [threads, 1, 1],
        groups: [groups, 1, 1],
        user: vec![SYNTHETIC_TABLE as u32, (SYNTHETIC_TABLE >> 32) as u32],
        code,
        memory: vec![(SYNTHETIC_TABLE, first), (SYNTHETIC_OUT, vec![0; out_bytes])],
    }
}

pub const SHIPPED_GROUPS: u32 = 1024;
pub const SHIPPED_TURNS: u32 = 256;
