#![warn(clippy::undocumented_unsafe_blocks)]

mod btf;

use std::ffi::{CStr, c_char, c_int, c_void};
use std::process::ExitCode;

static OBJECT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/probes.bpf.o"));
const SOCKET: c_int = 3;
const MOST_FDS: usize = 64;
const FDS_A_MESSAGE: usize = 250;
const ASK: usize = 128 + 16;
const MOST_ASKS: usize = 4096;

#[repr(C)]
struct Object(c_void);
#[repr(C)]
struct Program(c_void);
#[repr(C)]
struct Map(c_void);
#[repr(C)]
struct Link(c_void);

unsafe extern "C" {
    fn bpf_object__open_mem(buffer: *const c_void, size: usize, options: *const c_void) -> *mut Object;
    fn bpf_object__load(object: *mut Object) -> c_int;
    fn bpf_object__next_program(object: *const Object, program: *mut Program) -> *mut Program;
    fn bpf_object__find_map_by_name(object: *const Object, name: *const c_char) -> *mut Map;
    fn bpf_map__fd(map: *const Map) -> c_int;
    fn bpf_map__max_entries(map: *const Map) -> u32;
    fn bpf_program__attach(program: *const Program) -> *mut Link;
    fn bpf_program__name(program: *const Program) -> *const c_char;
    fn bpf_link__fd(link: *const Link) -> c_int;
    fn bpf_map_update_elem(fd: c_int, key: *const c_void, value: *const c_void, flags: u64) -> c_int;
    fn bpf_iter_create(link: c_int) -> c_int;
}

fn error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn send(text: &str, fds: &[c_int]) -> Result<(), String> {
    // Words, not bytes: the header written into it must be aligned.
    // SAFETY: `CMSG_SPACE` is arithmetic on its argument.
    let mut space = vec![0u64; (unsafe { libc::CMSG_SPACE(size_of_val(fds) as u32) } as usize).div_ceil(8)];
    let mut iov = libc::iovec { iov_base: text.as_ptr().cast_mut().cast(), iov_len: text.len() };
    // SAFETY: `msghdr` is integers and raw pointers, for which all zeroes is a value.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    if !fds.is_empty() {
        message.msg_control = space.as_mut_ptr().cast();
        message.msg_controllen = size_of_val(&space[..]);
        // SAFETY: `space` is `CMSG_SPACE` of these descriptors, aligned for a `cmsghdr`, so the
        // first header exists and its data holds all of `fds`, which `space` does not overlap.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of_val(fds) as u32) as usize;
            std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(header).cast::<c_int>(), fds.len());
        }
    }
    // SAFETY: `message` points at `iov`, `text` and `space`, all alive across the call, and
    // `sendmsg` only reads them.
    if unsafe { libc::sendmsg(SOCKET, &message, 0) } < 0 {
        return Err(error("handing the probes over"));
    }
    Ok(())
}

fn asked() -> Vec<u8> {
    let mut bytes = vec![0u8; ASK * MOST_ASKS];
    // SAFETY: `recv` writes at most `bytes.len()` bytes into `bytes`.
    let got = unsafe { libc::recv(SOCKET, bytes.as_mut_ptr().cast(), bytes.len(), libc::MSG_DONTWAIT) };
    bytes.truncate(usize::try_from(got).unwrap_or(0) / ASK * ASK);
    bytes
}

fn int(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or_default())
}

fn perf(tgid: u32, asks: &mut [u8]) -> (Vec<c_int>, Vec<String>) {
    let (mut opened, mut failed): (Vec<c_int>, Vec<String>) = (Vec::new(), Vec::new());
    let mut by_ask: Vec<c_int> = Vec::new();
    for (at, ask) in asks.as_chunks_mut::<ASK>().0.iter_mut().enumerate() {
        let (pid, cpu, group) = (int(ask, 128), int(ask, 132), int(ask, 136));
        let leader = usize::try_from(group).ok().and_then(|group| by_ask.get(group).copied()).unwrap_or(-1);
        let allowed = pid == tgid as i32 || (pid == -1 && cpu >= 0);
        let fd = if allowed && (group < 0 || leader >= 0) {
            // SAFETY: `ask` is `ASK` bytes: a 128-byte `perf_event_attr` and three ints. The
            // kernel copies the attr in through its own checks (a bad size is an error, not a
            // fault of ours) and may write the size back, which the mutable borrow allows.
            unsafe { libc::syscall(libc::SYS_perf_event_open, ask.as_mut_ptr(), pid, cpu, leader, libc::c_ulong::from(8u8)) as c_int }
        } else {
            -1
        };
        if fd < 0 {
            let errno = if allowed { std::io::Error::last_os_error().raw_os_error().unwrap_or(0) } else { libc::EPERM };
            failed.push(format!("{at}:{errno}"));
        } else {
            opened.push(fd);
        }
        by_ask.push(fd);
    }
    (opened, failed)
}

fn symbols(link: *mut Link) -> Option<c_int> {
    // SAFETY: `link` is the live link `load` just got from `bpf_program__attach`; never freed.
    let iter = unsafe { bpf_iter_create(bpf_link__fd(link)) };
    if iter < 0 {
        return None;
    }
    // SAFETY: the name is a NUL-terminated literal.
    let memory = unsafe { libc::memfd_create(c"kernel symbols".as_ptr(), libc::MFD_CLOEXEC) };
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        // SAFETY: `read` writes at most `buffer.len()` bytes into `buffer`.
        let got = unsafe { libc::read(iter, buffer.as_mut_ptr().cast(), buffer.len()) };
        if got <= 0 {
            break;
        }
        let mut left = &buffer[..got as usize];
        while !left.is_empty() {
            // SAFETY: `write` reads the `left.len()` bytes of `left`.
            let wrote = unsafe { libc::write(memory, left.as_ptr().cast(), left.len()) };
            if wrote <= 0 {
                break;
            }
            left = &left[wrote as usize..];
        }
    }
    // SAFETY: `iter` is the descriptor opened above, used nowhere after this.
    unsafe { libc::close(iter) };
    (memory >= 0).then_some(memory)
}

fn load(tgid: u32) -> Result<(String, Vec<c_int>), String> {
    // SAFETY: `OBJECT` is `OBJECT.len()` bytes and `'static`; null options mean the defaults.
    let object = unsafe { bpf_object__open_mem(OBJECT.as_ptr().cast(), OBJECT.len(), std::ptr::null()) };
    if object.is_null() {
        return Err(error("opening the kernel probes"));
    }
    // SAFETY: `object` is the non-null object just opened, which nothing closes before exit.
    if unsafe { bpf_object__load(object) } != 0 {
        return Err(error("loading the kernel probes (CAP_BPF and CAP_PERFMON on this file?)"));
    }
    let map = |name: &CStr| {
        // SAFETY: `object` is live (never closed) and `name` is NUL-terminated.
        let map = unsafe { bpf_object__find_map_by_name(object, name.as_ptr()) };
        (!map.is_null()).then_some(map)
    };
    let (Some(target), Some(events)) = (map(c"target"), map(c"events")) else {
        return Err("the kernel probes have no target or events map".to_owned());
    };
    let zero = 0u32;
    // SAFETY: `target` is a map of the live object; `probes.bpf.c` gives it a `u32` key and a
    // `u32` value, which is what the two pointers hold.
    if unsafe { bpf_map_update_elem(bpf_map__fd(target), (&raw const zero).cast(), (&raw const tgid).cast(), 0) } != 0 {
        return Err(error("pointing the kernel probes at the title"));
    }
    let kernel = btf::Kernel::read(&["gpu_sched", "amdgpu", "ttm"]);
    let offsets = [
        kernel.path(&[("drm_sched_job", "s_fence")]),
        kernel.path(&[("drm_sched_job", "sched")]),
        kernel.path(&[("drm_sched_fence", "finished"), ("dma_fence", "context")]),
        kernel.path(&[("drm_sched_fence", "finished"), ("dma_fence", "seqno")]),
        kernel.path(&[("drm_gpu_scheduler", "name")]),
        kernel.path(&[("amdgpu_bo", "tbo"), ("ttm_buffer_object", "base"), ("drm_gem_object", "size")]),
    ];
    let mut unknown = Vec::new();
    if let Some(table) = map(c"offsets") {
        for (at, offset) in offsets.iter().enumerate() {
            let (key, value) = (at as u32, offset.unwrap_or(u64::MAX));
            if offset.is_none() {
                unknown.push(at.to_string());
            }
            // SAFETY: `offsets` takes a `u32` key and a `u64` value in `probes.bpf.c`.
            unsafe { bpf_map_update_elem(bpf_map__fd(table), (&raw const key).cast(), (&raw const value).cast(), 0) };
        }
    }
    // SAFETY: `events` is a map of the live object.
    let mut fds = vec![unsafe { bpf_map__fd(events) }];
    let (mut attached, mut failed) = (Vec::new(), Vec::new());
    let mut symbols_fd = None;
    let mut program = std::ptr::null_mut();
    loop {
        // SAFETY: `program` is null (the first) or the one this call last returned for `object`.
        program = unsafe { bpf_object__next_program(object, program) };
        if program.is_null() || fds.len() >= MOST_FDS {
            break;
        }
        // SAFETY: `program` is non-null, and its name is a NUL-terminated string the object
        // owns, copied out here.
        let name = unsafe { CStr::from_ptr(bpf_program__name(program)) }.to_string_lossy().into_owned();
        // SAFETY: `program` belongs to the loaded object.
        let link = unsafe { bpf_program__attach(program) };
        if link.is_null() {
            failed.push(format!("{name} ({})", std::io::Error::last_os_error()));
            continue;
        }
        if name == "symbols" {
            symbols_fd = symbols(link);
            continue;
        }
        // SAFETY: `link` is non-null and never destroyed.
        fds.push(unsafe { bpf_link__fd(link) });
        attached.push(name);
    }
    // SAFETY: `events` is a map of the live object.
    let bytes = unsafe { bpf_map__max_entries(events) };
    let mut text = format!("ok ringbuf={bytes} attached={} failed={} unknown_offsets={}", attached.join(","), failed.join(","), unknown.join(","));
    if let Some(fd) = symbols_fd {
        text.push_str(&format!(" symbols={}", fds.len()));
        fds.push(fd);
    }
    Ok((text, fds))
}

fn main() -> ExitCode {
    let tgid = std::env::args().nth(1).and_then(|text| text.parse::<u32>().ok());
    let Some(tgid) = tgid.filter(|&tgid| tgid > 0) else {
        eprintln!("pengvin-kernel TGID: run by `pengvin run --profiling`, with the recorder's socket at fd 3");
        return ExitCode::FAILURE;
    };
    let mut asks = asked();
    let sent = match load(tgid) {
        Ok((mut text, fds)) => {
            let (opened, failed) = perf(tgid, &mut asks);
            text.push_str(&format!(" perf_asked={} perf_failed={}", asks.len() / ASK, failed.join(",")));
            send(&text, &fds).and_then(|()| opened.chunks(FDS_A_MESSAGE).try_for_each(|chunk| send("fds", chunk))).and_then(|()| send("end", &[]))
        }
        Err(why) => send(&format!("error {why}"), &[]).and(Err(why)),
    };
    match sent {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("pengvin-kernel: {why}");
            ExitCode::FAILURE
        }
    }
}
