use std::io::Write;
use std::process::{Command, Stdio};

use pengvin_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let harness = &args[1];
    let generation = args[2].as_str();
    let (p, k) = (args.get(3).map_or(0, |a| a.parse().unwrap()), args.get(4).map_or(0, |a| a.parse().unwrap()));
    let pipes = Pipes { pipes_log2: p, packers_log2: k };
    let (family, revision, modes2, modes3): (&str, &str, Vec<u32>, Vec<u32>) = match generation {
        "gfx11" => ("0x91", "0x01", vec![0, 2, 6, 10], vec![5, 9]),
        _ => ("0x8F", "0x28", vec![17, 18, 21, 22, 24, 25, 26, 27], vec![17, 21, 24, 25, 26, 27]),
    };
    let config = format!("{:#x}", k << 8 | p);
    let sizes = [1u32, 3, 8, 16, 33, 64, 100, 129, 256, 300, 1024, 2000];
    let mut cases = vec![];
    for (three, modes) in [(false, &modes2), (true, &modes3)] {
        for &mode in modes {
            for e in [1u32, 2, 4, 8, 16] {
                for &w in &sizes {
                    for &h in &sizes {
                        for d in [1u32, 4, 9] {
                            for full in [false, true] {
                                let top = if three { w.max(h).max(d) } else { w.max(h) };
                                let mips = if full { 32 - top.leading_zeros() } else { 1 };
                                cases.push((mode, three, e, w, h, d, mips));
                            }
                        }
                    }
                }
            }
        }
    }
    let mut child = Command::new(harness).args([family, revision, &config]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input = String::new();
    for &(mode, three, e, w, h, d, mips) in &cases {
        input += &format!("{mode} {} {e} {w} {h} {d} {mips}\n", if three { 3 } else { 2 });
    }
    let mut stdin = child.stdin.take().unwrap();
    std::thread::spawn(move || stdin.write_all(input.as_bytes()).unwrap());
    let out = child.wait_with_output().unwrap();
    let lines: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(lines.len(), cases.len(), "{:?}", lines.first());
    let (mut ok, mut bad, mut skipped) = (0, 0, 0);
    let mut kinds = std::collections::BTreeMap::new();
    let mut shown = 0;
    for (case, line) in cases.iter().zip(lines) {
        let &(mode, three, e, w, h, d, mips) = case;
        if line == "err" {
            skipped += 1;
            continue;
        }
        let desc = Desc {
            dimension: if three { Dimension::Tex3d } else { Dimension::Tex2d },
            width: w,
            height: h,
            depth: d,
            mips,
            element_bytes: e,
            block: 1,
            samples: 1,
            swizzle: Swizzle(mode),
        };
        let l = if generation == "gfx11" { Layout::for_gfx11(&desc) } else { Layout::for_gpu(&desc, pipes, 0) };
        let Ok(l) = l else {
            bad += 1;
            if bad < 6 {
                println!("refused {case:?} addrlib {line}");
            }
            continue;
        };
        let mut hash: u64 = 1469598103934665603;
        for m in 0..mips {
            let c = |v: u32| (v >> m).max(1);
            let (mw, mh, md) = (c(w), c(h), if three { (d >> m).max(1) } else { d });
            let sx = if mw > 64 { mw / 61 + 1 } else { 1 };
            let sy = if mh > 64 { mh / 59 + 1 } else { 1 };
            let sz = if md > 8 { md / 7 + 1 } else { 1 };
            for z in (0..md).step_by(sz as usize) {
                for y in (0..mh).step_by(sy as usize) {
                    for x in (0..mw).step_by(sx as usize) {
                        match l.offset(m, x, y, z) {
                            Ok(a) => hash = (hash ^ a).wrapping_mul(1099511628211),
                            Err(_) => hash ^= 0xdead,
                        }
                    }
                }
            }
        }
        let size = line.split(' ').next().unwrap();
        let mine_hash = format!("{hash:016x}");
        if size == l.size.to_string() && line.ends_with(&mine_hash) {
            ok += 1;
        } else {
            bad += 1;
            *kinds.entry((mode, three, mips > 1, size == l.size.to_string())).or_insert(0) += 1;
            if kinds.len() > shown {
                shown = kinds.len();
                println!("{case:?} addrlib {line} ours {} {mine_hash}", l.size);
            }
        }
    }
    println!("{generation} pipes {p} packers {k}: ok {ok} bad {bad} skipped {skipped} {kinds:?}");
}
