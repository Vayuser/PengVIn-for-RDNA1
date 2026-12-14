
use std::ffi::{CStr, c_int, c_void};
use std::sync::OnceLock;

use gimli::{
    BaseAddresses, CfaRule, EhFrame, EhFrameHdr, Encoding, EndianSlice, EvaluationResult, Format,
    LittleEndian, Location, ParsedEhFrameHdr, Pointer, Register, RegisterRule, UnwindContext,
    UnwindExpression, UnwindSection, Value,
};

pub use super::collect::{RBP, RSP, Registers};

pub trait Stack {
    fn read(&self, at: u64) -> Option<u64>;
}

pub struct Copied<'a> {
    pub base: u64,
    pub bytes: &'a [u8],
}

impl Stack for Copied<'_> {
    fn read(&self, at: u64) -> Option<u64> {
        let at = usize::try_from(at.checked_sub(self.base)?).ok()?;
        let word = self.bytes.get(at..at.checked_add(8)?)?;
        Some(u64::from_le_bytes(word.try_into().ok()?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Stepped,
    NotMine,
    End(&'static str),
}

pub struct Foreign {
    pub step: fn(&mut Registers, &dyn Stack) -> Step,
    pub name: fn(u64) -> Option<String>,
}

static FOREIGN: OnceLock<&'static Foreign> = OnceLock::new();

pub fn set_foreign(foreign: &'static Foreign) {
    let _ = FOREIGN.set(foreign);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Registers,
    Cfi,
    Foreign,
    FramePointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub pc: u64,
    pub how: How,
}

#[derive(Debug)]
pub struct Walk {
    pub frames: Vec<Frame>,
    pub end: Option<&'static str>,
}

const FRAMES: usize = 64;

type Slice = EndianSlice<'static, LittleEndian>;

struct Cfi {
    hdr: ParsedEhFrameHdr<Slice>,
    eh_frame: EhFrame<Slice>,
    bases: BaseAddresses,
}

struct Object {
    name: String,
    bias: u64,
    loads: Vec<(u64, u64)>,
    cfi: Option<Cfi>,
}

/// The loaded ELF objects (the program, its libraries, the vDSO) and their CFI. Read once per
/// collection: an object unloaded while a walk reads it is not guarded against.
pub struct Objects(Vec<Object>);

enum Fail {
    Cut,
    NoCfi,
}

const DWARF: [usize; 16] = [0, 2, 1, 3, 6, 7, 5, 4, 8, 9, 10, 11, 12, 13, 14, 15];
const RA: u16 = 16;

fn get(regs: &Registers, register: Register) -> Result<u64, Fail> {
    match register.0 {
        r @ 0..16 => Ok(regs.gpr[DWARF[r as usize]]),
        RA => Ok(regs.rip),
        _ => Err(Fail::NoCfi),
    }
}

unsafe extern "C" fn each_object(
    info: *mut libc::dl_phdr_info,
    _: usize,
    out: *mut c_void,
) -> c_int {
    // SAFETY: `dl_iterate_phdr`'s arguments; `out` is the `Vec` `Objects::load` passed.
    let (info, out) = unsafe { (&*info, &mut *(out as *mut Vec<Object>)) };
    let bias = info.dlpi_addr;
    // SAFETY: the object's program headers.
    let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
    let loads: Vec<(u64, u64)> = headers
        .iter()
        .filter(|h| h.p_type == libc::PT_LOAD)
        .map(|h| (bias + h.p_vaddr, bias + h.p_vaddr + h.p_memsz))
        .collect();
    let hdr = headers
        .iter()
        .find(|h| h.p_type == libc::PT_GNU_EH_FRAME)
        .map(|h| (bias + h.p_vaddr, h.p_memsz));
    // SAFETY: a mapped object's `.eh_frame_hdr`, and its `.eh_frame` up to the end of the
    // segment holding it; they stay mapped while the object is loaded.
    let cfi = hdr.and_then(|(at, len)| unsafe { cfi(at, len, &loads) });
    let name = if info.dlpi_name.is_null() {
        String::new()
    } else {
        // SAFETY: a C string, not null.
        unsafe { CStr::from_ptr(info.dlpi_name) }.to_string_lossy().into_owned()
    };
    let name = if name.is_empty() {
        std::fs::read_link("/proc/self/exe")
            .ok()
            .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "main".to_owned())
    } else {
        name.rsplit('/').next().unwrap_or(&name).to_owned()
    };
    out.push(Object {
        name,
        bias,
        loads,
        cfi,
    });
    0
}

/// # Safety
/// `at..at + len` is a mapped `.eh_frame_hdr` and `loads` its object's mapped segments.
unsafe fn cfi(at: u64, len: u64, loads: &[(u64, u64)]) -> Option<Cfi> {
    // SAFETY: the caller's contract.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len as usize) };
    let bases = BaseAddresses::default().set_eh_frame_hdr(at);
    let hdr = EhFrameHdr::new(bytes, LittleEndian).parse(&bases, 8).ok()?;
    let (Pointer::Direct(frame) | Pointer::Indirect(frame)) = hdr.eh_frame_ptr();
    let end = loads.iter().find(|&&(s, e)| s <= frame && frame < e)?.1;
    // SAFETY: from `.eh_frame` to the end of its segment, mapped.
    let section = unsafe { std::slice::from_raw_parts(frame as *const u8, (end - frame) as usize) };
    let mut eh_frame = EhFrame::new(section, LittleEndian);
    eh_frame.set_address_size(8);
    Some(Cfi {
        hdr,
        eh_frame,
        bases: bases.set_eh_frame(frame),
    })
}

impl Objects {
    pub fn load() -> Self {
        let mut out: Vec<Object> = Vec::new();
        // SAFETY: `each_object` pushes into `out`, which outlives the call.
        unsafe { libc::dl_iterate_phdr(Some(each_object), (&mut out as *mut Vec<Object>).cast()) };
        Self(out)
    }

    fn at(&self, pc: u64) -> Option<&Object> {
        self.0
            .iter()
            .find(|o| o.loads.iter().any(|&(s, e)| s <= pc && pc < e))
    }

    pub fn name(&self, pc: u64, lookup: u64) -> String {
        if let Some(name) = FOREIGN.get().and_then(|f| (f.name)(pc)) {
            return name;
        }
        let Some(object) = self.at(lookup) else {
            return format!("{pc:#x}");
        };
        let mut name = format!("{}+{:#x}", object.name, pc - object.bias);
        let mut info = libc::Dl_info {
            dli_fname: std::ptr::null(),
            dli_fbase: std::ptr::null_mut(),
            dli_sname: std::ptr::null(),
            dli_saddr: std::ptr::null_mut(),
        };
        // SAFETY: `dladdr` only looks `lookup` up (any address is fine) and fills `info` or answers 0.
        if unsafe { libc::dladdr(lookup as *const c_void, &mut info) } != 0
            && !info.dli_sname.is_null()
        {
            // SAFETY: a C string `dladdr` answered.
            let symbol = unsafe { CStr::from_ptr(info.dli_sname) }.to_string_lossy();
            name += &format!(" ({symbol})");
        }
        name
    }

    /// Steps `regs` to the caller by CFI. `exact`: the pc is not a return address (the first
    /// frame, or one a signal interrupted). `Ok(None)` at the outermost frame, else whether the
    /// frame stepped was a signal trampoline.
    fn step(
        &self,
        regs: &mut Registers,
        stack: &dyn Stack,
        exact: bool,
        ctx: &mut UnwindContext<usize>,
    ) -> Result<Option<bool>, Fail> {
        let pc = if exact {
            regs.rip
        } else {
            regs.rip.wrapping_sub(1)
        };
        let cfi = self
            .at(pc)
            .and_then(|o| o.cfi.as_ref())
            .ok_or(Fail::NoCfi)?;
        let table = cfi.hdr.table().ok_or(Fail::NoCfi)?;
        let fde = table
            .fde_for_address(&cfi.eh_frame, &cfi.bases, pc, EhFrame::cie_from_offset)
            .ok().ok_or(Fail::NoCfi)?;
        let signal = fde.cie().is_signal_trampoline();
        let row = fde
            .unwind_info_for_address(&cfi.eh_frame, &cfi.bases, ctx, pc)
            .ok().ok_or(Fail::NoCfi)?;
        let old = *regs;
        let eval = |e: &UnwindExpression<usize>, initial: Option<u64>| {
            evaluate(cfi, e, initial, &old, stack)
        };
        let cfa = match row.cfa() {
            CfaRule::RegisterAndOffset { register, offset } => {
                get(&old, *register)?.wrapping_add(*offset as u64)
            }
            CfaRule::Expression(e) => eval(e, None)?,
        };
        regs.gpr[RSP] = cfa;
        for column in 0..=RA {
            let value = match row.register(Register(column)) {
                None if column == RA => stack.read(cfa.wrapping_sub(8)).ok_or(Fail::Cut)?,
                None | Some(RegisterRule::SameValue | RegisterRule::Architectural) => continue,
                Some(RegisterRule::Undefined) if column == RA => return Ok(None),
                Some(RegisterRule::Undefined) => continue,
                Some(RegisterRule::Offset(n)) => {
                    stack.read(cfa.wrapping_add(n as u64)).ok_or(Fail::Cut)?
                }
                Some(RegisterRule::ValOffset(n)) => cfa.wrapping_add(n as u64),
                Some(RegisterRule::Register(r)) => get(&old, r)?,
                Some(RegisterRule::Expression(e)) => {
                    stack.read(eval(&e, Some(cfa))?).ok_or(Fail::Cut)?
                }
                Some(RegisterRule::ValExpression(e)) => eval(&e, Some(cfa))?,
                Some(RegisterRule::Constant(c)) => c,
            };
            if column == RA {
                regs.rip = value;
            } else {
                regs.gpr[DWARF[column as usize]] = value;
            }
        }
        Ok(Some(signal))
    }
}

fn evaluate(
    cfi: &Cfi,
    expression: &UnwindExpression<usize>,
    initial: Option<u64>,
    regs: &Registers,
    stack: &dyn Stack,
) -> Result<u64, Fail> {
    let expression = expression.get(&cfi.eh_frame).ok().ok_or(Fail::NoCfi)?;
    let mut eval = expression.evaluation(Encoding {
        format: Format::Dwarf32,
        version: 4,
        address_size: 8,
    });
    if let Some(value) = initial {
        eval.set_initial_value(value);
    }
    let mut result = eval.evaluate();
    loop {
        result = match result.ok().ok_or(Fail::NoCfi)? {
            EvaluationResult::Complete => break,
            EvaluationResult::RequiresMemory { address, size, .. } => {
                let word = stack.read(address).ok_or(Fail::Cut)?;
                let word = if size < 8 {
                    word & ((1 << (size * 8)) - 1)
                } else {
                    word
                };
                eval.resume_with_memory(Value::Generic(word))
            }
            EvaluationResult::RequiresRegister { register, .. } => {
                eval.resume_with_register(Value::Generic(get(regs, register)?))
            }
            _ => return Err(Fail::NoCfi),
        };
    }
    match eval.as_result() {
        [piece] => match piece.location {
            Location::Address { address } => Ok(address),
            _ => Err(Fail::NoCfi),
        },
        _ => Err(Fail::NoCfi),
    }
}

/// Steps `regs` by the frame pointer: `[rbp]` is the caller's rbp, `[rbp + 8]` its return
/// address. False when rbp does not point into the copy above rsp.
fn frame_pointer(regs: &mut Registers, stack: &dyn Stack) -> bool {
    let rbp = regs.gpr[RBP];
    if rbp < regs.rsp() || rbp & 7 != 0 {
        return false;
    }
    let (Some(caller), Some(ret)) = (stack.read(rbp), stack.read(rbp + 8)) else {
        return false;
    };
    regs.gpr[RBP] = caller;
    regs.gpr[RSP] = rbp + 16;
    regs.rip = ret;
    true
}

pub fn walk(mut regs: Registers, stack: &dyn Stack, objects: &Objects) -> Walk {
    let foreign = FOREIGN.get();
    let mut frames = vec![Frame {
        pc: regs.rip,
        how: How::Registers,
    }];
    let mut exact = true;
    let mut ctx = UnwindContext::new();
    let end = |frames, why| Walk {
        frames,
        end: Some(why),
    };
    while frames.len() < FRAMES {
        let how = match foreign.map_or(Step::NotMine, |f| (f.step)(&mut regs, stack)) {
            Step::Stepped => {
                exact = false;
                How::Foreign
            }
            Step::End(why) => return end(frames, why),
            Step::NotMine => match objects.step(&mut regs, stack, exact, &mut ctx) {
                Ok(Some(signal)) => {
                    exact = signal;
                    How::Cfi
                }
                Ok(None) => return Walk { frames, end: None },
                Err(Fail::Cut) => return end(frames, "stack cut"),
                Err(Fail::NoCfi) if frame_pointer(&mut regs, stack) => {
                    exact = false;
                    How::FramePointer
                }
                Err(Fail::NoCfi) => return end(frames, "no unwind data"),
            },
        };
        if regs.rip == 0 {
            return Walk { frames, end: None };
        }
        frames.push(Frame { pc: regs.rip, how });
    }
    end(frames, "64 frames shown")
}
