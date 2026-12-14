use std::ffi::c_void;

use super::{Context, ContextPointers, M128, RSP, RuntimeFunction, UNW_FLAG_CHAININFO};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnwindOp {
    PushNonVol { reg: u8 },
    AllocLarge(u64),
    AllocSmall(u64),
    SetFpreg,
    SaveNonVol { reg: u8, offset: u64 },
    SaveXmm128 { reg: u8, offset: u64 },
    PushMachFrame { error_code: bool },
    NoStep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UnwindCode {
    pub offset: u8,
    pub op: UnwindOp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnwindInfo {
    pub version: u8,
    pub flags: u8,
    pub prolog_size: u8,
    pub codes: Vec<UnwindCode>,
    pub frame_register: Option<(u8, u8)>,
    pub handler: Option<u32>,
    pub handler_data: Option<usize>,
    pub chain: Option<RuntimeFunction>,
}

fn slots(op: u8, info: u8) -> Option<usize> {
    Some(match op {
        0 | 2 | 3 | 6 | 10 => 1,
        1 if info == 0 => 2,
        1 if info == 1 => 3,
        4 | 7 | 8 => 2,
        5 | 9 => 3,
        _ => return None,
    })
}

fn decode(codes: &[u8], i: usize) -> Option<(UnwindCode, usize)> {
    let slot = |n: usize| -> Option<u16> {
        let s = codes.get(n * 2..n * 2 + 2)?;
        Some(u16::from_le_bytes([s[0], s[1]]))
    };
    let first = slot(i)?;
    let offset = first as u8;
    let (op, info) = (((first >> 8) & 0x0f) as u8, (first >> 12) as u8);
    let used = slots(op, info)?;
    let wide = || -> Option<u64> { Some(u64::from(slot(i + 1)?) | (u64::from(slot(i + 2)?) << 16)) };
    let op = match op {
        0 => UnwindOp::PushNonVol { reg: info },
        // The size is the next slot(s) as a little-endian u16 (scaled by 8) or u32; the current
        // code's own offset byte is the operation's position in the prolog, not part of it.
        1 if info == 0 => UnwindOp::AllocLarge(u64::from(slot(i + 1)?) * 8),
        1 => UnwindOp::AllocLarge(wide()?),
        2 => UnwindOp::AllocSmall(u64::from(info) * 8 + 8),
        3 => UnwindOp::SetFpreg,
        4 => UnwindOp::SaveNonVol { reg: info, offset: u64::from(slot(i + 1)?) * 8 },
        5 => UnwindOp::SaveNonVol { reg: info, offset: wide()? },
        8 => UnwindOp::SaveXmm128 { reg: info, offset: u64::from(slot(i + 1)?) * 16 },
        9 => UnwindOp::SaveXmm128 { reg: info, offset: wide()? },
        10 => UnwindOp::PushMachFrame { error_code: info != 0 },
        _ => UnwindOp::NoStep,
    };
    Some((UnwindCode { offset, op }, used))
}

pub(crate) fn unwind_info_at(bytes: &[u8]) -> Option<UnwindInfo> {
    if bytes.len() < 4 {
        return None;
    }
    let version = bytes[0] & 0x07;
    let flags = bytes[0] >> 3;
    let prolog_size = bytes[1];
    let count = bytes[2] as usize;
    let frame = bytes[3];
    let codes_bytes = bytes.get(4..4 + count * 2)?;
    let mut codes = Vec::with_capacity(count);
    let mut i = 0;
    while i < count {
        let (code, used) = decode(codes_bytes, i)?;
        codes.push(code);
        i += used;
    }
    let tail = 4 + count.next_multiple_of(2) * 2;
    let word = |at: usize| -> Option<u32> { Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?)) };
    let (handler, handler_data, chain) = if u32::from(flags) & UNW_FLAG_CHAININFO != 0 {
        (None, None, Some(RuntimeFunction { begin: word(tail)?, end: word(tail + 4)?, unwind: word(tail + 8)? }))
    } else if flags & 0x03 != 0 {
        (Some(word(tail)?), Some(tail + 4), None)
    } else {
        (None, None, None)
    };
    Some(UnwindInfo {
        version,
        flags,
        prolog_size,
        codes,
        frame_register: (frame & 0x0f != 0).then_some((frame & 0x0f, frame >> 4)),
        handler,
        handler_data,
        chain,
    })
}

#[cfg(test)]
pub(crate) fn unwind_info(image: &[u8], rva: u32) -> Option<UnwindInfo> {
    unwind_info_at(image.get(rva as usize..)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnwindError {
    BadCode,
    MissingMemory(u64),
    Unreadable(u64),
}

pub(crate) trait Memory {
    fn read(&self, at: u64) -> Option<u64>;
    fn read128(&self, at: u64) -> Option<M128>;

    /// # Safety
    /// In place: `out.len()` bytes at `at` are mapped, as [`virtual_unwind`]'s contract says.
    #[inline(always)]
    unsafe fn image(&self, at: u64, out: &mut [u8]) -> Result<(), UnwindError> {
        // SAFETY: the caller's contract.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len()) };
        Ok(())
    }
}

/// Reads through the fault router's guarded read, which answers an unmapped address with an error and takes no lock. Not `process_vm_readv`: it refuses the card driver's mappings (`VM_PFNMAP | VM_IO`).
pub(crate) fn vm_read(at: u64, out: &mut [u8]) -> bool {
    pengvin_linux::fault::read(at as usize, out)
}

/// # Safety
/// As [`Memory::image`].
pub(crate) unsafe fn function_at<M: Memory + ?Sized>(memory: &M, at: u64) -> Result<RuntimeFunction, UnwindError> {
    let mut b = [0u8; 12];
    // SAFETY: the caller's contract.
    unsafe { memory.image(at, &mut b) }?;
    let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Ok(RuntimeFunction { begin: word(0), end: word(4), unwind: word(8) })
}

pub(crate) struct Process {
    low: u64,
    high: u64,
}

impl Process {
    pub(crate) fn new() -> Self {
        let (low, high) = crate::teb_peb::stack_range().unwrap_or((0, 0));
        Self { low: low as u64, high: high as u64 }
    }

    fn bytes<const N: usize>(&self, at: u64) -> Option<[u8; N]> {
        let end = at.checked_add(N as u64)?;
        if at >= self.low && end <= self.high {
            // SAFETY: inside this thread's own stack.
            return Some(unsafe { (at as *const [u8; N]).read_unaligned() });
        }
        let mut out = [0u8; N];
        vm_read(at, &mut out).then_some(out)
    }
}

impl Memory for Process {
    fn read(&self, at: u64) -> Option<u64> {
        self.bytes::<8>(at).map(u64::from_le_bytes)
    }

    fn read128(&self, at: u64) -> Option<M128> {
        let b = self.bytes::<16>(at)?;
        Some(M128 { low: u64::from_le_bytes(b[..8].try_into().ok()?), high: u64::from_le_bytes(b[8..].try_into().ok()?) })
    }
}

const INFO_MAX: usize = 4 + 256 * 2 + 12;

/// # Safety
/// `function` belongs to the mapped image or registered table at `base`, unless `memory` reads
/// the image through [`vm_read`].
unsafe fn info<M: Memory + ?Sized>(memory: &M, base: u64, function: &RuntimeFunction) -> Result<UnwindInfo, UnwindError> {
    let at = base.wrapping_add(u64::from(function.unwind));
    let mut bytes = [0u8; INFO_MAX];
    // SAFETY: the header's four bytes, inside the image.
    unsafe { memory.image(at, &mut bytes[..4]) }?;
    let tail = if bytes[0] >> 3 != 0 { 12 } else { 0 };
    let len = 4 + usize::from(bytes[2]).next_multiple_of(2) * 2 + tail;
    // SAFETY: the record and its tail, inside the image.
    unsafe { memory.image(at + 4, &mut bytes[4..len]) }?;
    unwind_info_at(&bytes[..len]).ok_or(UnwindError::BadCode)
}

/// # Safety
/// As [`info`].
unsafe fn primary<M: Memory + ?Sized>(memory: &M, base: u64, mut function: RuntimeFunction) -> Result<RuntimeFunction, UnwindError> {
    for _ in 0..8 {
        if function.unwind & 1 == 0 {
            return Ok(function);
        }
        // SAFETY: an indirect entry names another entry of the same image.
        function = unsafe { function_at(memory, base.wrapping_add(u64::from(function.unwind & !1))) }?;
    }
    Err(UnwindError::BadCode)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Step {
    pub handler: usize,
    pub handler_data: usize,
    pub establisher: u64,
}

/// # Safety
/// `function` belongs to the mapped image or registered table at `base`, and its code is
/// mapped, unless `memory` reads the image through [`vm_read`].
pub(crate) unsafe fn virtual_unwind<M: Memory + ?Sized>(
    kind: u32,
    base: u64,
    pc: u64,
    function: &RuntimeFunction,
    context: &mut Context,
    mut pointers: Option<&mut ContextPointers>,
    memory: &M,
) -> Result<Step, UnwindError> {
    // SAFETY: the caller's contract.
    let first = unsafe { primary(memory, base, *function) }?;
    // SAFETY: as above.
    let header = unsafe { info(memory, base, &first) }?;
    let start = base + u64::from(first.begin);
    let offset = pc.wrapping_sub(start);
    let in_prolog = offset < u64::from(header.prolog_size);
    let establisher = match header.frame_register {
        None => context.rsp(),
        Some((reg, scaled)) => {
            let set = !in_prolog
                || header.codes.iter().any(|c| c.op == UnwindOp::SetFpreg && u64::from(c.offset) <= offset);
            if set { context.gpr[reg as usize].wrapping_sub(u64::from(scaled) * 16) } else { context.rsp() }
        }
    };
    if !in_prolog && u32::from(header.flags) & UNW_FLAG_CHAININFO == 0 {
        // SAFETY: the function's code is mapped.
        if let Some(epilog) = unsafe { epilog_at(memory, pc, base, &first, header.frame_register) }? {
            epilog.apply(context, pointers, memory)?;
            return Ok(Step { establisher, ..Step::default() });
        }
    }
    let mut info = header;
    let mut entry = first;
    let mut prolog_offset = if in_prolog { offset } else { u64::MAX };
    let mut machine_frame = false;
    let mut step = Step { establisher, ..Step::default() };
    for _ in 0..32 {
        for code in info.codes.iter().filter(|c| u64::from(c.offset) <= prolog_offset) {
            let rsp = context.rsp();
            let missing = UnwindError::MissingMemory;
            match code.op {
                UnwindOp::PushNonVol { reg } => {
                    context.gpr[reg as usize] = memory.read(rsp).ok_or(missing(rsp))?;
                    if let Some(p) = pointers.as_deref_mut() {
                        p.gpr[reg as usize] = rsp as *mut u64;
                    }
                    context.gpr[RSP] = rsp + 8;
                }
                UnwindOp::AllocLarge(n) | UnwindOp::AllocSmall(n) => context.gpr[RSP] = rsp.wrapping_add(n),
                UnwindOp::SetFpreg => {
                    let (reg, scaled) = info.frame_register.ok_or(UnwindError::BadCode)?;
                    context.gpr[RSP] = context.gpr[reg as usize].wrapping_sub(u64::from(scaled) * 16);
                }
                UnwindOp::SaveNonVol { reg, offset } => {
                    let at = rsp.wrapping_add(offset);
                    context.gpr[reg as usize] = memory.read(at).ok_or(missing(at))?;
                    if let Some(p) = pointers.as_deref_mut() {
                        p.gpr[reg as usize] = at as *mut u64;
                    }
                }
                UnwindOp::SaveXmm128 { reg, offset } => {
                    let at = rsp.wrapping_add(offset);
                    context.float.xmm[reg as usize] = memory.read128(at).ok_or(missing(at))?;
                    if let Some(p) = pointers.as_deref_mut() {
                        p.xmm[reg as usize] = at as *mut M128;
                    }
                }
                UnwindOp::PushMachFrame { error_code } => {
                    let frame = rsp + if error_code { 8 } else { 0 };
                    context.rip = memory.read(frame).ok_or(missing(frame))?;
                    context.gpr[RSP] = memory.read(frame + 24).ok_or(missing(frame + 24))?;
                    machine_frame = true;
                }
                UnwindOp::NoStep => {}
            }
        }
        match info.chain {
            Some(chained) => {
                // SAFETY: a chained entry belongs to the same image.
                entry = unsafe { primary(memory, base, chained) }?;
                // SAFETY: as above.
                info = unsafe { self::info(memory, base, &entry) }?;
                prolog_offset = u64::MAX;
            }
            None => {
                if u32::from(info.flags) & kind != 0
                    && let (Some(handler), Some(data)) = (info.handler, info.handler_data)
                {
                    step.handler = (base + u64::from(handler)) as usize;
                    step.handler_data = (base + u64::from(entry.unwind)) as usize + data;
                }
                break;
            }
        }
    }
    if !machine_frame {
        let rsp = context.rsp();
        context.rip = memory.read(rsp).ok_or(UnwindError::MissingMemory(rsp))?;
        context.gpr[RSP] = rsp + 8;
    }
    Ok(step)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Adjust {
    None,
    Add(u64),
    Lea(u8, u64),
}

#[derive(Debug, PartialEq, Eq)]
struct Epilog {
    adjust: Adjust,
    pops: [u8; 16],
    count: usize,
}

impl Epilog {
    fn apply<M: Memory + ?Sized>(&self, context: &mut Context, mut pointers: Option<&mut ContextPointers>, memory: &M) -> Result<(), UnwindError> {
        let mut rsp = match self.adjust {
            Adjust::None => context.rsp(),
            Adjust::Add(n) => context.rsp().wrapping_add(n),
            Adjust::Lea(reg, disp) => context.gpr[reg as usize].wrapping_add(disp),
        };
        for &reg in &self.pops[..self.count] {
            context.gpr[reg as usize] = memory.read(rsp).ok_or(UnwindError::MissingMemory(rsp))?;
            if let Some(p) = pointers.as_deref_mut() {
                p.gpr[reg as usize] = rsp as *mut u64;
            }
            rsp += 8;
        }
        context.rip = memory.read(rsp).ok_or(UnwindError::MissingMemory(rsp))?;
        context.gpr[RSP] = rsp + 8;
        Ok(())
    }
}

/// # Safety
/// The function's code at `pc` is mapped, unless `memory` reads the image through [`vm_read`].
unsafe fn epilog_at<M: Memory + ?Sized>(
    memory: &M,
    pc: u64,
    base: u64,
    function: &RuntimeFunction,
    frame: Option<(u8, u8)>,
) -> Result<Option<Epilog>, UnwindError> {
    let bytes = |at: u64, out: &mut [u8]| {
        // SAFETY: the caller's contract; what this reads is the few bytes of one epilog.
        unsafe { memory.image(at, out) }
    };
    let byte = |at: u64| {
        let mut b = [0u8];
        bytes(at, &mut b).map(|()| b[0])
    };
    let disp32 = |at: u64| {
        let mut b = [0u8; 4];
        bytes(at, &mut b).map(|()| i32::from_le_bytes(b) as i64 as u64)
    };
    let disp8 = |at: u64| byte(at).map(|b| b as i8 as i64 as u64);
    let mut p = pc;
    let mut adjust = Adjust::None;
    let (b0, b1, b2) = (byte(p)?, byte(p + 1)?, byte(p + 2)?);
    if b0 == 0x48 && b1 == 0x83 && b2 == 0xc4 {
        adjust = Adjust::Add(disp8(p + 3)?);
        p += 4;
    } else if b0 == 0x48 && b1 == 0x81 && b2 == 0xc4 {
        adjust = Adjust::Add(disp32(p + 3)?);
        p += 7;
    } else if b0 & 0xfe == 0x48 && b1 == 0x8d && b2 & 0x38 == 0x20 {
        let (mode, rm) = (b2 >> 6, b2 & 7);
        let reg = rm | ((b0 & 1) << 3);
        if frame.map(|(r, _)| r) != Some(reg) || rm == 4 || (mode == 0 && rm == 5) {
            return Ok(None);
        }
        (adjust, p) = match mode {
            0 => (Adjust::Lea(reg, 0), p + 3),
            1 => (Adjust::Lea(reg, disp8(p + 3)?), p + 4),
            2 => (Adjust::Lea(reg, disp32(p + 3)?), p + 7),
            _ => return Ok(None),
        };
    }
    let mut pops = [0u8; 16];
    let mut count = 0;
    loop {
        let (reg, len) = match byte(p)? {
            op @ 0x58..=0x5f => (op - 0x58, 1),
            0x41 => match byte(p + 1)? {
                op @ 0x58..=0x5f => (op - 0x58 + 8, 2),
                _ => break,
            },
            _ => break,
        };
        let Some(slot) = pops.get_mut(count) else {
            return Ok(None);
        };
        *slot = reg;
        count += 1;
        p += len;
    }
    let begin = base + u64::from(function.begin);
    let end = base + u64::from(function.end);
    let outside = |target: u64| target < begin || target >= end;
    let indirect = |modrm: u8| modrm == 0x25 || (0xe0..=0xe7).contains(&modrm);
    let ends = match byte(p)? {
        0xc3 | 0xc2 => true,
        0xf3 => byte(p + 1)? == 0xc3,
        0xeb => outside((p + 2).wrapping_add(disp8(p + 1)?)),
        0xe9 => outside((p + 5).wrapping_add(disp32(p + 1)?)),
        0xff => indirect(byte(p + 1)?),
        0x48 | 0x41 => byte(p + 1)? == 0xff && indirect(byte(p + 2)?),
        _ => false,
    };
    Ok(ends.then_some(Epilog { adjust, pops, count }))
}

unsafe extern "win64" fn rtl_virtual_unwind(
    kind: u32,
    base: u64,
    pc: u64,
    function: *const RuntimeFunction,
    context: *mut Context,
    handler_data: *mut *mut c_void,
    establisher: *mut u64,
    pointers: *mut ContextPointers,
) -> *mut c_void {
    // SAFETY: the caller's arguments, as `RtlVirtualUnwind` takes them.
    let (Some(function), Some(context)) = (unsafe { function.as_ref() }, unsafe { context.as_mut() }) else {
        return std::ptr::null_mut();
    };
    // SAFETY: as above; `function` came from `RtlLookupFunctionEntry` for `base`.
    let step = unsafe { virtual_unwind(kind, base, pc, function, context, pointers.as_mut(), &Process::new()) };
    let step = step.unwrap_or_else(|_| {
        context.rip = 0;
        Step::default()
    });
    // SAFETY: the caller's out parameters.
    unsafe {
        if let Some(data) = handler_data.as_mut() {
            *data = step.handler_data as *mut c_void;
        }
        if let Some(frame) = establisher.as_mut() {
            *frame = step.establisher;
        }
    }
    step.handler as *mut c_void
}

pub(crate) fn export(function: &str) -> Option<*const c_void> {
    (function == "RtlVirtualUnwind").then_some(rtl_virtual_unwind as *const c_void)
}

#[cfg(test)]
mod tests {
    use super::super::{UNW_FLAG_EHANDLER, UNW_FLAG_UHANDLER};
    use super::*;

    struct Stack(Vec<(u64, u64)>);

    impl Memory for Stack {
        fn read(&self, at: u64) -> Option<u64> {
            self.0.iter().find(|(a, _)| *a == at).map(|(_, v)| *v)
        }

        fn read128(&self, at: u64) -> Option<M128> {
            Some(M128 { low: self.read(at)?, high: self.read(at + 8)? })
        }
    }

    struct Image {
        bytes: Vec<u8>,
        function: RuntimeFunction,
    }

    impl Image {
        fn new(code: &[u8], xdata: &[u8]) -> Self {
            let mut bytes = vec![0xccu8; 0x1000];
            bytes[0x100..0x100 + code.len()].copy_from_slice(code);
            bytes[0x800..0x800 + xdata.len()].copy_from_slice(xdata);
            Self { bytes, function: RuntimeFunction { begin: 0x100, end: 0x200, unwind: 0x800 } }
        }

        fn base(&self) -> u64 {
            self.bytes.as_ptr() as u64
        }

        fn unwind(&self, kind: u32, pc_rva: u64, context: &mut Context, stack: &Stack) -> Result<Step, UnwindError> {
            let pc = self.base() + pc_rva;
            context.rip = pc;
            // SAFETY: `function` and its unwind data at 0x800 lie in `bytes`, the 4 KiB image at
            // `base` that `self` keeps alive; the tests' `pc_rva` stay inside it.
            unsafe { virtual_unwind(kind, self.base(), pc, &self.function, context, None, stack) }
        }
    }

    fn context(rsp: u64) -> Context {
        let mut c = Context::default();
        c.gpr[RSP] = rsp;
        c
    }

    #[test]
    fn xdata_codes_and_handler_are_decoded() {
        let mut data = vec![0u8; 64];
        data[0] = 0x01 | (0x01 << 3);
        data[1] = 4;
        data[2] = 2;
        data[3] = 0x15;
        data[4..6].copy_from_slice(&[1, 0]);
        data[6..8].copy_from_slice(&[4, 0x22]);
        data[8..12].copy_from_slice(&0x5000u32.to_le_bytes());
        assert_eq!(
            unwind_info(&data, 0),
            Some(UnwindInfo {
                version: 1,
                flags: 1,
                prolog_size: 4,
                codes: vec![
                    UnwindCode { offset: 1, op: UnwindOp::PushNonVol { reg: 0 } },
                    UnwindCode { offset: 4, op: UnwindOp::AllocSmall(24) },
                ],
                frame_register: Some((5, 1)),
                handler: Some(0x5000),
                handler_data: Some(12),
                chain: None,
            })
        );
    }

    #[test]
    fn large_codes_fold_their_extra_slots() {
        let mut data = vec![0u8; 64];
        data[0] = 1;
        data[1] = 8;
        data[2] = 3;
        data[4..6].copy_from_slice(&[1, 0x11]);
        data[6..8].copy_from_slice(&[0x34, 0x12]);
        data[8..10].copy_from_slice(&[0x78, 0x56]);
        let info = unwind_info(&data, 0).unwrap();
        assert_eq!(info.codes, vec![UnwindCode { offset: 1, op: UnwindOp::AllocLarge(0x5678_1234) }]);
        assert_eq!(info.handler, None);
        data[2] = 6;
        data[10..12].copy_from_slice(&[3, 0x35]);
        data[12..14].copy_from_slice(&[0x00, 0x00]);
        data[14..16].copy_from_slice(&[0x01, 0x00]);
        let info = unwind_info(&data, 0).unwrap();
        assert_eq!(info.codes[1].op, UnwindOp::SaveNonVol { reg: 3, offset: 0x1_0000 });
    }

    #[test]
    fn chaininfo_reads_a_runtime_function_not_a_handler() {
        let mut data = vec![0u8; 64];
        data[0] = 0x01 | (0x04 << 3);
        data[1] = 2;
        data[2] = 1;
        data[4..6].copy_from_slice(&[1, 0x50]);
        data[8..12].copy_from_slice(&0x1200u32.to_le_bytes());
        data[12..16].copy_from_slice(&0x1300u32.to_le_bytes());
        data[16..20].copy_from_slice(&0x1400u32.to_le_bytes());
        let info = unwind_info(&data, 0).unwrap();
        assert_eq!(info.handler, None);
        assert_eq!(info.chain, Some(RuntimeFunction { begin: 0x1200, end: 0x1300, unwind: 0x1400 }));
    }

    #[test]
    fn a_truncated_xdata_record_is_none() {
        assert_eq!(unwind_info(&[], 0), None);
        assert_eq!(unwind_info(&[1, 2, 3], 0), None);
        assert_eq!(unwind_info(&[0x09, 2, 1, 0], 0), None);
    }

    const PROLOG: [u8; 12] = [0x53, 0x56, 0x48, 0x83, 0xec, 0x28, 0x0f, 0x29, 0x74, 0x24, 0x10, 0x90];
    const PROLOG_XDATA: [u8; 20] = [
        0x09, 11, 5, 0,
        11, 0x68, 1, 0,
        6, 0x42,
        2, 0x60,
        1, 0x30,
        0, 0,
        0x00, 0x09, 0, 0,
    ];

    fn prolog_stack(rsp: u64) -> Stack {
        Stack(vec![
            (rsp + 0x10, 0x66),
            (rsp + 0x18, 0x67),
            (rsp + 0x28, 0x5151),
            (rsp + 0x30, 0xbbbb),
            (rsp + 0x38, 0x4242),
        ])
    }

    #[test]
    fn a_frame_past_its_prolog_restores_every_saved_register_and_names_its_handler() {
        let image = Image::new(&PROLOG, &PROLOG_XDATA);
        let mut c = context(0x1000);
        let step = image.unwind(UNW_FLAG_EHANDLER, 0x10c, &mut c, &prolog_stack(0x1000)).unwrap();
        assert_eq!((c.gpr[3], c.gpr[6]), (0xbbbb, 0x5151));
        assert_eq!(c.float.xmm[6], M128 { low: 0x66, high: 0x67 });
        assert_eq!((c.rip, c.rsp()), (0x4242, 0x1040));
        assert_eq!(step.establisher, 0x1000);
        assert_eq!(step.handler as u64, image.base() + 0x900);
        assert_eq!(step.handler_data as u64, image.base() + 0x800 + 20);
        let mut c = context(0x1000);
        let step = image.unwind(UNW_FLAG_UHANDLER, 0x10c, &mut c, &prolog_stack(0x1000)).unwrap();
        assert_eq!(step.handler, 0, "only an exception handler");
    }

    #[test]
    fn a_pc_inside_the_prolog_undoes_only_what_ran() {
        let image = Image::new(&PROLOG, &PROLOG_XDATA);
        let stack = Stack(vec![(0x1000, 0x5151), (0x1008, 0xbbbb), (0x1010, 0x4242)]);
        let mut c = context(0x1000);
        image.unwind(UNW_FLAG_EHANDLER, 0x102, &mut c, &stack).unwrap();
        assert_eq!((c.gpr[3], c.gpr[6], c.rip, c.rsp()), (0xbbbb, 0x5151, 0x4242, 0x1018));
    }

    #[test]
    fn a_pc_inside_an_epilog_finishes_it_without_a_handler() {
        let mut code = PROLOG.to_vec();
        code.extend_from_slice(&[0x48, 0x83, 0xc4, 0x28, 0x5e, 0x5b, 0xc3]);
        let image = Image::new(&code, &PROLOG_XDATA);
        let mut c = context(0x1000);
        let step = image.unwind(UNW_FLAG_EHANDLER, 0x10c, &mut c, &prolog_stack(0x1000)).unwrap();
        assert_eq!((c.gpr[3], c.gpr[6], c.rip), (0xbbbb, 0x5151, 0x4242));
        assert_eq!(step.handler, 0);
        let mut c = context(0x1030);
        image.unwind(UNW_FLAG_EHANDLER, 0x111, &mut c, &prolog_stack(0x1000)).unwrap();
        assert_eq!((c.gpr[3], c.rip, c.rsp()), (0xbbbb, 0x4242, 0x1040));
    }

    #[test]
    fn a_frame_register_sets_the_establisher_and_restores_rsp() {
        let code = [0x55, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8d, 0x6c, 0x24, 0x10, 0x90];
        let xdata = [0x01, 10, 3, 0x15, 10, 0x03, 5, 0x32, 1, 0x50, 0, 0];
        let image = Image::new(&code, &xdata);
        let mut c = context(0x2000);
        c.gpr[5] = 0x1010;
        let stack = Stack(vec![(0x1020, 0x7777), (0x1028, 0x4242)]);
        let step = image.unwind(UNW_FLAG_EHANDLER, 0x10a, &mut c, &stack).unwrap();
        assert_eq!(step.establisher, 0x1000, "rbp less the frame offset");
        assert_eq!((c.gpr[5], c.rip, c.rsp()), (0x7777, 0x4242, 0x1030));
    }

    #[test]
    fn a_machine_frame_takes_rip_and_rsp_from_the_frame_without_popping_a_return() {
        let xdata = [0x01, 0, 2, 0, 0, 0x12, 0, 0x0a];
        let image = Image::new(&[0x90], &xdata);
        let mut c = context(0x1000);
        let stack = Stack(vec![(0x1010, 0xfeed), (0x1028, 0x9000)]);
        image.unwind(UNW_FLAG_EHANDLER, 0x101, &mut c, &stack).unwrap();
        assert_eq!((c.rip, c.rsp()), (0xfeed, 0x9000));
    }

    #[test]
    fn a_chained_record_continues_with_its_parent_codes_and_handler() {
        let mut image = Image::new(&[0x90; 8], &[0x01 | (0x04 << 3), 0, 1, 0, 0, 0x22, 0, 0]);
        let chained = [0x00u32, 0x100, 0x900];
        for (i, w) in chained.iter().enumerate() {
            image.bytes[0x808 + i * 4..0x80c + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        image.bytes[0x900..0x90c].copy_from_slice(&[0x09, 1, 1, 0, 1, 0x30, 0, 0, 0x40, 0x0a, 0, 0]);
        let mut c = context(0x1000);
        let stack = Stack(vec![(0x1018, 0xbbbb), (0x1020, 0x4242)]);
        let step = image.unwind(UNW_FLAG_EHANDLER, 0x104, &mut c, &stack).unwrap();
        assert_eq!((c.gpr[3], c.rip, c.rsp()), (0xbbbb, 0x4242, 0x1028));
        assert_eq!(step.handler as u64, image.base() + 0xa40);
    }

    #[test]
    fn a_missing_saved_register_is_named() {
        let image = Image::new(&PROLOG, &PROLOG_XDATA);
        let mut c = context(0x1000);
        assert_eq!(
            image.unwind(UNW_FLAG_EHANDLER, 0x10c, &mut c, &Stack(Vec::new())),
            Err(UnwindError::MissingMemory(0x1010))
        );
    }
}
