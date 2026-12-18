use std::path::Path;

use super::unwind::{Memory, UnwindError, virtual_unwind};
use super::{Context, M128, RSP, RuntimeFunction, UNW_FLAG_NHANDLER};

pub struct Frames {
    base: u64,
    size: u64,
    file: Vec<u8>,
    sections: Vec<(u32, u32, u32)>,
    functions: Vec<RuntimeFunction>,
}

struct Reads<'a> {
    frames: &'a Frames,
    stack: &'a dyn Fn(u64) -> Option<u64>,
}

impl Memory for Reads<'_> {
    fn read(&self, at: u64) -> Option<u64> {
        (self.stack)(at)
    }

    fn read128(&self, at: u64) -> Option<M128> {
        Some(M128 { low: (self.stack)(at)?, high: (self.stack)(at.checked_add(8)?)? })
    }

    unsafe fn image(&self, at: u64, out: &mut [u8]) -> Result<(), UnwindError> {
        let bytes = at
            .checked_sub(self.frames.base)
            .and_then(|rva| self.frames.bytes(u32::try_from(rva).ok()?, out.len()))
            .ok_or(UnwindError::Unreadable(at))?;
        out.copy_from_slice(bytes);
        Ok(())
    }
}

impl Frames {
    pub fn read(path: &Path, base: u64) -> Option<Self> {
        const EXCEPTION_DIRECTORY: usize = 3;
        let file = std::fs::read(path).ok()?;
        let info = pengvin_pe::ImageInfo::parse(&file).ok()?;
        let sections = info.sections.iter().map(|s| (s.rva, s.file_offset, s.file_size)).collect();
        let mut frames = Self { base, size: u64::from(info.size_of_image), file, sections, functions: Vec::new() };
        let dir = pengvin_pe::layout::data_directory_offset(&frames.file, EXCEPTION_DIRECTORY)?;
        let rva = pengvin_pe::layout::read_u32(&frames.file, dir)?;
        let count = pengvin_pe::layout::read_u32(&frames.file, dir + 4)? as usize / size_of::<RuntimeFunction>();
        let table = frames.bytes(rva, count * size_of::<RuntimeFunction>())?;
        let word = |at: usize| u32::from_le_bytes([table[at], table[at + 1], table[at + 2], table[at + 3]]);
        let mut functions: Vec<RuntimeFunction> = (0..count)
            .map(|i| RuntimeFunction { begin: word(i * 12), end: word(i * 12 + 4), unwind: word(i * 12 + 8) })
            .filter(|function| function.begin < function.end)
            .collect();
        functions.sort_unstable_by_key(|function| function.begin);
        frames.functions = functions;
        Some(frames)
    }

    fn bytes(&self, rva: u32, len: usize) -> Option<&[u8]> {
        let &(start, offset, size) = self.sections.iter().find(|&&(start, _, size)| start <= rva && rva - start < size)?;
        let within = (rva - start) as usize;
        (within + len <= size as usize).then_some(())?;
        self.file.get(offset as usize + within..offset as usize + within + len)
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn holds(&self, pc: u64) -> bool {
        pc >= self.base && pc - self.base < self.size
    }

    pub fn instruction(&self, pc: u64) -> Option<&[u8]> {
        let at = u32::try_from(pc.checked_sub(self.base)?).ok()?;
        self.bytes(at, 15)
    }

    fn entry(&self, pc: u64) -> Option<RuntimeFunction> {
        let rva = u32::try_from(pc.checked_sub(self.base)?).ok()?;
        let at = self.functions.partition_point(|function| function.begin <= rva).checked_sub(1)?;
        let mut found = *self.functions.get(at).filter(|function| rva < function.end)?;
        for _ in 0..8 {
            if found.unwind & 1 == 0 {
                return Some(found);
            }
            let next = self.bytes(found.unwind & !1, 12)?;
            let word = |at: usize| u32::from_le_bytes([next[at], next[at + 1], next[at + 2], next[at + 3]]);
            found = RuntimeFunction { begin: word(0), end: word(4), unwind: word(8) };
        }
        None
    }

    pub fn function(&self, pc: u64) -> Option<(u32, u32)> {
        let rva = u32::try_from(pc.checked_sub(self.base)?).ok()?;
        let at = self.functions.partition_point(|function| function.begin <= rva).checked_sub(1)?;
        self.functions.get(at).filter(|function| rva < function.end).map(|function| (function.begin, function.end))
    }

    pub fn step(&self, gpr: &mut [u64; 16], rip: &mut u64, stack: &dyn Fn(u64) -> Option<u64>) -> Result<(), &'static str> {
        let Some(function) = self.entry(*rip) else {
            *rip = stack(gpr[RSP]).ok_or("stack cut")?;
            gpr[RSP] += 8;
            return Ok(());
        };
        let mut context = Context { gpr: *gpr, rip: *rip, ..Context::default() };
        let memory = Reads { frames: self, stack };
        // SAFETY: `memory` answers the image from the file's bytes, never from this process's memory.
        let stepped = unsafe { virtual_unwind(UNW_FLAG_NHANDLER, self.base, *rip, &function, &mut context, None, &memory) };
        match stepped {
            Ok(_) => {
                *gpr = context.gpr;
                *rip = context.rip;
                Ok(())
            }
            Err(UnwindError::MissingMemory(_)) => Err("stack cut"),
            Err(UnwindError::BadCode) => Err("bad unwind data"),
            Err(UnwindError::Unreadable(_)) => Err("unreadable unwind data"),
        }
    }
}
