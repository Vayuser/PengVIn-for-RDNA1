
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

/// The calling thread's Linux tid. Async-signal-safe.
pub fn tid() -> u32 {
    // SAFETY: `gettid` takes no arguments and cannot fail.
    unsafe { libc::syscall(libc::SYS_gettid) as u32 }
}

pub fn page_size() -> usize {
    // SAFETY: `sysconf` takes an integer name and reads nothing else.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

pub fn uid() -> u32 {
    // SAFETY: no arguments; cannot fail.
    unsafe { libc::getuid() }
}

pub fn euid() -> u32 {
    // SAFETY: no arguments; cannot fail.
    unsafe { libc::geteuid() }
}

pub fn egid() -> u32 {
    // SAFETY: no arguments; cannot fail.
    unsafe { libc::getegid() }
}

/// A CPU mask as the kernel's `cpu_set_t` holds it: bit `c % 64` of word `c / 64` for CPU `c`.
pub type CpuMask = [u64; libc::CPU_SETSIZE as usize / 64];

pub fn affinity(tid: i32) -> io::Result<CpuMask> {
    let mut mask: CpuMask = [0; _];
    // SAFETY: the kernel writes at most `size_of_val(&mask)` bytes into our local `mask`.
    if unsafe { libc::sched_getaffinity(tid, size_of_val(&mask), mask.as_mut_ptr().cast()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mask)
}

pub fn set_affinity(tid: i32, mask: &CpuMask) -> io::Result<()> {
    // SAFETY: the kernel reads `size_of_val(mask)` bytes from the borrowed `mask`.
    if unsafe { libc::sched_setaffinity(tid, size_of_val(mask), mask.as_ptr().cast()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn priority(tid: u32) -> io::Result<i32> {
    // SAFETY: integer arguments only; errno is cleared first so a nice of -1 is told apart
    // from a failure, as getpriority(2) prescribes.
    let nice = unsafe {
        *libc::__errno_location() = 0;
        libc::getpriority(libc::PRIO_PROCESS, tid)
    };
    let error = io::Error::last_os_error();
    if nice == -1 && error.raw_os_error().is_some_and(|code| code != 0) {
        return Err(error);
    }
    Ok(nice)
}

pub fn set_priority(tid: u32, nice: i32) -> io::Result<()> {
    // SAFETY: integer arguments only.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, nice) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn rlimit(resource: libc::__rlimit_resource_t) -> io::Result<(u64, u64)> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the kernel writes one `rlimit` into our local.
    if unsafe { libc::getrlimit(resource, &mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((limit.rlim_cur, limit.rlim_max))
}

pub fn timer_slack() -> io::Result<u64> {
    // SAFETY: integer arguments only.
    let slack = unsafe { libc::prctl(libc::PR_GET_TIMERSLACK, 0, 0, 0, 0) };
    if slack < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(slack as u64)
}

pub fn set_timer_slack(ns: u64) -> io::Result<()> {
    // SAFETY: integer arguments only.
    if unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, ns as libc::c_ulong, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Names the calling thread; the kernel keeps 15 bytes and refuses a longer name.
pub fn set_thread_name(name: &CStr) -> io::Result<()> {
    // SAFETY: our own pthread, and a NUL-terminated name the kernel only reads.
    match unsafe { libc::pthread_setname_np(libc::pthread_self(), name.as_ptr()) } {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// Leaves the process's user and network namespaces for new ones of its own. The kernel refuses
/// it (`EINVAL`) once the process has a second thread.
pub fn unshare_user_net() -> io::Result<()> {
    // SAFETY: integer flags only; these two touch no memory, fd or filesystem state of ours.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn stack() -> io::Result<Range<usize>> {
    let mut address: *mut libc::c_void = std::ptr::null_mut();
    let mut size = 0usize;
    // SAFETY: the attribute is a local the first call initialises and the last destroys; the
    // stack's address and size are written into locals of ours. Nothing is dereferenced.
    let code = unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        match libc::pthread_getattr_np(libc::pthread_self(), &mut attr) {
            0 => {
                let code = libc::pthread_attr_getstack(&attr, &mut address, &mut size);
                libc::pthread_attr_destroy(&mut attr);
                code
            }
            code => code,
        }
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code));
    }
    let low = address as usize;
    Ok(low..low.saturating_add(size))
}

pub fn memfd(name: &CStr, flags: libc::c_uint, bytes: usize) -> io::Result<File> {
    // SAFETY: `name` is NUL-terminated and `memfd_create` reads nothing else; the fd it returns,
    // once it is one, is new and owned by nothing else.
    let fd = unsafe {
        let fd = libc::memfd_create(name.as_ptr(), flags);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let file = File::from(fd);
    file.set_len(bytes as u64)?;
    Ok(file)
}

/// Copies our own memory at `at` into `into` through the kernel, which refuses (`EFAULT`) what
/// is not mapped readable instead of faulting. Says how many bytes it copied.
pub fn read_own(at: usize, into: &mut [u8]) -> io::Result<usize> {
    let local = libc::iovec {
        iov_base: into.as_mut_ptr().cast(),
        iov_len: into.len(),
    };
    let remote = libc::iovec {
        iov_base: at as *mut libc::c_void,
        iov_len: into.len(),
    };
    // SAFETY: the kernel writes at most `into.len()` bytes into the borrowed `into`; the remote
    // side is only read, by the kernel, which checks it and fails rather than fault.
    let read = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(read as usize)
}

pub fn write_profile() {
    #[cfg(profile_generate)]
    {
        unsafe extern "C" {
            fn __llvm_profile_write_file() -> libc::c_int;
        }
        unsafe { __llvm_profile_write_file() };
    }
}

/// Ends the process now with `code`: no destructor, `atexit` handler or stdio flush runs.
/// Async-signal-safe, except in a build made with `-Cprofile-generate`, which writes its
/// profile first.
pub fn exit_now(code: i32) -> ! {
    write_profile();
    // SAFETY: `_exit` takes an integer and does not return.
    unsafe { libc::_exit(code) }
}

fn interface_request(name: &str) -> io::Result<libc::ifreq> {
    if name.len() >= libc::IFNAMSIZ || name.bytes().any(|b| b == 0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    // SAFETY: `ifreq` is plain C data, valid all zero.
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    for (to, &from) in request.ifr_name.iter_mut().zip(name.as_bytes()) {
        *to = from as libc::c_char;
    }
    Ok(request)
}

pub fn interface_flags(socket: BorrowedFd<'_>, name: &str) -> io::Result<i32> {
    let mut request = interface_request(name)?;
    // SAFETY: `SIOCGIFFLAGS` writes the flags into our local `ifreq`.
    if unsafe { libc::ioctl(socket.as_raw_fd(), libc::SIOCGIFFLAGS as _, &mut request) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `ifru_flags` is the member `SIOCGIFFLAGS` fills; every bit pattern is a `c_short`.
    Ok(i32::from(unsafe { request.ifr_ifru.ifru_flags }))
}

pub fn set_interface_flags(socket: BorrowedFd<'_>, name: &str, flags: i32) -> io::Result<()> {
    let mut request = interface_request(name)?;
    request.ifr_ifru.ifru_flags = flags as libc::c_short;
    // SAFETY: `SIOCSIFFLAGS` reads our local `ifreq`.
    if unsafe { libc::ioctl(socket.as_raw_fd(), libc::SIOCSIFFLAGS as _, &request) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
