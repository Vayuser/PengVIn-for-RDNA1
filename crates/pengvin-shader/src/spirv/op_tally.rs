
use std::collections::HashMap;

pub type Tally = HashMap<(&'static str, &'static str), u64>;

pub const OUTSIDE: &str = "(outside an instruction)";
pub const OP: &str = "op";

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

#[inline(always)]
pub(crate) fn note() {
    #[cfg(feature = "op-tally")]
    if on::COUNTING.with(|c| c.get()) {
        let key = (on::OP.with(|o| o.get()), on::HELPER.with(|h| h.get()).unwrap_or(OP));
        on::TALLY.with(|t| *t.borrow_mut().entry(key).or_default() += 1);
    }
}

#[must_use]
pub(crate) struct OpGuard(#[cfg(feature = "op-tally")] ());

#[inline(always)]
pub(crate) fn op(_name: &'static str) -> OpGuard {
    #[cfg(feature = "op-tally")]
    {
        on::OP.with(|o| o.set(_name));
        on::HELPER.with(|h| h.set(None));
        OpGuard(())
    }
    #[cfg(not(feature = "op-tally"))]
    OpGuard()
}

impl Drop for OpGuard {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(feature = "op-tally")]
        {
            on::OP.with(|o| o.set(OUTSIDE));
            on::HELPER.with(|h| h.set(None));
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
