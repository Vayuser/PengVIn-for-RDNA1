use std::collections::HashMap;

const MAGIC: u16 = 0xeb9f;
const STRUCT: u32 = 4;
const UNION: u32 = 5;

pub struct Btf {
    strings: Vec<u8>,
    structs: HashMap<String, Vec<(String, u64)>>,
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

impl Btf {
    pub fn read(path: &str, base: Option<&Btf>) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        if u16::from_le_bytes(bytes.get(..2)?.try_into().ok()?) != MAGIC {
            return None;
        }
        let header = word(&bytes, 4)? as usize;
        let (types, types_len, strings, strings_len) =
            (word(&bytes, 8)? as usize, word(&bytes, 12)? as usize, word(&bytes, 16)? as usize, word(&bytes, 20)? as usize);
        let types = bytes.get(header + types..header + types + types_len)?.to_vec();
        let own = bytes.get(header + strings..header + strings + strings_len)?.to_vec();
        let mut strings = base.map_or_else(Vec::new, |base| base.strings.clone());
        strings.extend_from_slice(&own);
        let mut btf = Self { strings, structs: HashMap::new() };
        let mut at = 0;
        while at + 12 <= types.len() {
            let (name, info) = (word(&types, at)?, word(&types, at + 4)?);
            let (kind, vlen, kflag) = ((info >> 24) & 0x1f, (info & 0xffff) as usize, info >> 31);
            at += 12;
            let extra = match kind {
                1 | 14 | 17 => 4,
                3 => 12,
                4 | 5 => 12 * vlen,
                6 | 13 => 8 * vlen,
                15 | 19 => 12 * vlen,
                _ => 0,
            };
            if (kind == STRUCT || kind == UNION) && name != 0 {
                let mut members = Vec::with_capacity(vlen);
                for member in 0..vlen {
                    let base_at = at + member * 12;
                    let (member_name, offset) = (word(&types, base_at)?, word(&types, base_at + 8)?);
                    let bits = if kflag != 0 { offset & 0x00ff_ffff } else { offset };
                    members.push((btf.text(member_name), u64::from(bits / 8)));
                }
                btf.structs.entry(btf.text(name)).or_insert(members);
            }
            at += extra;
        }
        Some(btf)
    }

    fn text(&self, offset: u32) -> String {
        let rest = self.strings.get(offset as usize..).unwrap_or_default();
        let end = rest.iter().position(|&byte| byte == 0).unwrap_or(rest.len());
        String::from_utf8_lossy(&rest[..end]).into_owned()
    }

    pub fn member(&self, name: &str, member: &str) -> Option<u64> {
        self.structs.get(name)?.iter().find(|(known, _)| known == member).map(|(_, offset)| *offset)
    }
}

pub struct Kernel {
    all: Vec<Btf>,
}

impl Kernel {
    pub fn read(modules: &[&str]) -> Self {
        let Some(vmlinux) = Btf::read("/sys/kernel/btf/vmlinux", None) else {
            return Self { all: Vec::new() };
        };
        let mut all: Vec<Btf> = modules.iter().filter_map(|module| Btf::read(&format!("/sys/kernel/btf/{module}"), Some(&vmlinux))).collect();
        all.insert(0, vmlinux);
        Self { all }
    }

    pub fn member(&self, name: &str, member: &str) -> Option<u64> {
        self.all.iter().find_map(|btf| btf.member(name, member))
    }

    pub fn path(&self, steps: &[(&str, &str)]) -> Option<u64> {
        steps.iter().map(|(name, member)| self.member(name, member)).sum()
    }
}
