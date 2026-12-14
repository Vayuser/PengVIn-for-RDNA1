use gimli::{
    BaseAddresses, CfaRule, EhFrame, EhFrameHdr, Encoding, EndianSlice, EvaluationResult, Format, LittleEndian,
    Location, ParsedEhFrameHdr, Register, RegisterRule, UnwindContext, UnwindExpression, UnwindSection, Value,
};
use object::{Object, ObjectSection};

pub const RSP: usize = 4;
pub const RBP: usize = 5;
const DWARF: [usize; 16] = [0, 2, 1, 3, 6, 7, 5, 4, 8, 9, 10, 11, 12, 13, 14, 15];
const RA: u16 = 16;

type Slice = EndianSlice<'static, LittleEndian>;

#[derive(Clone, Copy, Default)]
pub struct Registers {
    pub gpr: [u64; 16],
    pub rip: u64,
}

pub enum Fail {
    Cut,
    NoCfi,
}

pub struct Cfi {
    hdr: ParsedEhFrameHdr<Slice>,
    eh_frame: EhFrame<Slice>,
    bases: BaseAddresses,
}

impl Cfi {
    pub fn parse(data: &'static [u8]) -> Option<Self> {
        let file = object::File::parse(data).ok()?;
        let section = |name: &str| {
            let section = file.section_by_name(name)?;
            Some((section.address(), section.data().ok()?))
        };
        let (hdr_at, hdr) = section(".eh_frame_hdr")?;
        let (frame_at, frame) = section(".eh_frame")?;
        let mut bases = BaseAddresses::default().set_eh_frame_hdr(hdr_at).set_eh_frame(frame_at);
        if let Some((text, _)) = section(".text") {
            bases = bases.set_text(text);
        }
        if let Some((got, _)) = section(".got") {
            bases = bases.set_got(got);
        }
        let hdr = EhFrameHdr::new(hdr, LittleEndian).parse(&bases, 8).ok()?;
        hdr.table()?;
        let mut eh_frame = EhFrame::new(frame, LittleEndian);
        eh_frame.set_address_size(8);
        Some(Self { hdr, eh_frame, bases })
    }

    pub fn step(
        &self,
        bias: u64,
        regs: &mut Registers,
        exact: bool,
        stack: &dyn Fn(u64) -> Option<u64>,
        ctx: &mut UnwindContext<usize>,
    ) -> Result<Option<bool>, Fail> {
        let pc = if exact { regs.rip } else { regs.rip.wrapping_sub(1) }.wrapping_sub(bias);
        let table = self.hdr.table().ok_or(Fail::NoCfi)?;
        let fde = table
            .fde_for_address(&self.eh_frame, &self.bases, pc, EhFrame::cie_from_offset)
            .map_err(|_| Fail::NoCfi)?;
        let signal = fde.cie().is_signal_trampoline();
        let row = fde.unwind_info_for_address(&self.eh_frame, &self.bases, ctx, pc).map_err(|_| Fail::NoCfi)?;
        let old = *regs;
        let get = |register: Register| match register.0 {
            r @ 0..16 => Ok(old.gpr[DWARF[r as usize]]),
            RA => Ok(old.rip),
            _ => Err(Fail::NoCfi),
        };
        let eval = |expression: &UnwindExpression<usize>, initial: Option<u64>| {
            self.evaluate(expression, initial, &old, stack)
        };
        let cfa = match row.cfa() {
            CfaRule::RegisterAndOffset { register, offset } => get(*register)?.wrapping_add(*offset as u64),
            CfaRule::Expression(expression) => eval(expression, None)?,
        };
        regs.gpr[RSP] = cfa;
        for column in 0..=RA {
            let value = match row.register(Register(column)) {
                None if column == RA => stack(cfa.wrapping_sub(8)).ok_or(Fail::Cut)?,
                None | Some(RegisterRule::SameValue | RegisterRule::Architectural) => continue,
                Some(RegisterRule::Undefined) if column == RA => return Ok(None),
                Some(RegisterRule::Undefined) => continue,
                Some(RegisterRule::Offset(n)) => stack(cfa.wrapping_add(n as u64)).ok_or(Fail::Cut)?,
                Some(RegisterRule::ValOffset(n)) => cfa.wrapping_add(n as u64),
                Some(RegisterRule::Register(r)) => get(r)?,
                Some(RegisterRule::Expression(e)) => stack(eval(&e, Some(cfa))?).ok_or(Fail::Cut)?,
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

    fn evaluate(
        &self,
        expression: &UnwindExpression<usize>,
        initial: Option<u64>,
        regs: &Registers,
        stack: &dyn Fn(u64) -> Option<u64>,
    ) -> Result<u64, Fail> {
        let expression = expression.get(&self.eh_frame).map_err(|_| Fail::NoCfi)?;
        let mut eval = expression.evaluation(Encoding { format: Format::Dwarf32, version: 4, address_size: 8 });
        if let Some(value) = initial {
            eval.set_initial_value(value);
        }
        let mut result = eval.evaluate();
        loop {
            result = match result.map_err(|_| Fail::NoCfi)? {
                EvaluationResult::Complete => break,
                EvaluationResult::RequiresMemory { address, size, .. } => {
                    let word = stack(address).ok_or(Fail::Cut)?;
                    let word = if size < 8 { word & ((1 << (size * 8)) - 1) } else { word };
                    eval.resume_with_memory(Value::Generic(word))
                }
                EvaluationResult::RequiresRegister { register, .. } => {
                    let value = match register.0 {
                        r @ 0..16 => regs.gpr[DWARF[r as usize]],
                        RA => regs.rip,
                        _ => return Err(Fail::NoCfi),
                    };
                    eval.resume_with_register(Value::Generic(value))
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
}

pub fn frame_pointer(regs: &mut Registers, stack: &dyn Fn(u64) -> Option<u64>) -> bool {
    let rbp = regs.gpr[RBP];
    if rbp < regs.gpr[RSP] || rbp & 7 != 0 {
        return false;
    }
    let (Some(caller), Some(ret)) = (stack(rbp), stack(rbp + 8)) else {
        return false;
    };
    regs.gpr[RBP] = caller;
    regs.gpr[RSP] = rbp + 16;
    regs.rip = ret;
    true
}

pub fn leaf(regs: &mut Registers, stack: &dyn Fn(u64) -> Option<u64>) -> bool {
    let Some(ret) = stack(regs.gpr[RSP]) else {
        return false;
    };
    regs.rip = ret;
    regs.gpr[RSP] += 8;
    true
}
