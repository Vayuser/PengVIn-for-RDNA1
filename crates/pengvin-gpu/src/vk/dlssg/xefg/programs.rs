use super::*;
use crate::root::{ParsedParam, parse_dxbc_rts0};
use sha2::{Digest, Sha256};

pub const ARCHIVE: &str = "xefg-vulkan.bin";
pub const ARCHIVE_SHA: &str = "daee2cdffd826c2d6158c2104a49228e8e28d246cc1e9c0d7c5c06827da21963";
const PACKAGE_SHA: &str = "ae31d1d40ad47c017e7a61c94b40ee828475ebc544bf4a84711c70b7fa46db7c";
pub const DLL: &str = "libxess_fg.dll";
pub const DLL_SHA: &str = "ec5e0c65e075570c6ede72618bb666d0be0c2e10b2ea9762c0fe8cb8e375ab27";

pub(super) struct Program {
    pub id: u32,
    pub words: Vec<u32>,
    pub push: u32,
    pub bindings: Vec<(u32, VkDescriptorType)>,
}

pub(super) struct Library {
    pub base: usize,
    programs: BTreeMap<String, Program>,
}

static LIB: OnceLock<Library> = OnceLock::new();

pub(super) fn library() -> Option<&'static Library> {
    LIB.get()
}

pub fn verify_dll(image: &[u8]) -> bool {
    format!("{:x}", Sha256::digest(image)) == DLL_SHA
}

pub fn extract(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if format!("{:x}", Sha256::digest(bytes)) != PACKAGE_SHA {
        return Err("XeFG: unsupported shader package".into());
    }
    const TABLE: usize = 0x54da90;
    const BINDINGS: usize = 0x54d300;
    const DATA: usize = 0x180001200;
    let mut start: usize = 0xa00298;
    let mut programs = Vec::new();
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    for at in (TABLE..TABLE + 83 * 40).step_by(40) {
        let hash = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize - DATA;
        let n = word(at + 24);
        let first = BINDINGS + word(at + 32) * 4;
        programs.extend_from_slice(&bytes[hash..hash + 64]);
        for field in [8, 24, 28, 36] {
            programs.extend_from_slice(&bytes[at + field..at + field + 4]);
        }
        programs.extend_from_slice(&bytes[first..first + word(at + 36) * 4]);
        programs.extend_from_slice(&bytes[start..start + n]);
        start = (start + n).next_multiple_of(8);
    }
    Ok(programs)
}

pub unsafe fn install(base: usize, mut bytes: &[u8]) -> Result<(), String> {
    if format!("{:x}", Sha256::digest(bytes)) != ARCHIVE_SHA || base == 0 {
        return Err("XeFG: unsupported Vulkan program archive".into());
    }
    let mut programs = BTreeMap::new();
    let kinds = [
        VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
        VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
        VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
        VK_DESCRIPTOR_TYPE_SAMPLER,
    ];
    while !bytes.is_empty() {
        let hash = std::str::from_utf8(&bytes[..64]).unwrap();
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let id = word(64);
        let n = word(68) as usize;
        let push = word(72);
        let count = word(76) as usize;
        let bindings = (0..count)
            .map(|i| {
                let entry = word(80 + i * 4);
                (entry & 65535, kinds[(entry >> 16) as usize])
            })
            .collect();
        let start = 80 + count * 4;
        let words = bytes[start..start + n]
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        programs.insert(
            hash.to_owned(),
            Program {
                id,
                words,
                push,
                bindings,
            },
        );
        bytes = &bytes[start + n..];
    }
    LIB.set(Library { base, programs })
        .map_err(|_library| "XeFG is already installed".into())
}

pub(super) struct Kernel {
    pub program: &'static Program,
    pub slots: Vec<(usize, usize, bool)>,
    pub sampler: Option<crate::root::StaticSamplerDesc1>,
}

impl Kernel {
    pub fn new(blob: &[u8]) -> Option<Self> {
        let program = library()?
            .programs
            .get(&format!("{:x}", Sha256::digest(blob)))?;
        let signature = parse_dxbc_rts0(blob)?;
        let mut arrays = std::collections::BTreeSet::new();
        let mut bindings = BTreeMap::new();
        let mut array_bindings = std::collections::BTreeSet::new();
        let mut code = &program.words[5..];
        while !code.is_empty() {
            match code[0] & 65535 {
                71 if code[2] == 33 => {
                    bindings.insert(code[1], code[3]);
                }
                25 if code[5] == 1 => {
                    arrays.insert(code[1]);
                }
                32 if arrays.contains(&code[3]) => {
                    arrays.insert(code[1]);
                }
                59 if arrays.contains(&code[1]) => {
                    array_bindings.insert(*bindings.get(&code[2])?);
                }
                _ => (),
            }
            code = &code[(code[0] >> 16) as usize..];
        }
        let mut slots = Vec::new();
        for &(binding, kind) in &program.bindings {
            if kind == VK_DESCRIPTOR_TYPE_SAMPLER {
                slots.push((0, 0, false));
                continue;
            }
            let mut found = None;
            for (table, p) in signature.parameters.iter().enumerate() {
                if let ParsedParam::Table(ranges) = &p.body {
                    let mut offset = 0;
                    for r in ranges {
                        if r.offset_in_descriptors_from_table_start != u32::MAX {
                            offset = r.offset_in_descriptors_from_table_start;
                        }
                        let base = r.range_type * 64 + r.base_shader_register;
                        if r.register_space == 0
                            && (base..base + r.num_descriptors).contains(&binding)
                        {
                            found = Some((table, (offset + binding - base) as usize));
                        }
                        offset += r.num_descriptors;
                    }
                }
            }
            let (table, slot) = found?;
            slots.push((table, slot, array_bindings.contains(&binding)));
        }
        Some(Self {
            program,
            slots,
            sampler: signature.samplers.first().copied(),
        })
    }
}
