//! The outputs are derived from the game: keep them outside the repository.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::path::Path;

use pengvin_shader::gfx10::{self, Fields, Operand};

/// (label, code word, metadata word) of each stage in a 0x1c8 description.
const STAGES: [(&str, usize, usize); 3] = [("ps", 5, 7), ("vs", 9, 11), ("prim", 13, 15)];

fn piece(dir: &Path, word: usize) -> Option<Vec<u8>> {
    let prefix = format!("w{word}_");
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let name = e.file_name().into_string().ok()?;
        name.starts_with(&prefix)
            .then(|| std::fs::read(e.path()).ok())
            .flatten()
    })
}

#[derive(Default)]
struct Program {
    keys: BTreeMap<String, (u64, usize)>,
    error: Option<String>,
    instructions: u64,
    bytes: usize,
    first: String,
}

#[derive(Default)]
struct Stat {
    instances: u64,
    programs: u64,
    pipelines: u64,
    examples: Vec<String>,
}

fn target(t: u8) -> String {
    match t {
        0..=7 => format!("mrt{t}"),
        8 => "mrtz".into(),
        9 => "null".into(),
        12..=15 => format!("pos{}", t - 12),
        20 => "prim".into(),
        32..=63 => "param".into(),
        _ => format!("target{t}"),
    }
}

fn analyse(code: &[u8]) -> Program {
    let mut b = Program {
        bytes: code.len(),
        ..Default::default()
    };
    let insts = match gfx10::decode(code) {
        Ok(i) => i,
        Err(e) => {
            b.error = Some(e.to_string());
            return b;
        }
    };
    b.instructions = insts.len() as u64;
    let mut add = |k: String, at: usize| {
        b.keys.entry(k).or_insert((0, at)).0 += 1;
    };
    for (n, i) in insts.iter().enumerate() {
        if let Fields::Exp {
            src,
            compr: true,
            target: t,
            ..
        } = i.fields(false)
        {
            let to = if t < 8 { "mrt" } else { "other" };
            for s in src.iter().take(2).flatten() {
                let Operand::Vector { reg, .. } = *s else {
                    add(format!("comprsrc\t{} <- not a VGPR", target(t)), i.offset);
                    continue;
                };
                let made = insts[..n].iter().rev().find_map(|p| match p.fields(false) {
                    Fields::Valu(v) => {
                        matches!(v.dst, Some(Operand::Vector { reg: r, .. }) if r == reg)
                            .then(|| p.name().unwrap_or("?").to_owned())
                    }
                    _ => None,
                });
                let made = made.unwrap_or_else(|| "nothing above".into());
                add(format!("comprsrc\t{to} <- {made}"), i.offset);
            }
        }
    }
    for i in &insts {
        let name = i
            .name()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("?{:?}:{:#x}", i.encoding, i.opcode));
        add(format!("op\t{name}"), i.offset);
        add(format!("enc\t{:?}", i.encoding), i.offset);
        match i.fields(false) {
            Fields::Exp {
                target: t,
                src,
                compr,
                done,
                vm,
            } => {
                let en: u8 = src
                    .iter()
                    .enumerate()
                    .map(|(n, s)| (s.is_some() as u8) << n)
                    .sum();
                let (compr, done, vm) = (compr as u8, done as u8, vm as u8);
                add(
                    format!(
                        "exp\t{} compr={compr} done={done} vm={vm} en={en:#x}",
                        target(t)
                    ),
                    i.offset,
                );
                let named = if (32..=63).contains(&t) {
                    format!("param{}", t - 32)
                } else {
                    target(t)
                };
                add(format!("exptarget\t{named}"), i.offset);
            }
            Fields::Sopp { imm } if name.starts_with("s_sendmsg") => {
                add(format!("msg\t{name} {imm:#x}"), i.offset)
            }
            Fields::Sopp { .. } | Fields::Sop { .. } | Fields::Smem { .. } => {}
            Fields::Valu(v) => {
                if v.sdwa.is_some() {
                    add(format!("mod\t{name} sdwa"), i.offset);
                }
                if v.dpp.is_some() {
                    add(format!("mod\t{name} dpp"), i.offset);
                }
                if v.clamp {
                    add(format!("mod\t{name} clamp"), i.offset);
                }
                if v.omod != 0 {
                    add(format!("mod\t{name} omod={}", v.omod), i.offset);
                }
            }
            Fields::Vintrp { src, .. } => match src {
                Operand::Const(c) => add(format!("interp\t{name} const={c:?}"), i.offset),
                _ => add(format!("interp\t{name}"), i.offset),
            },
            Fields::Ds { gds, .. } => add(format!("ds\t{name} gds={}", gds as u8), i.offset),
            Fields::Buffer {
                offen,
                idxen,
                format,
                lds,
                tfe,
                ..
            } => {
                let format = format.map_or("-".into(), |f| f.to_string());
                let (offen, idxen, lds, tfe) = (offen as u8, idxen as u8, lds as u8, tfe as u8);
                add(
                    format!(
                        "buf\t{name} fmt={format} offen={offen} idxen={idxen} lds={lds} tfe={tfe}"
                    ),
                    i.offset,
                );
            }
            Fields::Image {
                addr,
                sampler,
                dmask,
                dim,
                unorm,
                r128,
                a16,
                d16,
                tfe,
                lwe,
                ..
            } => {
                let (nsa, sampler) = ((addr.len() > 1) as u8, sampler.is_some() as u8);
                let (unorm, r128, a16, d16, tfe, lwe) = (
                    unorm as u8,
                    r128 as u8,
                    a16 as u8,
                    d16 as u8,
                    tfe as u8,
                    lwe as u8,
                );
                add(
                    format!(
                        "img\t{name} dim={dim} nsa={nsa} sampler={sampler} unorm={unorm} r128={r128} a16={a16} d16={d16} tfe={tfe} lwe={lwe}"
                    ),
                    i.offset,
                );
                add(format!("imgmask\t{name} dmask={dmask:#x}"), i.offset);
            }
            Fields::Flat { lds, saddr, .. } => add(
                format!(
                    "flat\t{name} lds={} saddr={}",
                    lds as u8,
                    saddr.is_some() as u8
                ),
                i.offset,
            ),
        }
    }
    b
}

type Test = (&'static str, fn(&str) -> bool);
const FLAGS: [Test; 16] = [
    ("compr_export", |k| {
        k.starts_with("exp\t") && k.contains("compr=1")
    }),
    ("pack_op", |k| {
        k.starts_with("op\tv_cvt_pk_u16")
            || k.starts_with("op\tv_cvt_pknorm_")
            || k.starts_with("op\tv_cvt_pk_i16")
    }),
    ("mrtz", |k| k == "exptarget\tmrtz"),
    ("typed_load_by_index", |k| {
        k.starts_with("buf\ttbuffer_load_format") && k.contains("idxen=1")
    }),
    ("typed_load", |k| k.starts_with("buf\ttbuffer_load_format")),
    ("pos1", |k| k == "exptarget\tpos1"),
    ("pos2plus", |k| {
        k == "exptarget\tpos2" || k == "exptarget\tpos3"
    }),
    ("buffer_store", |k| k.starts_with("buf\tbuffer_store")),
    ("buffer_store_d16", |k| {
        k.starts_with("buf\tbuffer_store_format_d16")
    }),
    ("buffer_atomic", |k| k.starts_with("buf\tbuffer_atomic")),
    ("image_atomic", |k| k.starts_with("img\timage_atomic")),
    ("image_store", |k| k.starts_with("img\timage_store")),
    ("lds", |k| k.starts_with("ds\t")),
    ("sendmsg", |k| k.starts_with("msg\t")),
    ("dpp", |k| k.starts_with("mod\t") && k.ends_with(" dpp")),
    ("prim_export", |k| k == "exptarget\tprim"),
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, dump, out] = &args[..] else {
        eprintln!("usage: p4_1c8_census DUMP_DIR OUT.tsv");
        std::process::exit(2);
    };
    let mut dirs: Vec<_> = std::fs::read_dir(dump)
        .expect("the dump folder")
        .flatten()
        .map(|e| e.path())
        .collect();
    dirs.sort();
    let mut programs: HashMap<(usize, u64, usize), Program> = HashMap::new();
    let mut uses: HashMap<(usize, u64, usize), u64> = HashMap::new();
    let (mut descriptions, mut shapes) = (0u64, BTreeMap::<String, u64>::new());
    for d in &dirs {
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("1c8_") {
            continue;
        }
        descriptions += 1;
        let mut shape = String::new();
        for (s, &(label, code_word, meta_word)) in STAGES.iter().enumerate() {
            let Some(code) = piece(d, code_word) else {
                continue;
            };
            shape += label;
            shape.push(' ');
            // The program's length is the code dwords at +0x08 of its stage metadata; the code
            // piece may be longer (the dump saves up to 0x100 bytes past it).
            let len = piece(d, meta_word)
                .filter(|m| m.len() >= 12)
                .map(|m| u32::from_le_bytes(m[8..12].try_into().unwrap()) as usize * 4)
                .filter(|&l| l != 0 && l <= code.len())
                .unwrap_or(code.len());
            let code = &code[..len];
            let mut h = std::collections::hash_map::DefaultHasher::new();
            code.hash(&mut h);
            let key = (s, h.finish(), len);
            *uses.entry(key).or_default() += 1;
            programs.entry(key).or_insert_with(|| {
                let mut b =
                    std::panic::catch_unwind(|| analyse(code)).unwrap_or_else(|_| Program {
                        error: Some("a panic in the decoder".into()),
                        bytes: len,
                        ..Default::default()
                    });
                b.first = name.clone();
                b
            });
        }
        *shapes.entry(shape).or_default() += 1;
    }
    let mut stats: BTreeMap<(usize, String), Stat> = BTreeMap::new();
    let mut errors: BTreeMap<(usize, String), (u64, String)> = BTreeMap::new();
    let mut per_stage = [(0u64, 0u64, 0u64, 0u64); 3];
    for (key, b) in &programs {
        let n = uses[key];
        let p = &mut per_stage[key.0];
        p.0 += 1;
        p.1 += n;
        p.2 += b.instructions;
        p.3 += b.bytes as u64;
        if let Some(e) = &b.error {
            let what = e.find(": ").map_or(e.clone(), |i| e[i + 2..].to_owned());
            errors
                .entry((key.0, what))
                .or_insert((0, format!("{} ({e})", b.first)))
                .0 += 1;
        }
        for (k, &(count, at)) in &b.keys {
            let st = stats.entry((key.0, k.clone())).or_default();
            st.instances += count;
            st.programs += 1;
            st.pipelines += n;
            st.examples.push(format!("{}@{at:#x}", b.first));
        }
    }
    let mut text =
        String::from("stage\tkind\tkey\tinstances\tprograms\tpipelines\texample1\texample2\n");
    for ((s, k), st) in &mut stats {
        st.examples.sort();
        let first = st.examples.first().cloned().unwrap_or_default();
        let median = if st.examples.len() > 1 {
            st.examples[st.examples.len() / 2].clone()
        } else {
            String::new()
        };
        let (instances, progs, pipelines) = (st.instances, st.programs, st.pipelines);
        text += &format!(
            "{}\t{k}\t{instances}\t{progs}\t{pipelines}\t{first}\t{median}\n",
            STAGES[*s].0
        );
    }
    std::fs::write(out, text).expect("write the table");
    let mut per = String::from("stage\tprogram\tpipelines\tinstructions\tflags\n");
    let mut keys: Vec<_> = programs.keys().collect();
    keys.sort_by(|a, b| (a.0, &programs[a].first).cmp(&(b.0, &programs[b].first)));
    for key in keys {
        let b = &programs[key];
        let flags: Vec<&str> = FLAGS
            .iter()
            .filter(|(_, f)| b.keys.keys().any(|k| f(k)))
            .map(|(name, _)| *name)
            .collect();
        per += &format!(
            "{}\t{}\t{}\t{}\t{}\n",
            STAGES[key.0].0,
            b.first,
            uses[key],
            b.instructions,
            flags.join(",")
        );
    }
    std::fs::write(format!("{out}.programs"), per).expect("write the programs table");
    println!("{descriptions} descriptions");
    for (shape, n) in &shapes {
        println!("  {n:6}  {shape}");
    }
    for (s, &(label, ..)) in STAGES.iter().enumerate() {
        let (programs, pipelines, instructions, bytes) = per_stage[s];
        println!(
            "{label}: {programs} distinct programs in {pipelines} pipelines, {instructions} instructions, {bytes} bytes of code"
        );
    }
    println!("decode errors:");
    for ((s, e), (n, ex)) in &errors {
        println!("  {n:6}  {}  {e}   e.g. {ex}", STAGES[*s].0);
    }
}
