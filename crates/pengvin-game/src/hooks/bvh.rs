use super::{CallSite, Check, Checks, Function};

#[derive(Debug, Clone, Copy)]
pub struct Bvh {
    /// Call at `0x5b1a71a` (rcx = size, rax = block, never null).
    pub backing_call: CallSite,
    /// Call at `0x5b1a79d` on a resize (rcx = old block).
    pub free_call: CallSite,
    /// Call at `0x2483991` in teardown `0x2482c70` (rcx = block from global `0x75a47e8`).
    pub teardown_call: CallSite,
    /// `0x56abf90` `xmem_alloc_wc_256_or_break`; other callers exist, so ours calls it by address.
    pub backing: Function,
    /// `0xbfafa0`, a jump to `0xbfafb0`.
    pub free: Function,
}

impl Checks for Bvh {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            backing_call,
            free_call,
            teardown_call,
            backing,
            free,
        } = self;
        backing_call.push(group, "backing_call", out);
        free_call.push(group, "free_call", out);
        teardown_call.push(group, "teardown_call", out);
        backing.push(group, "backing", out);
        free.push(group, "free", out);
    }
}
