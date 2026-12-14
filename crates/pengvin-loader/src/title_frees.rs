use crate::frame_rate::Patched;

const AT: usize = 0x4fb0580;
#[rustfmt::skip]
const BYTES: [u8; 17] = [
    0x48, 0x89, 0xc8, // mov rax, rcx
    0x48, 0x2b, 0x05, 0x5e, 0x6f, 0x63, 0x02, // sub rax, [rip+0x2636f5e] (+0x75e74e8: the heap start)
    0x4c, 0x8b, 0x05, 0x4f, 0x6f, 0x63, 0x02, // mov r8, [rip+0x2636f4f] (+0x75e74e0)
];
const EXIT: usize = 0x4fb05d7;
const RETURN: [u8; 5] = [0xc3, 0xcc, 0xcc, 0xcc, 0xcc];
const PUBLISH: [u8; 17] = [
    0xf0, 0x4c, 0x0f, 0xb1, 0x1d, 0x21, 0x6f, 0x63, 0x02, 0x48, 0x39, 0xc2, 0x48, 0x89, 0xc2, 0x75,
    0xde,
];

#[rustfmt::skip]
fn stub_code(sink: extern "win64" fn(u64)) -> Vec<u8> {
    let mut code = vec![
        0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, // push rax rcx rdx r8-r11
        0x48, 0x83, 0xec, 0x20, // sub rsp, 32 (the entry's rsp is 8 mod 16; seven pushes make it 0)
        0x48, 0xb8, // mov rax, sink
    ];
    code.extend((sink as usize as u64).to_le_bytes());
    code.extend([0xff, 0xd0]); // call rax (rcx: the slot)
    code.extend([0x48, 0x83, 0xc4, 0x20]); // add rsp, 32
    code.extend([0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59, 0x58]); // pops
    code.push(0xc3);
    code
}

/// # Safety
/// `base..base+size` is the title's image, which stays mapped, and no title code runs while it is
/// rewritten.
pub unsafe fn watch(base: usize, size: usize, sink: extern "win64" fn(u64)) -> bool {
    let site = crate::resolution::Site {
        at: AT,
        what: "the title's descriptor free",
        bytes: &BYTES,
    };
    let publish = crate::resolution::Site {
        at: EXIT - PUBLISH.len(),
        what: "the descriptor free-list publication",
        bytes: &PUBLISH,
    };
    let exit = crate::resolution::Site {
        at: EXIT,
        what: "the descriptor free return",
        bytes: &RETURN,
    };
    let matched = [&site, &publish, &exit]
        .into_iter()
        // SAFETY: the caller keeps the image of `size` bytes at `base` mapped, as `matches` asks.
        .map(|s| unsafe { crate::resolution::matches(base, size, s) })
        .find(|result| *result != Patched::Done);
    let done = if let Some(result) = matched {
        result
    } else if let Some(jump) =
        // SAFETY: `emit_near_stub` writes only a fresh stub page of its own, near `base + EXIT`.
        unsafe { crate::near::emit_near_stub("a title free noted", base + EXIT, |_| Some(stub_code(sink))) }
    {
        // SAFETY: the caller keeps the image mapped and runs none of its code while it is
        // rewritten, as `write` asks.
        unsafe { crate::resolution::write(base, size, &exit, &jump) }
    } else {
        Patched::Failed("no stub within reach")
    };
    if done == Patched::Done {
        tracing::info!(
            "the title's descriptor free tells the slot map each slot it gives back"
        );
    } else {
        tracing::warn!(
            ?done,
            "the title's descriptor free is left alone"
        );
    }
    done == Patched::Done
}
