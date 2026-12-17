
use std::collections::HashMap;

/// What one key emitted: `instructions` are its SPIR-V instructions (not words: an instruction takes one word or
/// more), `blocks` its `OpLabel`s, `branches` its `OpBranchConditional`s and `OpSwitch`es, `calls` its `OpFunctionCall`s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub instructions: u64,
    pub blocks: u64,
    pub branches: u64,
    pub calls: u64,
}

impl std::ops::AddAssign for Count {
    fn add_assign(&mut self, other: Self) {
        self.instructions += other.instructions;
        self.blocks += other.blocks;
        self.branches += other.branches;
        self.calls += other.calls;
    }
}

pub(crate) type Key = (&'static str, &'static str);
pub type Tally = HashMap<Key, Count>;

pub const OUTSIDE: &str = "(outside an instruction)";
pub const FUNCTION: &str = "(outlined function)";
pub const OP: &str = "op";

/// The tally's rows, largest first by blocks or by instructions (the other breaks a tie, then the names).
fn sorted(tally: &Tally, by_blocks: bool) -> Vec<((&'static str, &'static str), Count)> {
    let size = |c: &Count| if by_blocks { (c.blocks, c.instructions) } else { (c.instructions, c.blocks) };
    let mut rows: Vec<_> = tally.iter().map(|(&key, &count)| (key, count)).collect();
    rows.sort_by(|a, b| size(&b.1).cmp(&size(&a.1)).then(a.0.cmp(&b.0)));
    rows
}

/// `op helper instructions blocks branches calls`, tab separated, one row per key and a last row for the total.
pub fn table(tally: &Tally, by_blocks: bool) -> String {
    let mut total = Count::default();
    let mut text = String::from("op\thelper\tinstructions\tblocks\tbranches\tcalls\n");
    for ((op, helper), c) in sorted(tally, by_blocks) {
        text += &format!("{op}\t{helper}\t{}\t{}\t{}\t{}\n", c.instructions, c.blocks, c.branches, c.calls);
        total += c;
    }
    text + &format!("total\t\t{}\t{}\t{}\t{}\n", total.instructions, total.blocks, total.branches, total.calls)
}

#[cfg(feature = "op-tally")]
mod on {
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub(super) static COUNTING: Cell<bool> = const { Cell::new(false) };
        pub(super) static OP: Cell<&'static str> = const { Cell::new(super::OUTSIDE) };
        pub(super) static HELPER: Cell<Option<&'static str>> = const { Cell::new(None) };
        pub(super) static TALLY: RefCell<super::Tally> = RefCell::new(super::Tally::new());
    }
}

pub const fn counts() -> bool {
    cfg!(feature = "op-tally")
}

pub fn start() {
    #[cfg(feature = "op-tally")]
    {
        on::COUNTING.with(|c| c.set(true));
        on::TALLY.with(|t| t.borrow_mut().clear());
    }
}

pub fn take() -> Tally {
    #[cfg(feature = "op-tally")]
    {
        on::COUNTING.with(|c| c.set(false));
        on::TALLY.with(|t| std::mem::take(&mut *t.borrow_mut()))
    }
    #[cfg(not(feature = "op-tally"))]
    Tally::new()
}

#[cfg(feature = "op-tally")]
#[inline(always)]
pub(crate) fn current() -> Option<Key> {
    on::COUNTING
        .with(|c| c.get())
        .then(|| (on::OP.with(|o| o.get()), on::HELPER.with(|h| h.get()).unwrap_or(OP)))
}

#[cfg(feature = "op-tally")]
pub(crate) fn record_module(words: &[u32], owners: &[Key]) {
    use super::ops::{OP_BRANCH_CONDITIONAL, OP_FUNCTION_CALL, OP_LABEL, OP_SWITCH};
    on::TALLY.with(|t| {
        let mut t = t.borrow_mut();
        let mut at = 5;
        let mut k = 0;
        while at < words.len() {
            let opcode = words[at] & 0xffff;
            let len = (words[at] >> 16) as usize;
            let count = t.entry(owners[k]).or_default();
            count.instructions += 1;
            match opcode {
                OP_LABEL => count.blocks += 1,
                OP_BRANCH_CONDITIONAL | OP_SWITCH => count.branches += 1,
                OP_FUNCTION_CALL => count.calls += 1,
                _ => {}
            }
            at += len;
            k += 1;
        }
        debug_assert_eq!(k, owners.len());
    });
}

/// What the module's instructions are charged to, restored when it drops.
#[must_use]
pub(crate) struct OpGuard(#[cfg(feature = "op-tally")] (&'static str, Option<&'static str>));

#[inline(always)]
pub(crate) fn op(name: &'static str) -> OpGuard {
    within(name, None)
}

/// Code that opens blocks outside any instruction: charged to `helper` under the GFX op `name` that owns it (a
/// branch, or `OUTSIDE`).
#[inline(always)]
pub(crate) fn structure(name: &'static str, helper: &'static str) -> OpGuard {
    within(name, Some(helper))
}

/// A helper function's body, emitted the first time something calls it: charged to the function, not to the
/// op that happened to call first.
#[inline(always)]
pub(crate) fn function(helper: &'static str) -> OpGuard {
    within(FUNCTION, Some(helper))
}

#[inline(always)]
fn within(_name: &'static str, _helper: Option<&'static str>) -> OpGuard {
    #[cfg(feature = "op-tally")]
    {
        let before = (on::OP.with(|o| o.replace(_name)), on::HELPER.with(|h| h.replace(_helper)));
        OpGuard(before)
    }
    #[cfg(not(feature = "op-tally"))]
    OpGuard()
}

impl Drop for OpGuard {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(feature = "op-tally")]
        {
            on::OP.with(|o| o.set(self.0.0));
            on::HELPER.with(|h| h.set(self.0.1));
        }
    }
}

#[must_use]
pub(crate) struct HelperGuard(#[cfg(feature = "op-tally")] Option<&'static str>);

#[inline(always)]
pub(crate) fn helper(_name: &'static str) -> HelperGuard {
    #[cfg(feature = "op-tally")]
    {
        HelperGuard(on::HELPER.with(|h| h.replace(Some(_name))))
    }
    #[cfg(not(feature = "op-tally"))]
    HelperGuard()
}

#[inline(always)]
pub(crate) fn helper_unless_named(_name: &'static str) -> HelperGuard {
    #[cfg(feature = "op-tally")]
    {
        let before = on::HELPER.with(|h| h.get());
        HelperGuard(on::HELPER.with(|h| h.replace(Some(before.unwrap_or(_name)))))
    }
    #[cfg(not(feature = "op-tally"))]
    HelperGuard()
}

impl Drop for HelperGuard {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(feature = "op-tally")]
        on::HELPER.with(|h| h.set(self.0));
    }
}
