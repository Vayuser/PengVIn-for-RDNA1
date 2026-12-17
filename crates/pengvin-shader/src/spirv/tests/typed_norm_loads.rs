//! Expected: the quotient `c / (2^w - 1)` (SNORM: `c / (2^(w-1) - 1)`, its most negative code -1) rounded once
//! to the nearest f32, and a half widened exactly, a NaN keeping its sign, payload and signalling
//! bit (half 0x7c01 -> 0x7f802000). The RTX 5070's `texelFetch` gives these words for every 8- and
//! 16-bit value; the console's own NORM rounding is not recorded (the interpreter marks those channels APPROX).

use std::collections::{BTreeSet, HashMap};

use crate::harness::asm::{Arg, Mods, assemble, program};

use super::super::mem::gfx10_format_entry;
use super::super::{Descriptors, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};
use super::eval_spirv_lane0_traced;

const BASE: u64 = 0x1000_0000;
const OUT: u64 = 0x2000_0000;
const LOADS: u32 = 32;

fn mov(name: &str, dst: Arg, literal: u32) -> Vec<u32> {
    assemble(name, Some(dst), &[Arg::Lit(literal)], Mods::default()).unwrap()
}

/// `c / d` rounded to the nearest f32, ties to even, for `0 <= c <= d < 2^32`, by integer long
/// division: no float operation, so no double rounding.
fn exact_quotient(c: u64, d: u64) -> u32 {
    assert!(c <= d && d > 0);
    if c == 0 {
        return 0;
    }
    // The smallest s with c * 2^s >= d: the quotient is in [2^-s, 2^(1-s)).
    let mut s = 0u32;
    while u128::from(c) << s < u128::from(d) {
        s += 1;
    }
    let (num, d) = (u128::from(c) << (s + 23), u128::from(d));
    let (mut n, rem) = (num / d, num % d);
    if 2 * rem > d || (2 * rem == d && n & 1 == 1) {
        n += 1;
    }
    if n == 1 << 24 {
        n >>= 1;
        s -= 1;
    }
    assert!((1 << 23..1 << 24).contains(&n) && s <= 126);
    (127 - s) << 23 | (n as u32 - (1 << 23))
}

fn unorm(c: u32, w: u32) -> u32 {
    exact_quotient(u64::from(c), (1u64 << w) - 1)
}

fn snorm(c: u32, w: u32) -> u32 {
    let d = (1i64 << (w - 1)) - 1;
    let v = i64::from(c) - if c >> (w - 1) & 1 == 1 { 1i64 << w } else { 0 };
    if v <= -d {
        (-1.0f32).to_bits()
    } else if v < 0 {
        0x8000_0000 | exact_quotient(-v as u64, d as u64)
    } else {
        exact_quotient(v as u64, d as u64)
    }
}

/// A half as f32, exactly; an infinity or NaN keeps its sign and its ten mantissa bits.
fn half(h: u32) -> u32 {
    let sign = (h & 0x8000) << 16;
    let (e, m) = (h >> 10 & 0x1f, h & 0x3ff);
    sign | match (e, m) {
        (0, 0) => 0,
        // m * 2^-24, normalised: the highest bit of m sets the exponent.
        (0, _) => {
            let top = 31 - m.leading_zeros();
            (top + 103) << 23 | (m << (23 - top) & 0x7f_ffff)
        }
        (0x1f, _) => 0x7f80_0000 | m << 13,
        _ => (e + 112) << 23 | m << 13,
    }
}

fn reference(nfmt: u32, w: u32, c: u32) -> u32 {
    match nfmt {
        0 => unorm(c, w),
        1 => snorm(c, w),
        6 if w == 16 => half(c),
        _ => unreachable!("no reference for number format {nfmt}, {w} bits"),
    }
}

fn assert_reference_witnesses() {
    let witnesses = [
        ("unorm 3/8", unorm(3, 8), 0x3c40_c0c1),
        ("unorm 255/8", unorm(255, 8), 0x3f80_0000),
        ("unorm 1/16", unorm(1, 16), 0x3780_0080),
        ("snorm 0x8000/16", snorm(0x8000, 16), 0xbf80_0000),
        ("snorm 0x8001/16", snorm(0x8001, 16), 0xbf80_0000),
        ("snorm 0x7fff/16", snorm(0x7fff, 16), 0x3f80_0000),
        ("snorm 0/8", snorm(0, 8), 0),
        ("snorm 2/2", snorm(2, 2), 0xbf80_0000),
        ("signalling half NaN", half(0x7c01), 0x7f80_2000),
        ("negative half NaN", half(0xfdfb), 0xffbf_6000),
        ("smallest half denormal", half(0x0001), 0x3380_0000),
        ("largest half denormal", half(0x03ff), 0x387f_c000),
        ("half one", half(0x3c00), 0x3f80_0000),
    ];
    for (name, got, want) in witnesses {
        assert_eq!(got, want, "the oracle's {name}");
    }
    // The f64 quotient narrowed to f32 could round twice; it agrees on every value of these widths.
    for w in [2u32, 8, 10, 16] {
        let d = (1u64 << w) - 1;
        for c in 0..=d {
            let q = c as f64 / d as f64;
            assert_eq!(unorm(c as u32, w), (q as f32).to_bits(), "{c}/{d}");
        }
    }
}

fn translated_loads(format: u32, from_vsharp: bool) -> Vec<u32> {
    let entry = gfx10_format_entry(format);
    let bytes = (0..4).map(|c| entry >> (6 * c) & 63).sum::<u32>() / 8;
    let vsharp = [
        BASE as u32,
        (BASE >> 32) as u32 | bytes << 16,
        LOADS,
        0xfac | format << 12 | 1 << 24,
    ];
    let mut insns = vec![];
    for (r, w) in vsharp.iter().enumerate() {
        insns.push(mov("s_mov_b32", Arg::S(4 + r as u8), *w));
    }
    insns.push(mov("v_mov_b32", Arg::V(2), OUT as u32));
    insns.push(mov("v_mov_b32", Arg::V(3), (OUT >> 32) as u32));
    for k in 0..LOADS {
        insns.push(mov("v_mov_b32", Arg::V(0), k));
        // ... v[4:7], v0, s[4:7], 0 idxen; op 3 is _xyzw in both encodings.
        insns.push(if from_vsharp {
            vec![0xe000_2000 | 3 << 18, 0x8001_0400]
        } else {
            vec![0xe800_2000 | 3 << 16 | format << 19, 0x8001_0400]
        });
        // global_store_dwordx4 v[2:3], v[4:7], off offset:16k
        insns.push(vec![0xdc78_8000 | (16 * k), 0x007d_0402]);
    }
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [32, 1, 1],
        full_buffers: true,
        target: Target {
            descriptors: Descriptors::Indexed,
            pack_half_not_rtz: true,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    translate_gfx10_to_spirv(&program(&insns), &opts)
        .unwrap()
        .words
}

struct Compared {
    words: usize,
    wrong: usize,
    host_dependent: usize,
    first_wrong: Vec<String>,
    first_host: Vec<String>,
}

/// The codes at the edges of a `w`-bit channel: both ends, the sign flip, and a half's classes.
fn boundary_codes(w: u32) -> Vec<u32> {
    let max = (1u32 << w) - 1;
    let sign = 1u32 << (w - 1);
    let mut codes = vec![0, 1, 2, 3, sign - 2, sign - 1, sign, sign + 1, sign + 2, max - 1, max];
    if w == 16 {
        codes.extend([0x03ff, 0x0400, 0x3c00, 0x7bff, 0x7c00, 0x7c01, 0x7e00, 0x83ff, 0xbc00, 0xfbff, 0xfc00, 0xfdfb]);
    }
    codes.into_iter().map(|c| c & max).collect()
}

fn compare_format(format: u32, from_vsharp: bool, every_value: bool) -> Compared {
    let entry = gfx10_format_entry(format);
    let widths: [u32; 4] = std::array::from_fn(|c| entry >> (6 * c) & 63);
    let (nfmt, count) = (entry >> 24 & 7, (entry >> 28 & 7) as usize);
    let bytes = (widths.iter().sum::<u32>() / 8) as usize;
    let widest = *widths.iter().max().unwrap();
    // Element i gives channel c the value i*k + c, k the channels of the widest width, which then
    // see every value between them; a narrower channel i + c, every value too.
    let k = widths.iter().filter(|&&w| w == widest).count() as u32;
    let elements = (1u32 << widest).div_ceil(k);
    let channel = |i: u32, c: usize| {
        let w = widths[c];
        let v = if w == widest {
            i * k + c as u32
        } else {
            i + c as u32
        };
        v & ((1 << w) - 1)
    };
    let picked: Vec<u32> = if every_value {
        (0..elements).collect()
    } else {
        let mut picked = BTreeSet::new();
        for &w in widths.iter().take(count) {
            for code in boundary_codes(w) {
                let has = |i| (0..count).any(|c| widths[c] == w && channel(i, c) == code);
                picked.insert((0..elements).find(|&i| has(i)).expect("every code is in some element"));
            }
        }
        picked.into_iter().collect()
    };
    let words = translated_loads(format, from_vsharp);
    let mut out = Compared {
        words: 0,
        wrong: 0,
        host_dependent: 0,
        first_wrong: Vec::new(),
        first_host: Vec::new(),
    };
    for batch in picked.chunks(LOADS as usize) {
        let mut packed = vec![0u8; LOADS as usize * bytes + 16];
        for e in 0..LOADS {
            let i = batch[e as usize % batch.len()];
            let mut element = 0u128;
            let mut at = 0;
            for (c, &w) in widths.iter().enumerate().take(count) {
                element |= u128::from(channel(i, c)) << at;
                at += w;
            }
            let from = e as usize * bytes;
            packed[from..from + bytes].copy_from_slice(&element.to_le_bytes()[..bytes]);
        }
        let mut mem: HashMap<u64, u32> = packed
            .as_chunks::<4>().0.iter()
            .enumerate()
            .map(|(n, w)| {
                (
                    BASE + 4 * n as u64,
                    u32::from_le_bytes(*w),
                )
            })
            .collect();
        let undefined = eval_spirv_lane0_traced(&words, &mut mem);
        for e in 0..LOADS {
            let i = batch[e as usize % batch.len()];
            for (c, &width) in widths.iter().enumerate() {
                let at = OUT + 16 * u64::from(e) + 4 * c as u64;
                let got = mem[&at];
                let (want, value) = if c < count {
                    let v = channel(i, c);
                    (reference(nfmt, width, v), v)
                } else {
                    // Missing channels: 0, alpha 1.
                    (if c == 3 { 1.0f32.to_bits() } else { 0 }, 0)
                };
                out.words += 1;
                let host = (0..4).any(|b| undefined.contains(&(at + b)));
                out.wrong += usize::from(got != want);
                out.host_dependent += usize::from(host);
                let note = if host { " (host-dependent)" } else { "" };
                let line = format!(
                    "channel {c} code {value:#x}: translated {got:08x}{note}, exact {want:08x}"
                );
                if got != want && out.first_wrong.len() < 4 {
                    out.first_wrong.push(line);
                } else if host && out.first_host.len() < 4 {
                    out.first_host.push(line);
                }
            }
        }
    }
    out
}

#[test]
fn typed_norm_and_half_loads_are_exact_at_channel_boundaries() {
    assert_reference_witnesses();
    assert_loads_exact(false, 4_000);
}

fn assert_loads_exact(every_value: bool, at_least: usize) {
    let formats = [
        1u32, 2, 14, 15, 30, 31, 37, 38, 44, 45, 50, 51, 56, 57, 65, 66, 71,
    ];
    let jobs: Vec<(u32, bool)> = [false, true]
        .iter()
        .flat_map(|&v| formats.iter().map(move |&f| (f, v)))
        .collect();
    let results: Vec<((u32, bool), Compared)> = std::thread::scope(|s| {
        let handles: Vec<_> = jobs
            .chunks(jobs.len().div_ceil(4))
            .map(|part| {
                s.spawn(move || {
                    part.iter()
                        .map(|&(f, v)| ((f, v), compare_format(f, v, every_value)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    let (mut words, mut wrong, mut host_dependent, mut report) = (0, 0, 0, Vec::new());
    for ((format, from_vsharp), r) in results {
        words += r.words;
        wrong += r.wrong;
        host_dependent += r.host_dependent;
        if r.wrong + r.host_dependent > 0 {
            let path = if from_vsharp {
                "V# format"
            } else {
                "instruction format"
            };
            report.push(format!(
                "format {format} ({path}): {} of {} words differ, {} host-dependent; first: {}",
                r.wrong,
                r.words,
                r.host_dependent,
                if r.first_wrong.is_empty() {
                    &r.first_host
                } else {
                    &r.first_wrong
                }
                .join("; ")
            ));
        }
    }
    assert!(words >= at_least, "only {words} words compared");
    assert!(
        wrong == 0 && host_dependent == 0,
        "{wrong} of {words} words differ from the exact value and {host_dependent} depend on the host:\n{}",
        report.join("\n")
    );
}
