use std::io;
use std::thread::JoinHandle;

/// Own TEB with its own `StackBase`/`StackLimit`: a thread on the parent's GS base would make MSVC's `__chkstk`
/// in a PE image probe the parent's stack limit down into its guard page.
pub(crate) fn spawn<F, T>(
    class: pengvin_linux::thread::Class,
    name: impl Into<String>,
    f: F,
) -> io::Result<JoinHandle<Result<T, u32>>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    pengvin_win32::thread::spawn_with_teb(class, &name.into(), 0, f)
}

#[cfg(test)]
mod tests {

    const BIG_FRAME: [u8; 72] = [
        0x65, 0x4c, 0x8b, 0x0c, 0x25, 0x10, 0x00, 0x00, 0x00, // mov r9, gs:[0x10]
        0x49, 0x89, 0xe2, // mov r10, rsp
        0x49, 0x81, 0xea, 0x00, 0x00, 0x01, 0x00, // sub r10, 0x10000
        0x4d, 0x39, 0xca, // cmp r10, r9
        0x73, 0x1a, // jae done
        0x49, 0x81, 0xe2, 0x00, 0xf0, 0xff, 0xff, // and r10, -0x1000
        0x4d, 0x89, 0xcb, // mov r11, r9
        0x49, 0x81, 0xeb, 0x00, 0x10, 0x00, 0x00, // probe: sub r11, 0x1000
        0x41, 0xc6, 0x03, 0x00, // mov byte [r11], 0
        0x4d, 0x39, 0xd3, // cmp r11, r10
        0x77, 0xf0, // ja probe
        0x48, 0x81, 0xec, 0x00, 0x00, 0x01, 0x00, // done: sub rsp, 0x10000
        0xc6, 0x04, 0x24, 0x00, // mov byte [rsp], 0
        0x48, 0x81, 0xc4, 0x00, 0x00, 0x01, 0x00, // add rsp, 0x10000
        0x4c, 0x89, 0xc8, // mov rax, r9
        0xc3, // ret
    ];

    type BigFrame = unsafe extern "win64" fn() -> usize;

    fn big_frame() -> BigFrame {
        // SAFETY: a fresh anonymous page, written, then made executable and read-only.
        unsafe {
            let page = libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(page, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(BIG_FRAME.as_ptr(), page.cast::<u8>(), BIG_FRAME.len());
            assert_eq!(libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC), 0);
            std::mem::transmute::<*mut libc::c_void, BigFrame>(page)
        }
    }

    fn stack() -> (usize, usize) {
        let stack = pengvin_linux::sys::stack().unwrap();
        (stack.start, stack.end)
    }

    fn stack_limit() -> usize {
        let limit: usize;
        // SAFETY: GS is this thread's TEB.
        unsafe { std::arch::asm!("mov {}, gs:[0x10]", out(reg) limit) };
        limit
    }

    fn a_big_frame_on_a_host_thread_probes_its_own_stack() {
        let image = Box::leak(Box::new([0u8; 64]));
        let info = pengvin_pe::ImageInfo {
            machine: 0x8664,
            characteristics: 0,
            timestamp: 0,
            subsystem: 0,
            dll_characteristics: 0,
            image_base: 0,
            size_of_image: 0,
            entry_rva: 0,
            stack_reserve: 0,
            stack_commit: 0,
            sections: Vec::new(),
            imports: Vec::new(),
            delay_imports: Vec::new(),
            exports: Vec::new(),
            tls: None,
            has_relocations: false,
            has_exception_table: false,
            has_load_config: false,
            codeview: None,
        };
        // SAFETY: an image with no TLS and no entry point: nothing of it is read or run.
        unsafe { pengvin_loader::set_up_process(&[(image.as_ptr() as usize, &info)]) }.unwrap();
        let f = big_frame();
        let title = pengvin_win32::thread::spawn_title_thread("host thread test", 0, move || {
            let (low, high) = stack();
            assert_eq!(stack_limit(), low, "the title thread's TEB has its own stack's limit");
            let host = super::spawn(pengvin_linux::thread::Class::Present, "pengvin-test", move || {
                let (low, high) = stack();
                // SAFETY: the function reads GS, probes and writes its frame, and returns.
                let limit = unsafe { f() };
                (limit, low, high)
            })
            .unwrap();
            (host.join().unwrap().unwrap(), (low, high))
        })
        .unwrap();
        let ((limit, low, high), parent) = title.join().unwrap().unwrap();
        assert!(
            (low..high).contains(&limit),
            "the host thread's __chkstk read stack limit {limit:#x}, not in its stack {low:#x}..{high:#x} \
             (its parent's stack is {:#x}..{:#x})",
            parent.0,
            parent.1
        );
    }

    #[test]
    fn a_host_thread_runs_a_pe_functions_stack_probe_on_its_own_stack() {
        const CHILD: &str = "own-process";
        const NAME: &str = "host_thread::tests::a_host_thread_runs_a_pe_functions_stack_probe_on_its_own_stack";
        // A child that ran no test also exits 0.
        const RAN: i32 = 42;
        if std::env::args().any(|a| a == CHILD) {
            a_big_frame_on_a_host_thread_probes_its_own_stack();
            std::process::exit(RAN);
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture", "--test-threads=1", CHILD])
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(RAN), "{}\n{text}", out.status);
    }
}
