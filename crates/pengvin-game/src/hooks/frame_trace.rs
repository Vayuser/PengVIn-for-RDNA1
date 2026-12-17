use super::{Check, Checks, Function};

#[derive(Debug, Clone, Copy)]
pub struct FrameTrace {
    /// `gfxFrameTrace_Mark(frame, phase, value)` at `0xa1c290`, whose first seven bytes (`push rsi; push rdi; push rbx;
    /// sub rsp, 0x30`) a detour displaces. The title's pace wait (`0x9ef0f0`) calls it with phase 0xb on the thread
    /// that begins each frame, before the frame begins.
    pub mark: Function,
}

impl Checks for FrameTrace {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self { mark } = self;
        mark.push(group, "mark", out);
    }
}
