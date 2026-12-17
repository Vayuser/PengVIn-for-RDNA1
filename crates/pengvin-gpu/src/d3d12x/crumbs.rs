use std::collections::HashMap;
use std::sync::Arc;
use pengvin_probe::Mutex;

use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::native::HwStage;

#[derive(Clone)]
pub(crate) enum Shaders {
    Compute(Arc<super::pipeline::CompactCompute>),
    Graphics(super::pipeline::GraphicsPrograms),
}

pub(crate) fn key(shaders: &Shaders) -> usize {
    match shaders {
        Shaders::Compute(program) => Arc::as_ptr(program) as usize,
        Shaders::Graphics(stages) => Arc::as_ptr(stages).cast::<u8>() as usize,
    }
}

pub(crate) struct Cold;

pub(crate) fn table_slots_parsed(shaders: &Shaders, user: u8) -> Result<Option<Arc<Vec<u32>>>, Cold> {
    if let Some(by) = parsed(key(shaders)) {
        return Ok(by.get(&user).cloned());
    }
    static QUEUED: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);
    if QUEUED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(key(shaders)) {
        let shaders = shaders.clone();
        crate::d3d12x::compiler::submit_later(move || {
            fixed(&shaders);
        });
    }
    Err(Cold)
}

static FIXED: Mutex<Option<HashMap<usize, (Shaders, Arc<HashMap<u8, Arc<Vec<u32>>>>)>>> = Mutex::new(None);

fn parsed(at: usize) -> Option<Arc<HashMap<u8, Arc<Vec<u32>>>>> {
    FIXED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|slots| slots.get(&at)).map(|(_, made)| Arc::clone(made))
}

fn fixed(shaders: &Shaders) -> Arc<HashMap<u8, Arc<Vec<u32>>>> {
    use pengvin_shader::gfx10::{Fields, NULL, Operand};
    let at = key(shaders);
    if let Some(made) = parsed(at) {
        return made;
    }
    let new: Arc<HashMap<u8, Arc<Vec<u32>>>> = {
        let codes: Vec<(std::borrow::Cow<'_, [u8]>, bool, u8)> = match shaders {
            Shaders::Compute(program) => vec![(program.code.bytes(), program.wave64, 0)],
            Shaders::Graphics(stages) => stages
                .iter()
                .filter_map(|(stage, code, opts)| match stage {
                    HwStage::Ps => Some((code.bytes(), opts.wave64, 0)),
                    HwStage::Ms => Some((code.bytes(), opts.wave64, if opts.ngg_es_verts != 0 { 8 } else { 0 })),
                    _ => None,
                })
                .collect(),
        };
        let mut by: HashMap<u8, Vec<u32>> = HashMap::new();
        for (code, wave64, first) in codes {
            let Ok(program) = Program::new(&code, wave64) else {
                continue;
            };
            let mut origin: [Option<u8>; 128] = std::array::from_fn(|r| Some(r as u8));
            for (inst, fields) in program.insts.iter().zip(&program.fields) {
                let name = inst.name().unwrap_or("");
                if let Fields::Smem { base: Operand::Scalar { code: base, .. }, offset, soffset: Operand::Scalar { code: NULL, .. }, .. } = fields
                    && name.starts_with("s_load_dword")
                    && (0..0x1_0000).contains(offset)
                    && let Some(user) = origin.get(*base as usize).copied().flatten().and_then(|r| r.checked_sub(first))
                {
                    let dwords = name.rsplit_once('x').and_then(|(_, n)| n.parse().ok()).unwrap_or(1u32);
                    let offset = *offset as u32;
                    by.entry(user).or_default().extend(((offset & !31)..offset + 4 * dwords).step_by(32));
                }
                let moved = match fields {
                    Fields::Sop { dst: Some(Operand::Scalar { code: to, .. }), src, .. } if name == "s_mov_b32" => match src.first() {
                        Some(Operand::Scalar { code: from, .. }) => Some((*to, origin.get(*from as usize).copied().flatten())),
                        _ => None,
                    },
                    _ => None,
                };
                let written: Vec<&Operand> = match fields {
                    Fields::Sop { dst, .. } => dst.iter().collect(),
                    Fields::Smem { data, .. } => data.iter().collect(),
                    Fields::Valu(v) => v.dst.iter().chain(v.carry.iter()).collect(),
                    Fields::Flat { dst, .. } => dst.iter().collect(),
                    _ => Vec::new(),
                };
                for op in written {
                    if let Operand::Scalar { code, dwords } = *op {
                        for r in code..code.saturating_add(dwords) {
                            if let Some(o) = origin.get_mut(r as usize) {
                                *o = None;
                            }
                        }
                    }
                }
                if let Some((to, from)) = moved
                    && let Some(o) = origin.get_mut(to as usize)
                {
                    *o = from;
                }
            }
        }
        let by = by
            .into_iter()
            .map(|(user, mut offsets)| {
                offsets.sort_unstable();
                offsets.dedup();
                (user, Arc::new(offsets))
            })
            .collect();
        Arc::new(by)
    };
    let mut slots = FIXED.lock().unwrap_or_else(|e| e.into_inner());
    let (_, made) = slots.get_or_insert_with(HashMap::new).entry(at).or_insert_with(|| (shaders.clone(), new));
    Arc::clone(made)
}

#[inline]
pub(crate) fn peek(at: u64, out: &mut [u8]) -> bool {
    if at < 0x1_0000 || out.is_empty() {
        return false;
    }
    !super::guarded() && read(at, out)
}

fn read(at: u64, out: &mut [u8]) -> bool {
    pengvin_linux::mem::read(at as usize, out).is_ok()
}
