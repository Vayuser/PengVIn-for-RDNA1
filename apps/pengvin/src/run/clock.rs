use std::ffi::CStr;

pub fn now() -> libc::time_t {
    unsafe { libc::time(std::ptr::null_mut()) }
}

fn format(at: libc::time_t, pattern: &CStr) -> String {
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    let mut text = [0u8; 64];
    let written = unsafe {
        libc::localtime_r(&at, &mut local);
        libc::strftime(text.as_mut_ptr().cast(), text.len(), pattern.as_ptr(), &local)
    };
    String::from_utf8_lossy(&text[..written]).into_owned()
}

pub fn compact(at: libc::time_t) -> String {
    format(at, c"%Y%m%d-%H%M%S")
}

pub fn iso(at: libc::time_t) -> String {
    format(at, c"%Y-%m-%dT%H:%M:%S%z")
}

pub fn journal(at: libc::time_t) -> String {
    format(at, c"%Y-%m-%d %H:%M:%S")
}
