pub(super) fn write_signal(at: usize) -> Option<i32> {
    let child = unsafe { libc::fork() };
    if child == 0 {
        unsafe {
            if libc::prctl(libc::PR_SET_DUMPABLE, 0usize, 0usize, 0usize, 0usize) != 0 {
                libc::_exit(1);
            }
            std::ptr::write_volatile(at as *mut u8, 1);
            libc::_exit(0);
        }
    }
    assert!(child > 0, "fork: {}", std::io::Error::last_os_error());
    let mut status = 0;
    loop {
        if unsafe { libc::waitpid(child, &mut status, 0) } == child {
            break;
        }
        let error = std::io::Error::last_os_error();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted, "waitpid: {error}");
    }
    if libc::WIFEXITED(status) {
        assert_eq!(libc::WEXITSTATUS(status), 0, "write probe could not disable core dumps");
        return None;
    }
    assert!(libc::WIFSIGNALED(status), "write probe status {status:#x}");
    let signal = libc::WTERMSIG(status);
    assert!(matches!(signal, libc::SIGSEGV | libc::SIGBUS), "unexpected signal {signal}");
    Some(signal)
}

pub(super) fn write_faults(at: usize) -> bool {
    write_signal(at).is_some()
}
