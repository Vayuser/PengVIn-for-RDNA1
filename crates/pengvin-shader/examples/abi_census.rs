use std::collections::BTreeMap;
use std::path::Path;

use pengvin_shader::gfx10::{self, Fields, Operand};
use pengvin_shader::native::{self, GraphicsPieces, RootType};

fn piece(dir: &Path, word: usize) -> Option<Vec<u8>> {
    let prefix = format!("w{word}_");
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let name = e.file_name().into_string().ok()?;
        name.starts_with(&prefix)
            .then(|| std::fs::read(e.path()).ok())
            .flatten()
    })
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn sequential(rts0: &[u8], first: u32) -> Option<Vec<(u32, u32, u32)>> {
    let count = u32_at(rts0, 4)? as usize;
    let table = u32_at(rts0, 8)? as usize;
    let mut at = first;
    let mut out = Vec::new();
    for i in 0..count {
        let kind = u32_at(rts0, table + 12 * i)?;
        let data = u32_at(rts0, table + 12 * i + 8)? as usize;
        let dwords = match kind {
            0 => 1,
            1 => u32_at(rts0, data + 8)?,
            _ => 2,
        };
        out.push((kind, at, dwords));
        at += dwords;
    }
    Some(out)
}

fn flags(rts0: &[u8]) -> u32 {
    u32_at(rts0, 20).unwrap_or(0)
}

fn smem_from_s0(code: &[u8], wave64: bool) -> Vec<i32> {
    let mut offs = Vec::new();
    let Ok(insts) = gfx10::decode(code) else {
        return offs;
    };
    for i in &insts {
        if let Fields::Smem { base: Operand::Scalar { code: 0, .. }, offset, soffset, .. } = i.fields(wave64)
            && (matches!(soffset, Operand::Scalar { code: 125, .. } | Operand::Const(128)) || true) {
                offs.push(offset);
            }
    }
    offs
}

fn main() {
    let dir = std::env::args().nth(1).expect("DUMP_DIR");
    let mut tally: BTreeMap<String, u64> = BTreeMap::new();
    let mut bump = |k: String| *tally.entry(k).or_default() += 1;
    let mut examples: BTreeMap<String, String> = BTreeMap::new();
    let mut entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for d in entries {
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        let Ok(blob) = std::fs::read(d.join("rts0.bin")) else {
            bump("no rts0".into());
            continue;
        };
        let Some(rts0) = blob.windows(4).position(|w| w == b"RTS0").map(|at| blob[at + 8..].to_vec()) else {
            bump("no RTS0 part".into());
            continue;
        };
        let f = flags(&rts0);
        if name.starts_with("218_") {
            let (Some(packet), Some(code), Some(meta)) = (piece(&d, 1), piece(&d, 5), piece(&d, 7)) else {
                continue;
            };
            let hash = piece(&d, 3).unwrap_or_default();
            let Ok(p) = pengvin_shader::fspx_compute_slices(&packet, &hash, &code, &meta, Some(f)) else {
                bump("218 refused".into());
                continue;
            };
            let native::StageIo::Cs(cs) = p.io else { continue };
            let n = cs.user_sgprs();
            bump(format!("218 user_sgprs={n}"));
            let seq = sequential(&rts0, 4).unwrap_or_default();
            for r in &p.layout {
                if matches!(r.root, RootType::ResourceHeap | RootType::SamplerHeap) {
                    bump(format!("218 heap {:?} at n-{}", r.root, n.saturating_sub(r.user_data)));
                    continue;
                }
                let Some(&(_, at, _)) = seq.get(r.slot as usize) else {
                    bump(format!("218 slot {} past rts0", r.slot));
                    continue;
                };
                let k = if u32::from(r.user_data) == at { "match" } else { "differ" };
                bump(format!("218 layout {k}"));
                if k == "differ" {
                    examples.entry("218 differ".into()).or_insert(format!("{name} slot{} meta{} seq{}", r.slot, r.user_data, at));
                }
                if u32::from(r.user_data) + r.sgprs > u32::from(n) {
                    bump("218 param beyond user sgprs".into());
                    examples.entry("218 beyond".into()).or_insert(format!("{name} n{n} slot{} ud{} sgprs{} s0loads{:?}", r.slot, r.user_data, r.sgprs, smem_from_s0(&code, p.wave64)));
                }
            }
            for u in &p.used {
                if u32::from(u.user_data) >= u32::from(n) {
                    bump("218 used beyond user sgprs".into());
                }
            }
            continue;
        }
        if !name.starts_with("1c8_") {
            continue;
        }
        let Some(header) = piece(&d, 1) else { continue };
        let ps = piece(&d, 5).zip(piece(&d, 7));
        let vs = piece(&d, 9).zip(piece(&d, 11));
        let prim = piece(&d, 13).zip(piece(&d, 15));
        if let Some((code, meta)) = &prim {
            let dwords = u32_at(meta, 8).unwrap_or(0) as usize * 4;
            let code = &code[..dwords.min(code.len())];
            let seq = sequential(&rts0, 8).unwrap_or_default();
            let rsrc2 = u32_at(&header, 0x64).unwrap_or(0);
            let n = (rsrc2 >> 1) & 0x1f;
            bump(format!("prim n={n}"));
            if std::env::var_os("SHOWPRIM").is_some() && examples.len() < 6 {
                let mut bases = std::collections::BTreeSet::new();
                if let Ok(insts) = gfx10::decode(code) {
                    for i in insts.iter().take(400) {
                        if let Fields::Smem { base: Operand::Scalar { code: b, .. }, .. } = i.fields(true) {
                            bases.insert(b);
                        }
                    }
                }
                examples.insert(format!("prim {name}"), format!("n={n} seq={seq:?} smem_bases={bases:?}"));
            }
            if let Ok(live) = pengvin_shader::spirv::live_in_sgprs(code, true) {
                let first_root = seq.first().map(|p| p.1).unwrap_or(99);
                bump(format!("prim live<8={:?}", live.iter().filter(|&&s| s < 8).collect::<Vec<_>>()));
                bump(format!("prim live8..16={:?}", live.iter().filter(|&&s| (8..16).contains(&s)).collect::<Vec<_>>()));
                bump(format!("prim max_live={:?} n={n} roots_from={first_root} nroot={}", live.iter().filter(|&&s| s < 40).max(), seq.len()));
            }
            continue;
        }
        fn gp(p: &Option<(Vec<u8>, Vec<u8>)>) -> Option<GraphicsPieces<'_>> {
            p.as_ref().map(|(c, m)| GraphicsPieces { code: c, meta: m })
        }
        let stages = match native::graphics_stages(&header, Some(f), gp(&ps), gp(&vs), None) {
            Ok(s) => s,
            Err(e) => {
                bump(format!("1c8 refused: {e}"));
                continue;
            }
        };
        let seq = sequential(&rts0, 8).unwrap_or_default();
        for st in std::iter::once(stages.0).chain(stages.1) {
            let Ok(p) = native::fspx_program(&st.fspx) else {
                bump("1c8 stage refused".into());
                continue;
            };
            let regs = native::fspx_graphics_regs(&st.fspx).unwrap_or_default();
            let tag = if p.stage == native::HwStage::Vs { "vs" } else { "ps" };
            let rsrc2 = regs.get(if tag == "vs" { 5 } else { 8 }).copied().unwrap_or(0);
            let n = ((rsrc2 >> 1) & 0x1f) as u8;
            bump(format!("1c8 {tag} user_sgprs={n} msb={}", (rsrc2 >> 27) & 1));
            if let Ok(live) = pengvin_shader::spirv::live_in_sgprs(&p.code, p.wave64) {
                bump(format!("1c8 {tag} live<8={:?}", live.iter().filter(|&&s| s < 8).collect::<Vec<_>>()));
                bump(format!("1c8 {tag} live>=n {}", live.iter().filter(|&&s| s >= n && s < 106).count()));
            }
            for r in &p.layout {
                match r.root {
                    RootType::ResourceHeap | RootType::SamplerHeap => {
                        bump(format!("1c8 {tag} heap {:?} at n-{}", r.root, n.saturating_sub(r.user_data)));
                        continue;
                    }
                    RootType::VertexBufferTable | RootType::VertexOffset => continue,
                    _ => {}
                }
                let Some(&(_, at, _)) = seq.get(r.slot as usize) else {
                    bump(format!("1c8 {tag} slot {} past rts0", r.slot));
                    continue;
                };
                let k = if u32::from(r.user_data) == at { "match" } else { "differ" };
                bump(format!("1c8 {tag} layout {k}"));
                if k == "differ" {
                    examples.entry(format!("1c8 {tag} differ")).or_insert(format!("{name} slot{} meta{} seq{}", r.slot, r.user_data, at));
                }
                if u32::from(r.user_data) + r.sgprs > u32::from(n) {
                    bump(format!("1c8 {tag} param beyond user sgprs"));
                    examples.entry(format!("1c8 {tag} beyond")).or_insert(format!("{name} n{n} slot{} ud{} sgprs{} s0loads{:?}", r.slot, r.user_data, r.sgprs, smem_from_s0(&p.code, p.wave64)));
                }
            }
        }
    }
    for (k, v) in &tally {
        println!("{v:>8} {k}");
    }
    for (k, v) in &examples {
        println!("eg {k}: {v}");
    }
}
