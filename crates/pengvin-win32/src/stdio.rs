
#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void};
use pengvin_probe::Mutex;
use std::sync::atomic::AtomicI32;

type File = *mut c_void;

const EOF: c_int = -1;
/// `WEOF`: MSVC's `wint_t` is 16 bits.
const WEOF: u32 = 0xFFFF;

unsafe extern "C" {
    static stdin: File;
    static stdout: File;
    static stderr: File;
    fn fclose(f: File) -> c_int;
    fn fflush(f: File) -> c_int;
    fn fgetc(f: File) -> c_int;
    fn fputc(c: c_int, f: File) -> c_int;
    fn fputs(s: *const c_char, f: File) -> c_int;
    fn fread(p: *mut c_void, size: usize, n: usize, f: File) -> usize;
    fn fwrite(p: *const c_void, size: usize, n: usize, f: File) -> usize;
    fn fseeko(f: File, offset: i64, whence: c_int) -> c_int;
    fn ftello(f: File) -> i64;
    fn rewind(f: File);
    fn setvbuf(f: File, buf: *mut c_char, mode: c_int, size: usize) -> c_int;
    fn ungetc(c: c_int, f: File) -> c_int;
    fn ferror(f: File) -> c_int;
    fn flockfile(f: File);
    fn funlockfile(f: File);
}

fn invalid_parameter() {
    // SAFETY: the CRT's handler for an invalid parameter.
    unsafe { crate::crt::_invalid_parameter_noinfo() };
}

pub(crate) unsafe extern "win64" fn __acrt_iob_func(n: u32) -> File {
    // SAFETY: glibc's standard streams.
    unsafe {
        match n {
            0 => stdin,
            1 => stdout,
            2 => stderr,
            _ => std::ptr::null_mut(),
        }
    }
}

/// The pointers `_get_stream_buffer_pointers` hands out for one stream: msvcp140's `filebuf`
/// keeps them as its get and put areas. This CRT shares no buffer with it, so they describe an
/// empty one and every read and write goes through the `FILE` functions.
#[repr(C)]
struct StreamPointers {
    base: *mut c_char,
    ptr: *mut c_char,
    count: c_int,
}

struct Shared(Box<StreamPointers>);
// SAFETY: only the stream's own users touch it, as with the UCRT's buffer.
unsafe impl Send for Shared {}

static STREAM_POINTERS: Mutex<Option<HashMap<usize, Shared>>> = Mutex::new(None);

/// Host buffers (by capacity) for title `setvbuf` streams: glibc's unguarded refills fault on watched pages.
static STREAM_BUFFERS: Mutex<Option<HashMap<usize, Vec<u8>>>> = Mutex::new(None);

pub(crate) unsafe extern "win64" fn _get_stream_buffer_pointers(
    file: File,
    base: *mut *mut *mut c_char,
    ptr: *mut *mut *mut c_char,
    count: *mut *mut c_int,
) -> c_int {
    if file.is_null() {
        invalid_parameter();
        return libc::EINVAL;
    }
    let mut map = STREAM_POINTERS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.get_or_insert_with(HashMap::new).entry(file as usize).or_insert_with(|| {
        Shared(Box::new(StreamPointers {
            base: std::ptr::null_mut(),
            ptr: std::ptr::null_mut(),
            count: 0,
        }))
    });
    let p: *mut StreamPointers = &mut *entry.0;
    // SAFETY: the caller's out pointers (each may be null); `p` lives until `fclose`.
    unsafe {
        if !base.is_null() {
            *base = &raw mut (*p).base;
        }
        if !ptr.is_null() {
            *ptr = &raw mut (*p).ptr;
        }
        if !count.is_null() {
            *count = &raw mut (*p).count;
        }
    }
    0
}

pub(crate) unsafe extern "win64" fn win_fclose(file: File) -> c_int {
    if file.is_null() {
        invalid_parameter();
        return EOF;
    }
    if let Some(map) = STREAM_POINTERS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.remove(&(file as usize));
    }
    let buffer = STREAM_BUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|map| map.remove(&(file as usize)));
    // SAFETY: a glibc stream the title holds.
    let closed = unsafe { fclose(file) };
    drop(buffer);
    closed
}

pub(crate) unsafe extern "win64" fn win_fflush(file: File) -> c_int {
    // SAFETY: as above; null flushes every stream, as in both CRTs.
    unsafe { fflush(file) }
}

pub(crate) unsafe extern "win64" fn win_fgetc(file: File) -> c_int {
    // SAFETY: as above.
    unsafe { fgetc(file) }
}

pub(crate) unsafe extern "win64" fn win_fgetwc(file: File) -> u32 {
    // SAFETY: as above.
    match unsafe { fgetc(file) } {
        EOF => WEOF,
        c => c as u32,
    }
}

pub(crate) unsafe extern "win64" fn win_fputc(c: c_int, file: File) -> c_int {
    // SAFETY: as above.
    unsafe { fputc(c, file) }
}

pub(crate) unsafe extern "win64" fn win_fputwc(c: u32, file: File) -> u32 {
    let c = c & 0xFFFF;
    if c > 0xFF {
        crate::crt::set_host_errno(libc::EILSEQ);
        return WEOF;
    }
    // SAFETY: as above.
    match unsafe { fputc(c as c_int, file) } {
        EOF => WEOF,
        _ => c,
    }
}

pub(crate) unsafe extern "win64" fn win_fputs(s: *const c_char, file: File) -> c_int {
    // SAFETY: as above, with the caller's NUL-terminated string.
    unsafe { fputs(s, file) }
}

pub(crate) unsafe extern "win64" fn win_fread(p: *mut c_void, size: usize, n: usize, file: File) -> usize {
    // glibc reads a request of a whole buffer or more straight into the caller's memory: the
    // kernel writes there, so write-watched card pages are opened for it.
    let _opened = pengvin_linux::mem::dirty::open(p as usize, size.saturating_mul(n));
    // SAFETY: as above, with the caller's buffer.
    unsafe { fread(p, size, n, file) }
}

pub(crate) unsafe extern "win64" fn win_fwrite(p: *const c_void, size: usize, n: usize, file: File) -> usize {
    // SAFETY: as above.
    unsafe { fwrite(p, size, n, file) }
}

pub(crate) unsafe extern "win64" fn win_fseek(file: File, offset: c_int, whence: c_int) -> c_int {
    // SAFETY: as above; `SEEK_*` have the same values.
    unsafe { fseeko(file, i64::from(offset), whence) }
}

pub(crate) unsafe extern "win64" fn _fseeki64(file: File, offset: i64, whence: c_int) -> c_int {
    // SAFETY: as above.
    unsafe { fseeko(file, offset, whence) }
}

pub(crate) unsafe extern "win64" fn win_ftell(file: File) -> c_int {
    // SAFETY: as above.
    let at = unsafe { ftello(file) };
    match c_int::try_from(at) {
        Ok(at) => at,
        Err(_) => {
            crate::crt::set_host_errno(libc::EINVAL);
            -1
        }
    }
}

pub(crate) unsafe extern "win64" fn _ftelli64(file: File) -> i64 {
    // SAFETY: as above.
    unsafe { ftello(file) }
}

pub(crate) unsafe extern "win64" fn win_fgetpos(file: File, pos: *mut i64) -> c_int {
    if pos.is_null() {
        invalid_parameter();
        return libc::EINVAL;
    }
    // SAFETY: as above.
    let at = unsafe { ftello(file) };
    if at < 0 {
        return -1;
    }
    // SAFETY: the caller's `fpos_t`.
    unsafe { *pos = at };
    0
}

pub(crate) unsafe extern "win64" fn win_fsetpos(file: File, pos: *const i64) -> c_int {
    if pos.is_null() {
        invalid_parameter();
        return libc::EINVAL;
    }
    // SAFETY: as above, with the caller's `fpos_t`.
    unsafe { fseeko(file, *pos, libc::SEEK_SET) }
}

pub(crate) unsafe extern "win64" fn win_rewind(file: File) {
    // SAFETY: as above.
    unsafe { rewind(file) }
}

fn setvbuf_refused() -> c_int {
    crate::crt::set_host_errno(libc::EINVAL);
    invalid_parameter();
    -1
}

/// `setvbuf`: MSVC's `_IOFBF` 0, `_IOLBF` 0x40, `_IONBF` 4 to glibc's 0, 1, 2; buffered streams always get a host buffer.
pub(crate) unsafe extern "win64" fn win_setvbuf(file: File, _buf: *mut c_char, mode: c_int, size: usize) -> c_int {
    let mode = match mode {
        0x0000 => libc::_IOFBF,
        0x0040 => libc::_IOLBF,
        0x0004 => libc::_IONBF,
        _ => return setvbuf_refused(),
    };
    if file.is_null() || (mode != libc::_IONBF && !(2..=i32::MAX as usize).contains(&size)) {
        return setvbuf_refused();
    }
    let mut own = Vec::<u8>::new();
    if mode != libc::_IONBF && own.try_reserve_exact(size).is_err() {
        crate::crt::set_host_errno(libc::ENOMEM);
        return -1;
    }
    let (host, size) = match mode {
        libc::_IONBF => (std::ptr::null_mut(), 0),
        _ => (own.as_mut_ptr().cast(), size),
    };
    // SAFETY: a glibc stream the title holds, locked so the kept buffer matches the one glibc uses.
    unsafe {
        flockfile(file);
        let set = setvbuf(file, host, mode, size);
        let replaced = (set == 0).then(|| {
            let mut buffers = STREAM_BUFFERS.lock().unwrap_or_else(|e| e.into_inner());
            let buffers = buffers.get_or_insert_with(HashMap::new);
            match mode {
                libc::_IONBF => buffers.remove(&(file as usize)),
                _ => buffers.insert(file as usize, own),
            }
        });
        funlockfile(file);
        drop(replaced);
        set
    }
}

pub(crate) unsafe extern "win64" fn win_ungetc(c: c_int, file: File) -> c_int {
    // SAFETY: as above.
    unsafe { ungetc(c, file) }
}

pub(crate) unsafe extern "win64" fn win_ungetwc(c: u32, file: File) -> u32 {
    if c == WEOF || c > 0xFF {
        return WEOF;
    }
    // SAFETY: as above.
    match unsafe { ungetc(c as c_int, file) } {
        EOF => WEOF,
        _ => c,
    }
}

pub(crate) unsafe extern "win64" fn win_ferror(file: File) -> c_int {
    if file.is_null() {
        crate::crt::set_host_errno(libc::EINVAL);
        invalid_parameter();
        return 0;
    }
    // SAFETY: as above.
    c_int::from(unsafe { ferror(file) } != 0)
}

// Low-level I/O: a CRT file descriptor is the host's (`_open`/`_wopen` return the host's), so
// 0, 1 and 2 are the process's stdin, stdout and stderr. Every descriptor is binary: nothing
// opens one in text mode here, so no CR/LF or Ctrl-Z translation is done.

fn host_errno() -> c_int {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

fn open_fd(fd: c_int) -> bool {
    // SAFETY: `F_GETFD` only reads the descriptor's flags.
    if fd >= 0 && unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1 {
        return true;
    }
    crate::crt::set_host_errno(libc::EBADF);
    invalid_parameter();
    false
}

pub(crate) unsafe extern "win64" fn _read(fd: c_int, buf: *mut c_void, count: u32) -> c_int {
    if !open_fd(fd) {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    if buf.is_null() || count > i32::MAX as u32 {
        crate::crt::set_host_errno(libc::EINVAL);
        invalid_parameter();
        return -1;
    }
    // The kernel writes into the caller's buffer: write-watched card pages are opened for it.
    let _opened = pengvin_linux::mem::dirty::open(buf as usize, count as usize);
    loop {
        // SAFETY: the caller's buffer of `count` bytes.
        let n = unsafe { libc::read(fd, buf, count as usize) };
        if n >= 0 {
            return n as c_int;
        }
        match host_errno() {
            libc::EINTR => {}
            e => {
                crate::crt::set_host_errno(e);
                return -1;
            }
        }
    }
}

pub(crate) unsafe extern "win64" fn _write(fd: c_int, buf: *const c_void, count: u32) -> c_int {
    if !open_fd(fd) {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    if buf.is_null() || count > i32::MAX as u32 {
        crate::crt::set_host_errno(libc::EINVAL);
        invalid_parameter();
        return -1;
    }
    let mut done = 0usize;
    while done < count as usize {
        // SAFETY: the caller's `count` bytes, from `done` on.
        let n = unsafe {
            libc::write(fd, buf.cast::<u8>().add(done).cast(), count as usize - done)
        };
        if n > 0 {
            done += n as usize;
            continue;
        }
        let e = if n == 0 { libc::ENOSPC } else { host_errno() };
        if e == libc::EINTR {
            continue;
        }
        if done == 0 {
            crate::crt::set_host_errno(e);
            return -1;
        }
        break;
    }
    done as c_int
}

/// `_close`. Descriptors 0 to 2 are the runtime's own output too: they stay open on the host,
/// and the call succeeds.
pub(crate) unsafe extern "win64" fn _close(fd: c_int) -> c_int {
    if !open_fd(fd) {
        return -1;
    }
    if fd <= 2 {
        return 0;
    }
    // SAFETY: a descriptor the title holds; not retried on `EINTR`, as Linux closes it anyway.
    if unsafe { libc::close(fd) } == 0 {
        return 0;
    }
    crate::crt::set_host_errno(host_errno());
    -1
}

pub(crate) unsafe extern "win64" fn _lseeki64(fd: c_int, offset: i64, origin: c_int) -> i64 {
    if !open_fd(fd) {
        return -1;
    }
    if !(0..=2).contains(&origin) {
        crate::crt::set_host_errno(libc::EINVAL);
        return -1;
    }
    // SAFETY: `SEEK_SET`, `SEEK_CUR` and `SEEK_END` are 0, 1 and 2 in both CRTs.
    let at = unsafe { libc::lseek(fd, offset, origin) };
    if at < 0 {
        crate::crt::set_host_errno(host_errno());
        return -1;
    }
    at
}

pub(crate) unsafe extern "win64" fn _lock_file(file: File) {
    // SAFETY: as above.
    unsafe { flockfile(file) }
}

pub(crate) unsafe extern "win64" fn _unlock_file(file: File) {
    // SAFETY: as above.
    unsafe { funlockfile(file) }
}

static COMMODE: AtomicI32 = AtomicI32::new(0);

pub(crate) unsafe extern "win64" fn __p__commode() -> *mut c_int {
    COMMODE.as_ptr()
}

/// `_fmode`: the default translation mode of new streams. Streams here are opened as glibc's,
/// which never translate, so binary (0x8000) is what every stream does.
static FMODE: Mutex<c_int> = Mutex::new(0x8000);

pub(crate) unsafe extern "win64" fn _set_fmode(mode: c_int) -> c_int {
    if mode != 0x4000 && mode != 0x8000 {
        invalid_parameter();
        return libc::EINVAL;
    }
    *FMODE.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    0
}

pub(crate) unsafe extern "win64" fn _get_fmode(out: *mut c_int) -> c_int {
    if out.is_null() {
        invalid_parameter();
        return libc::EINVAL;
    }
    // SAFETY: the caller's pointer.
    unsafe { *out = *FMODE.lock().unwrap_or_else(|e| e.into_inner()) };
    0
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "__acrt_iob_func" => __acrt_iob_func as *const () as usize,
        "_get_stream_buffer_pointers" => _get_stream_buffer_pointers as *const () as usize,
        "fclose" => win_fclose as *const () as usize,
        "fflush" => win_fflush as *const () as usize,
        "fgetc" | "getc" => win_fgetc as *const () as usize,
        "fgetwc" | "getwc" => win_fgetwc as *const () as usize,
        "fputc" | "putc" => win_fputc as *const () as usize,
        "fputwc" | "putwc" => win_fputwc as *const () as usize,
        "fputs" => win_fputs as *const () as usize,
        "fread" => win_fread as *const () as usize,
        "fwrite" => win_fwrite as *const () as usize,
        "fseek" => win_fseek as *const () as usize,
        "_fseeki64" => _fseeki64 as *const () as usize,
        "ftell" => win_ftell as *const () as usize,
        "_ftelli64" => _ftelli64 as *const () as usize,
        "fgetpos" => win_fgetpos as *const () as usize,
        "fsetpos" => win_fsetpos as *const () as usize,
        "rewind" => win_rewind as *const () as usize,
        "setvbuf" => win_setvbuf as *const () as usize,
        "ungetc" => win_ungetc as *const () as usize,
        "ungetwc" => win_ungetwc as *const () as usize,
        "ferror" => win_ferror as *const () as usize,
        "_read" => _read as *const () as usize,
        "_write" => _write as *const () as usize,
        "_close" => _close as *const () as usize,
        "_lseeki64" => _lseeki64 as *const () as usize,
        "_lock_file" => _lock_file as *const () as usize,
        "_unlock_file" => _unlock_file as *const () as usize,
        "__p__commode" => __p__commode as *const () as usize,
        "_set_fmode" => _set_fmode as *const () as usize,
        "_get_fmode" => _get_fmode as *const () as usize,
        _ => return crate::ucrt::resolve(_dll, name),
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crt::{_set_errno, errno};
    use std::io::{Seek, Write};
    use std::os::fd::IntoRawFd;

    #[test]
    fn read_and_fread_read_into_the_card_driver_s_watched_pages() {
        use crate::winmem::tests::{DriverPages, serial};
        const PAGE: usize = pengvin_linux::mem::PAGE;
        let _serial = serial();
        let pages = DriverPages::new();
        let data: Vec<u8> = (0..4 * PAGE).map(|i| (i % 253) as u8).collect();
        let mut file = pengvin_linux::sys::memfd(c"crt-read-watched", 0, 0).unwrap();
        file.write_all(&data).unwrap();
        file.rewind().unwrap();
        let fd = file.into_raw_fd();
        // SAFETY: the in-memory file's fd, which `fdopen` takes, our buffers, and the driver pages
        // of the test.
        unsafe {
            _set_errno(0);
            assert_eq!(_read(fd, (pages.at + PAGE + 8) as *mut c_void, 64), 64, "errno {}", errno());
            assert_eq!(pages.listed(), [PAGE], "_read");

            let file = libc::fdopen(fd, c"rb".as_ptr()).cast::<c_void>();
            assert!(!file.is_null());
            assert_eq!(win_fread((pages.at + 2 * PAGE) as *mut c_void, 1, 2 * PAGE, file), 2 * PAGE);
            let landed = std::slice::from_raw_parts((pages.at + 2 * PAGE) as *const u8, 2 * PAGE);
            assert_eq!(landed, &data[64..64 + 2 * PAGE]);
            assert_eq!(pages.listed(), [PAGE, 2 * PAGE, 3 * PAGE], "fread");
            assert_eq!(fclose(file), 0);
        }
    }

    #[test]
    fn setvbuf_refuses_buffer_sizes_the_ucrt_refuses_and_keeps_the_stream() {
        unsafe extern "win64" fn ignore(_: *const u16, _: *const u16, _: *const u16, _: u32, _: usize) {}
        struct Handler(usize);
        impl Drop for Handler {
            fn drop(&mut self) {
                // SAFETY: puts back the handler this test replaced.
                unsafe { crate::crt::_set_invalid_parameter_handler(self.0) };
            }
        }
        let mut file = pengvin_linux::sys::memfd(c"crt-setvbuf-size", 0, 0).unwrap();
        file.write_all(b"kept").unwrap();
        file.rewind().unwrap();
        let mut buf = [0 as c_char; 16];
        // SAFETY: the in-memory file's fd, which `fdopen` takes, and a handler that only returns.
        unsafe {
            let file = libc::fdopen(file.into_raw_fd(), c"rb".as_ptr()).cast::<c_void>();
            assert!(!file.is_null());
            let handler = Handler(crate::crt::_set_invalid_parameter_handler(ignore as *const () as usize));
            for (mode, size) in [(0, 0), (0x40, 1), (0, i32::MAX as usize + 1), (0x40, usize::MAX)] {
                _set_errno(0);
                assert_eq!(win_setvbuf(file, buf.as_mut_ptr(), mode, size), -1, "{mode:#x} {size}");
                assert_eq!(errno(), libc::EINVAL, "{mode:#x} {size}");
            }
            drop(handler);
            assert_eq!(win_setvbuf(file, std::ptr::null_mut(), 0x4, usize::MAX), 0);
            assert_eq!(win_fgetc(file), c_int::from(b'k'));
            assert_eq!(win_setvbuf(file, std::ptr::null_mut(), 0, 2), 0);
            assert_eq!(win_fgetc(file), c_int::from(b'e'));
            assert_eq!(win_fclose(file), 0);
        }
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
    fn a_stream_buffer_the_title_gives_is_refilled_under_an_every_watch() {
        use pengvin_linux::mem::{self, Access, Owner, PAGE, Place, Released, dirty};
        let _serial = crate::winmem::tests::serial();
        let at = mem::reserve(Place::Anywhere, 4 * PAGE, 64 << 10, Owner::Title).unwrap();
        mem::commit(at, 4 * PAGE, Access::ReadWrite).unwrap();
        dirty::watch(at, dirty::Faults::Every).unwrap();
        let mut file = pengvin_linux::sys::memfd(c"crt-setvbuf-watched", 0, 0).unwrap();
        file.write_all(b"watched").unwrap();
        file.rewind().unwrap();
        // SAFETY: the in-memory file's fd, which `fdopen` takes, and a buffer in the test's
        // reservation, which outlives the stream.
        unsafe {
            let file = libc::fdopen(file.into_raw_fd(), c"rb".as_ptr()).cast::<c_void>();
            assert!(!file.is_null());
            assert_eq!(win_setvbuf(file, (at + PAGE) as *mut c_char, 0, PAGE), 0);
            dirty::reset(at, 4 * PAGE).unwrap();
            assert_eq!(win_fgetc(file), c_int::from(b'w'));
            assert_eq!(win_fgetwc(file), u32::from(b'a'));
            assert_eq!(win_fclose(file), 0);
        }
        assert_eq!(mem::release(at), Ok(Released::Now));
    }
}
