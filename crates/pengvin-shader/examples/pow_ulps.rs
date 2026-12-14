use pengvin_shader::gfx10::exec::{APPROX, EXEC, Host, Machine, OPAQUE, Program, Wave};
use pengvin_shader::harness::asm::{Arg, Mods, assemble, program};

const USAGE: &str = "pow_ulps [RANGE] [FLOAT_MODE]: how far the interpreter's pow(abs(a), b) moves when its
v_log_f32 is one or two steps off, over the inputs of tests/console/transcendentals.hlsl (u1 word
8 i + 4, a = reals[i], b = reals[i + 256], i in 0..192 by default). The interpreter rounds log2 and
exp2 exactly and marks them APPROX; the console check then allows 2 steps against the card. A step
in log2 is multiplied by b before exp2, so it reaches the result multiplied by about ln 2 * |b * log2 a|
steps of the product. Each lane is run as v_log_f32 v1, |v0| on its own, then v_mul_f32 v2, v1, v3
and v_exp_f32 v4, v2 from log2's own result and from it moved by -2..2 steps. The lanes that move
past 2 steps are listed, with the CONSOLE_WORDS a card run takes to print what the card wrote there.
  RANGE       first..end of i (0..192, the console check's 3 x 2 x 2 groups of 64)
  FLOAT_MODE  the program's mode (0xC0, as the console compiler's programs start)";

/// The words of the console check's t1 (slot 2), as `fill(2)` in
/// crates/pengvin-gpu/examples/console.rs writes them.
fn reals(count: usize) -> Vec<u32> {
    const SPECIAL: [u32; 24] = [
        0x0000_0000, 0x8000_0000, 0x3f80_0000, 0xbf80_0000, 0x7f80_0000, 0xff80_0000, 0x7fc0_0000, 0x0000_0001, 0x807f_ffff, 0x0080_0000,
        0x7f7f_ffff, 0xff7f_ffff, 0x3f00_0000, 0x3fc0_0000, 0x4020_0000, 0xc020_0000, 0x437f_8000, 0x4380_0000, 0x3eff_ffff, 0x4b00_0001,
        0xcb00_0001, 0x4f00_0000, 0xdf00_0000, 0x3380_0000,
    ];
    let mut state = 0x9e37_79b9u32.wrapping_mul(3) | 1;
    (0..count)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            if i % 4 == 0 { SPECIAL[i / 4 % SPECIAL.len()] } else { (state & 0x807f_ffff) | ((119 + (state >> 23 & 15)) << 23) }
        })
        .collect()
}

struct Nothing;

impl Host for Nothing {
    fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
        false
    }
}

fn run(code: &[u8], mode: u8, inputs: &[(u8, [u32; 64])], out: u8) -> ([u32; 64], [u8; 64]) {
    let program = Program::new(code, true).expect("the sequence decodes").starting(mode);
    let mut wave = Wave::new(0);
    wave.s[usize::from(EXEC)] = u32::MAX;
    wave.s[usize::from(EXEC) + 1] = u32::MAX;
    for &(reg, lanes) in inputs {
        wave.v[usize::from(reg)] = lanes;
    }
    let mut host = Nothing;
    let mut machine = Machine::new(&program, wave, &mut host);
    machine.run().expect("the sequence runs");
    (machine.wave.v[usize::from(out)], machine.wave.vt[usize::from(out)])
}

fn steps(x: u32, y: u32) -> Option<u32> {
    let (fx, fy) = (f32::from_bits(x), f32::from_bits(y));
    if fx.is_nan() || fy.is_nan() {
        return (fx.is_nan() && fy.is_nan()).then_some(0);
    }
    if x == y || (fx == 0.0 && fy == 0.0) {
        return Some(0);
    }
    ((x ^ y) >> 31 == 0).then(|| x.abs_diff(y))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return;
    }
    let range = args.first().map_or(0..192, |r| {
        let (a, b) = r.split_once("..").unwrap_or_else(|| panic!("{USAGE}"));
        a.parse().expect("RANGE start")..b.parse().expect("RANGE end")
    });
    let mode = args.get(1).map_or(0xC0, |m| u8::from_str_radix(m.trim_start_matches("0x"), 16).expect("FLOAT_MODE in hex"));
    let words = reals(range.end + 256);

    let log = program(&[assemble("v_log_f32", Some(Arg::V(1)), &[Arg::V(0)], Mods { abs: 1, ..Mods::default() }).unwrap()]);
    let rest = program(&[
        assemble("v_mul_f32", Some(Arg::V(2)), &[Arg::V(1), Arg::V(3)], Mods::default()).unwrap(),
        assemble("v_exp_f32", Some(Arg::V(4)), &[Arg::V(2)], Mods::default()).unwrap(),
    ]);

    let lanes: Vec<usize> = range.clone().collect();
    let (mut approx, mut opaque, mut moved1, mut moved2, mut unmeasured) = (0, 0, 0, 0, 0);
    let mut listed = Vec::new();
    let mut console = Vec::new();
    println!("i      a          b          log2       pow        log2 -2 -1 +1 +2 steps     ln2*|y|");
    for chunk in lanes.chunks(64) {
        let a: [u32; 64] = std::array::from_fn(|l| chunk.get(l).map_or(0, |&i| words[i]));
        let b: [u32; 64] = std::array::from_fn(|l| chunk.get(l).map_or(0, |&i| words[i + 256]));
        let (l2, _) = run(&log, mode, &[(0, a)], 1);
        let (base, taint) = run(&rest, mode, &[(1, l2), (3, b)], 4);
        let moved: Vec<[u32; 64]> = [-2i32, -1, 1, 2]
            .iter()
            .map(|&d| run(&rest, mode, &[(1, std::array::from_fn(|l| l2[l].wrapping_add_signed(d))), (3, b)], 4).0)
            .collect();
        for (l, &i) in chunk.iter().enumerate() {
            if taint[l] & OPAQUE != 0 {
                opaque += 1;
            } else if taint[l] & APPROX != 0 {
                approx += 1;
            }
            let by: Vec<Option<u32>> = moved.iter().map(|m| steps(base[l], m[l])).collect();
            if by.iter().any(Option::is_none) {
                unmeasured += 1;
            }
            let far = |k: &[usize]| k.iter().any(|&k| by[k].is_some_and(|s| s > 2));
            let one = far(&[1, 2]);
            let two = far(&[0, 1, 2, 3]);
            moved1 += usize::from(one);
            moved2 += usize::from(two);
            if two {
                let y = f64::from(f32::from_bits(l2[l])) * f64::from(f32::from_bits(b[l]));
                let shown: Vec<String> = by.iter().map(|s| s.map_or("-".into(), |s| s.to_string())).collect();
                listed.push(format!(
                    "{i:<6} {:08x}   {:08x}   {:08x}   {:08x}   {:<26} {:.1}{}",
                    a[l],
                    b[l],
                    l2[l],
                    base[l],
                    shown.join(" "),
                    std::f64::consts::LN_2 * y.abs(),
                    if one { "" } else { "  (2 steps only)" }
                ));
                console.push(format!("u1:{}", 8 * i + 4));
            }
        }
    }
    for line in &listed {
        println!("{line}");
    }
    println!(
        "{} lanes, FLOAT_MODE {mode:#04x}: {approx} APPROX, {opaque} OPAQUE; past 2 steps with log2 1 step off: {moved1}, 2 steps off: {moved2}; {unmeasured} lanes reach a NaN, an infinity or a sign change",
        lanes.len()
    );
    if !console.is_empty() {
        println!("CONSOLE_WORDS={}", console.join(","));
    }
}
