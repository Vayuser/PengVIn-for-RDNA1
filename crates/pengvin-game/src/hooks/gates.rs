use super::{Check, Checks, Function};

#[derive(Debug, Clone, Copy)]
pub struct GateStore {
    /// The function at `0x44b6b0`, all 23 bytes: it loads the cell's address
    /// from the global `pointer` (0 until the init has run, and it returns
    /// then), loads the counter's value from `counter` and stores it through
    /// the address. It leaves the address in rax and the value in rcx, and a
    /// detour runs the original first and tells what it left. The two
    /// displacements, at 3 and 15, aim at `pointer` and `counter`.
    /// `0x44b6b0`: leaves the cell address in rax and the value in rcx; displacements at 3 and 15.
    pub store: Function,
    /// The init's run from `0x2479321`: it loads the counter at `counter`,
    /// zeroes r8 and esi, and stores the value through rax (`mov [rax], rcx`
    /// at `0x247932d`), then loads an address into rcx. The patch point is
    /// `0x2479330`, the `lea rcx, [rip + ..]` straight after the store: seven
    /// bytes (a 32-bit displacement at offset 3 of the instruction) whose
    /// displaced copy needs its displacement re-aimed. The next instruction,
    /// `0x2479337`, stores rax at `pointer`. The checked run covers the store
    /// and the instruction after it, so the patch point follows from the
    /// bytes compared. No branch in the enclosing function lands in
    /// `0x2479330..0x2479337`.
    /// Patch point `0x2479330` (`lea rcx, [rip + ..]`, 7 bytes, displacement at 3) after the store at `0x247932d`.
    pub init: Function,
    pub pointer: usize,
    pub counter: usize,
}

impl Checks for GateStore {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            store,
            init,
            pointer: _,
            counter: _,
        } = self;
        store.push(group, "store", out);
        init.push(group, "init", out);
    }
}
