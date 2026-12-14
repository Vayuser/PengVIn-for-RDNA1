
use pengvin_loader::{
    DLL_PROCESS_ATTACH, ImportResolver, NativeTitleDlls, Resolution, RuntimeFunction, TebPeb, add_function_table,
    map_native_title, proc_address, run_module_tls_callbacks,
};
use pengvin_pe::ImportSymbol;

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl cxx_test_base",
    "cxx_test_base:",

    // cxx_test_try(rcx = a function that throws, rdx = its argument): 0 if it returned,
    // 0xca7c4 from the catch's continuation if it threw.
    ".globl cxx_test_try",
    "cxx_test_try:",
    "push rbx",
    "sub rsp, 0x30",
    "mov qword ptr [rsp + 0x28], -2",
    "cxx_test_try_begin:",
    "mov rax, rcx",
    "mov rcx, rdx",
    "call rax",
    "nop",
    "cxx_test_try_end:",
    "xor eax, eax",
    "add rsp, 0x30",
    "pop rbx",
    "ret",
    "cxx_test_continuation:",
    "mov eax, 0xca7c4",
    "add rsp, 0x30",
    "pop rbx",
    "ret",
    "cxx_test_try_function_end:",

    "cxx_test_catch:",
    "lea rax, [rip + cxx_test_continuation]",
    "ret",
    "cxx_test_catch_end:",

    "cxx_test_handler:",
    "jmp qword ptr [rip + {frame_handler}]",

    ".p2align 2",
    "cxx_test_try_xdata:",
    ".byte 0x19, 5, 2, 0",
    ".byte 5, 0x52, 1, 0x30",
    ".long cxx_test_handler - cxx_test_base",
    ".long cxx_test_funcinfo - cxx_test_base",
    "cxx_test_catch_xdata:",
    ".byte 0x01, 0, 0, 0",

    // FuncInfo (magic 0x19930522, /EHs): two states, one try block (state 0) with one catch (...).
    "cxx_test_funcinfo:",
    ".long 0x19930522",
    ".long 2",
    ".long cxx_test_unwind_map - cxx_test_base",
    ".long 1",
    ".long cxx_test_try_map - cxx_test_base",
    ".long 3",
    ".long cxx_test_ip_map - cxx_test_base",
    ".long 0x28",
    ".long 0",
    ".long 1",
    "cxx_test_unwind_map:",
    ".long -1, 0",
    ".long -1, 0",
    "cxx_test_try_map:",
    ".long 0, 0, 1, 1, cxx_test_handlers - cxx_test_base",
    "cxx_test_handlers:",
    ".long 0, 0, 0, cxx_test_catch - cxx_test_base, 0x20",
    "cxx_test_ip_map:",
    ".long cxx_test_try - cxx_test_base, -1",
    ".long cxx_test_try_begin - cxx_test_base, 0",
    ".long cxx_test_try_end - cxx_test_base, -1",

    ".p2align 2",
    ".globl cxx_test_functions",
    "cxx_test_functions:",
    ".long cxx_test_try - cxx_test_base",
    ".long cxx_test_try_function_end - cxx_test_base",
    ".long cxx_test_try_xdata - cxx_test_base",
    ".long cxx_test_catch - cxx_test_base",
    ".long cxx_test_catch_end - cxx_test_base",
    ".long cxx_test_catch_xdata - cxx_test_base",
    frame_handler = sym FRAME_HANDLER,
);

static mut FRAME_HANDLER: usize = 0;

unsafe extern "win64" {
    fn cxx_test_try(thrower: usize, argument: *const u8) -> u32;
}

unsafe extern "C" {
    static cxx_test_base: u8;
    static cxx_test_functions: [RuntimeFunction; 2];
}

struct Nothing;

impl ImportResolver for Nothing {
    fn resolve(&self, _: &str, _: &ImportSymbol) -> Resolution {
        Resolution::Missing
    }
}

fn stack() -> (usize, usize) {
    let stack = pengvin_linux::sys::stack().unwrap();
    (stack.start, stack.end)
}

#[test]
#[ignore = "reads the title's msvcp140 and vcruntime140 from config.toml's game"]
fn a_throw_from_the_titles_runtime_is_caught_by_its_catch() {
    let dir = pengvin_core::paths::configured("game").expect("game in config.toml: the title's folder");
    let wanted = |dll: &str| dll.to_ascii_lowercase().starts_with("vcruntime140");
    // SAFETY: nothing else is mapped in this test process.
    let title = unsafe { map_native_title(&dir.join("msvcp140.dll"), &wanted) }.unwrap();
    let names: Vec<&str> = title.dlls.iter().map(|d| d.name.as_str()).collect();
    assert!(names.iter().any(|n| n.eq_ignore_ascii_case("vcruntime140.dll")), "{names:?}");
    for (name, bound) in title.bind(&NativeTitleDlls { inner: &Nothing, dlls: &title.dlls }).unwrap() {
        eprintln!("bound {name}: {} win32, {} missing {:?}", bound.win32, bound.missing.len(), bound.missing);
    }
    // SAFETY: bound above, no title code has run.
    unsafe { title.finish() }.unwrap();

    let vcruntime = title.dlls.iter().find(|d| d.name.eq_ignore_ascii_case("vcruntime140.dll")).unwrap();
    let none = |_: &str, _: &str| None;
    let frame_handler = proc_address(vcruntime.image_base as usize, "__CxxFrameHandler3", &none).unwrap();
    let main = title.main.image_base as usize;
    let thrower = proc_address(main, "?_Xout_of_range@std@@YAXPEBD@Z", &none).unwrap();
    // SAFETY: written before any code reads it.
    unsafe { FRAME_HANDLER = frame_handler };
    // SAFETY: the table and the code it describes are part of this test binary.
    assert!(unsafe {
        add_function_table(
            std::ptr::addr_of!(cxx_test_functions).cast(),
            2,
            std::ptr::addr_of!(cxx_test_base) as u64,
        )
    });

    let dlls: Vec<(usize, u32)> = title.dlls.iter().map(|d| (d.image_base as usize, d.info.entry_rva)).collect();
    let main_entry = title.main.info.entry_rva;
    let caught = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let (low, high) = stack();
            let _teb = TebPeb::enter(low, high).unwrap();
            for (base, entry) in dlls.into_iter().chain([(main, main_entry)]) {
                run_module_tls_callbacks(base, DLL_PROCESS_ATTACH);
                if entry != 0 {
                    // SAFETY: the DLL's entry point, its imports bound.
                    let dll_main: extern "win64" fn(usize, u32, usize) -> i32 = unsafe { std::mem::transmute(base + entry as usize) };
                    assert_ne!(dll_main(base, DLL_PROCESS_ATTACH, 1), 0, "DllMain of the image at {base:#x}");
                }
            }
            // SAFETY: the catching function above, with the runtime's own thrower.
            unsafe { cxx_test_try(thrower, c"thrown by the test".as_ptr().cast()) }
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(caught, 0xca7c4, "the catch block ran and the function went on at its continuation");
}
