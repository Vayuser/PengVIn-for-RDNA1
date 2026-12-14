//! The pc can be any word of a stack, so the title's tables, unwind data and code are read through `process_vm_readv`: one that cannot be read ends the walk.
//! A table a callback of the title's answers is never called from a dump.

use pengvin_linux::thread::unwind::{self, Foreign, Registers, Stack, Step};

use super::table::{self, Owner};
use super::unwind::{Memory, UnwindError, virtual_unwind, vm_read};
use super::{Context, M128, RSP, UNW_FLAG_NHANDLER};

struct Copy<'a>(&'a dyn Stack);

impl Memory for Copy<'_> {
    fn read(&self, at: u64) -> Option<u64> {
        self.0.read(at)
    }

    fn read128(&self, at: u64) -> Option<M128> {
        Some(M128 { low: self.0.read(at)?, high: self.0.read(at.checked_add(8)?)? })
    }

    unsafe fn image(&self, at: u64, out: &mut [u8]) -> Result<(), UnwindError> {
        if vm_read(at, out) { Ok(()) } else { Err(UnwindError::Unreadable(at)) }
    }
}

pub(crate) fn step(regs: &mut Registers, stack: &dyn Stack) -> Step {
    let Some(found) = table::find(regs.rip) else {
        return Step::NotMine;
    };
    if found.has_callback() {
        return Step::End("callback table");
    }
    let memory = Copy(stack);
    let function = match found.function_read(regs.rip as usize, &memory) {
        Ok(function) => function,
        Err(_) => return Step::End("unreadable unwind data"),
    };
    let Some(function) = function else {
        let Some(ret) = stack.read(regs.rsp()) else {
            return Step::End("stack cut");
        };
        regs.rip = ret;
        regs.gpr[RSP] += 8;
        return Step::Stepped;
    };
    let mut context = Context { gpr: regs.gpr, rip: regs.rip, ..Context::default() };
    // SAFETY: `memory` reads the image through `process_vm_readv`.
    let stepped = unsafe {
        virtual_unwind(UNW_FLAG_NHANDLER, found.base as u64, regs.rip, &function, &mut context, None, &memory)
    };
    match stepped {
        Ok(_) => {
            regs.gpr = context.gpr;
            regs.rip = context.rip;
            Step::Stepped
        }
        Err(UnwindError::MissingMemory(_)) => Step::End("stack cut"),
        Err(UnwindError::BadCode) => Step::End("bad unwind data"),
        Err(UnwindError::Unreadable(_)) => Step::End("unreadable unwind data"),
    }
}

pub(crate) fn name(pc: u64) -> Option<String> {
    let t = table::find(pc).filter(|t| t.owner == Owner::Title)?;
    Some(format!("{}+{:#x}", t.name.replace(' ', "_"), pc as usize - t.base))
}

static FOREIGN: Foreign = Foreign { step, name };

pub(crate) fn register() {
    unwind::set_foreign(&FOREIGN);
}
