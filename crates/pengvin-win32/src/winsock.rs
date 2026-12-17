
#![allow(non_snake_case)]

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use pengvin_probe::Mutex;

use crate::thread::{last_error, set_last_error};

const SOCKET_ERROR: c_int = -1;
const INVALID_SOCKET: usize = usize::MAX;

const WIN_AF_INET: u16 = 2;
const WIN_AF_INET6: u16 = 23;

const WSAEFAULT: u32 = 10014;
const WSAEINVAL: u32 = 10022;
const WSAENOTSOCK: u32 = 10038;
const WSAENOPROTOOPT: u32 = 10042;
const WSAEAFNOSUPPORT: u32 = 10047;
const WSAEADDRNOTAVAIL: u32 = 10049;
const WSAENETDOWN: u32 = 10050;
const WSATYPE_NOT_FOUND: u32 = 10109;
const WSAETIMEDOUT: u32 = 10060;
const WSAHOST_NOT_FOUND: u32 = 11001;

static SOCKETS: LazyLock<Mutex<HashSet<c_int>>> = LazyLock::new(Mutex::default);

fn sockets() -> pengvin_probe::MutexGuard<'static, HashSet<c_int>> {
    SOCKETS.lock().unwrap_or_else(|e| e.into_inner())
}

fn fd(s: usize) -> Option<c_int> {
    let fd = c_int::try_from(s).ok().filter(|fd| sockets().contains(fd));
    if fd.is_none() {
        set_last_error(WSAENOTSOCK);
    }
    fd
}

/// Winsock's error for a host `errno`: the BSD number plus 10000, as Winsock numbers them, except
/// where Linux numbers differ.
fn wsa_error(errno: c_int) -> u32 {
    let bsd = match errno {
        libc::EINTR => 4,
        libc::EBADF => 9,
        libc::EACCES | libc::EPERM => 13,
        libc::EFAULT => 14,
        libc::EINVAL => 22,
        libc::EMFILE | libc::ENFILE => 24,
        libc::EAGAIN => 35,
        // A connect that goes on in the background: Winsock says it would block.
        libc::EINPROGRESS => 35,
        libc::EALREADY => 37,
        libc::ENOTSOCK => 38,
        libc::EDESTADDRREQ => 39,
        libc::EMSGSIZE => 40,
        libc::EPROTOTYPE => 41,
        libc::ENOPROTOOPT => 42,
        libc::EPROTONOSUPPORT => 43,
        libc::ESOCKTNOSUPPORT => 44,
        libc::EOPNOTSUPP => 45,
        libc::EAFNOSUPPORT => 47,
        libc::EADDRINUSE => 48,
        libc::EADDRNOTAVAIL => 49,
        libc::ENETDOWN => 50,
        libc::ENETUNREACH => 51,
        libc::ENETRESET => 52,
        libc::ECONNABORTED => 53,
        libc::ECONNRESET | libc::EPIPE => 54,
        libc::ENOBUFS | libc::ENOMEM => 55,
        libc::EISCONN => 56,
        libc::ENOTCONN => 57,
        libc::ESHUTDOWN => 58,
        libc::ETIMEDOUT => 60,
        libc::ECONNREFUSED => 61,
        libc::EHOSTDOWN => 64,
        libc::EHOSTUNREACH => 65,
        _ => return WSAEINVAL,
    };
    10000 + bsd
}

fn host_failed() -> c_int {
    set_last_error(wsa_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
    SOCKET_ERROR
}

fn once(what: &'static str, detail: String) {
    static SEEN: LazyLock<Mutex<HashSet<(&'static str, String)>>> = LazyLock::new(Mutex::default);
    if SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert((what, detail.clone())) {
        tracing::info!(detail, "{what}");
    }
}

unsafe fn read_addr(addr: *const u8, len: c_int) -> Option<SocketAddr> {
    let len = usize::try_from(len).ok()?;
    if addr.is_null() || len < 4 {
        return None;
    }
    // SAFETY: the caller's `len` readable bytes.
    let b = unsafe { std::slice::from_raw_parts(addr, len) };
    let port = u16::from_be_bytes([b[2], b[3]]);
    match u16::from_le_bytes([b[0], b[1]]) {
        WIN_AF_INET if len >= 16 => Some((<[u8; 4]>::try_from(&b[4..8]).ok()?, port).into()),
        WIN_AF_INET6 if len >= 28 => {
            let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&b[8..24]).ok()?);
            let flow = u32::from_be_bytes(b[4..8].try_into().ok()?);
            let scope = u32::from_le_bytes(b[24..28].try_into().ok()?);
            Some(SocketAddr::V6(std::net::SocketAddrV6::new(ip, port, flow, scope)))
        }
        _ => None,
    }
}

fn host_addr(a: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: all-zero is a valid `sockaddr_storage`.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let len = match a {
        SocketAddr::V4(v4) => {
            // SAFETY: `sockaddr_storage` is larger than and aligned for `sockaddr_in`.
            let sin = unsafe { &mut *(&raw mut storage).cast::<libc::sockaddr_in>() };
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_port = v4.port().to_be();
            sin.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
            size_of::<libc::sockaddr_in>()
        }
        SocketAddr::V6(v6) => {
            // SAFETY: as above, for `sockaddr_in6`.
            let sin6 = unsafe { &mut *(&raw mut storage).cast::<libc::sockaddr_in6>() };
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_port = v6.port().to_be();
            sin6.sin6_flowinfo = v6.flowinfo().to_be();
            sin6.sin6_addr.s6_addr = v6.ip().octets();
            sin6.sin6_scope_id = v6.scope_id();
            size_of::<libc::sockaddr_in6>()
        }
    };
    (storage, len as libc::socklen_t)
}

fn from_host(storage: &libc::sockaddr_storage) -> Option<SocketAddr> {
    match c_int::from(storage.ss_family) {
        libc::AF_INET => {
            // SAFETY: an `AF_INET` address is a `sockaddr_in`.
            let sin = unsafe { &*(storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>() };
            let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
            Some((ip, u16::from_be(sin.sin_port)).into())
        }
        libc::AF_INET6 => {
            // SAFETY: an `AF_INET6` address is a `sockaddr_in6`.
            let sin6 = unsafe { &*(storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>() };
            Some(SocketAddr::V6(std::net::SocketAddrV6::new(
                sin6.sin6_addr.s6_addr.into(),
                u16::from_be(sin6.sin6_port),
                u32::from_be(sin6.sin6_flowinfo),
                sin6.sin6_scope_id,
            )))
        }
        _ => None,
    }
}

fn win_addr(a: SocketAddr) -> Vec<u8> {
    let mut b = Vec::new();
    match a {
        SocketAddr::V4(v4) => {
            b.extend_from_slice(&WIN_AF_INET.to_le_bytes());
            b.extend_from_slice(&v4.port().to_be_bytes());
            b.extend_from_slice(&v4.ip().octets());
            b.extend_from_slice(&[0; 8]);
        }
        SocketAddr::V6(v6) => {
            b.extend_from_slice(&WIN_AF_INET6.to_le_bytes());
            b.extend_from_slice(&v6.port().to_be_bytes());
            b.extend_from_slice(&v6.flowinfo().to_be_bytes());
            b.extend_from_slice(&v6.ip().octets());
            b.extend_from_slice(&v6.scope_id().to_le_bytes());
        }
    }
    b
}

/// Writes `a` to the caller's `addr` of `*len` bytes, truncated to it, and the whole length to
/// `*len`, as Winsock does; a buffer too small for any address is `WSAEFAULT`.
unsafe fn write_addr(a: Option<SocketAddr>, addr: *mut u8, len: *mut c_int) -> bool {
    if addr.is_null() || len.is_null() {
        return true;
    }
    let bytes = a.map(win_addr).unwrap_or_default();
    // SAFETY: the caller's length.
    let room = usize::try_from(unsafe { *len }).unwrap_or(0);
    if room < bytes.len() {
        set_last_error(WSAEFAULT);
        return false;
    }
    // SAFETY: the caller's `room >= bytes.len()` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr, bytes.len());
        *len = bytes.len() as c_int;
    }
    true
}

/// Outside a loopback-only network namespace with `lo` up, `socket()` refuses with `WSAENETDOWN`
/// rather than leak traffic onto the host network.
fn ensure_isolated() -> Result<(), ()> {
    static ISOLATED: AtomicBool = AtomicBool::new(false);
    if ISOLATED.load(Ordering::Acquire) {
        return Ok(());
    }
    match pengvin_linux::net::isolate_loopback_only() {
        Ok(_) => {
            ISOLATED.store(true, Ordering::Release);
            Ok(())
        }
        Err(why) => {
            once("network socket refused outside loopback-only namespace", why);
            set_last_error(WSAENETDOWN);
            Err(())
        }
    }
}

pub(crate) unsafe extern "win64" fn WSAStartup(version: u16, data: *mut u8) -> c_int {
    if data.is_null() {
        return WSAEFAULT as c_int;
    }
    // SAFETY: the caller's `WSADATA` (408 bytes on x64): wVersion, wHighVersion, iMaxSockets,
    // iMaxUdpDg, lpVendorInfo at 8 (null), szDescription[257] at 16, szSystemStatus[129] at 273.
    unsafe {
        std::ptr::write_bytes(data, 0, 408);
        data.cast::<u16>().write_unaligned(version.min(0x0202));
        data.add(2).cast::<u16>().write_unaligned(0x0202);
        let description = b"WinSock 2.0";
        std::ptr::copy_nonoverlapping(description.as_ptr(), data.add(16), description.len());
        let status = b"Running";
        std::ptr::copy_nonoverlapping(status.as_ptr(), data.add(16 + 257), status.len());
    }
    0
}

pub(crate) unsafe extern "win64" fn WSACleanup() -> c_int {
    0
}

pub(crate) unsafe extern "win64" fn WSAGetLastError() -> c_int {
    last_error() as c_int
}

pub(crate) unsafe extern "win64" fn WSASetLastError(err: c_int) {
    set_last_error(err as u32);
}

/// An IPv6 socket is IPv6 only until `IPV6_V6ONLY` says otherwise, as Windows makes it.
pub(crate) unsafe extern "win64" fn socket(af: c_int, kind: c_int, protocol: c_int) -> usize {
    let family = match u16::try_from(af) {
        Ok(WIN_AF_INET) => libc::AF_INET,
        Ok(WIN_AF_INET6) => libc::AF_INET6,
        _ => {
            set_last_error(WSAEAFNOSUPPORT);
            return INVALID_SOCKET;
        }
    };
    if ensure_isolated().is_err() {
        return INVALID_SOCKET;
    }
    // SAFETY: no pointers.
    let fd = unsafe { libc::socket(family, kind | libc::SOCK_CLOEXEC, protocol) };
    if fd < 0 {
        host_failed();
        return INVALID_SOCKET;
    }
    if family == libc::AF_INET6 {
        let on: c_int = 1;
        // SAFETY: `IPV6_V6ONLY` takes an `int`.
        unsafe { set_host_option(fd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, &on) };
    }
    sockets().insert(fd);
    fd as usize
}

pub(crate) unsafe extern "win64" fn closesocket(s: usize) -> c_int {
    let Some(fd) = c_int::try_from(s).ok().filter(|fd| sockets().remove(fd)) else {
        set_last_error(WSAENOTSOCK);
        return SOCKET_ERROR;
    };
    // SAFETY: our descriptor, no longer handed out.
    if unsafe { libc::close(fd) } < 0 {
        return host_failed();
    }
    0
}

pub(crate) unsafe extern "win64" fn bind(s: usize, addr: *const u8, len: c_int) -> c_int {
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    // SAFETY: the caller's address.
    let Some(a) = (unsafe { read_addr(addr, len) }) else {
        // No address at all is the caller's fault; one that is not IP is no address here, as
        // the Wine path's guard has it.
        set_last_error(if addr.is_null() || len < 2 { WSAEFAULT } else { WSAEADDRNOTAVAIL });
        return SOCKET_ERROR;
    };
    let (storage, len) = host_addr(a);
    // SAFETY: a host address of `len` bytes.
    if unsafe { libc::bind(fd, (&raw const storage).cast(), len) } < 0 {
        return host_failed();
    }
    0
}

fn local(fd: c_int) -> Result<Option<SocketAddr>, c_int> {
    // SAFETY: all-zero is a valid `sockaddr_storage`.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: room for any address.
    if unsafe { libc::getsockname(fd, (&raw mut storage).cast(), &mut size) } < 0 {
        return Err(host_failed());
    }
    Ok(from_host(&storage))
}

pub(crate) unsafe extern "win64" fn listen(s: usize, backlog: c_int) -> c_int {
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    let local = match local(fd) {
        Ok(local) => local,
        Err(failed) => return failed,
    };
    if local.is_none_or(|a| a.port() == 0) {
        // Winsock requires `bind` before `listen` (`WSAEINVAL`); Linux would auto-bind.
        once("network listen on an unbound socket refused", fd.to_string());
        set_last_error(WSAEINVAL);
        return SOCKET_ERROR;
    }
    // SAFETY: no pointers.
    if unsafe { libc::listen(fd, backlog) } < 0 {
        return host_failed();
    }
    0
}

pub(crate) unsafe extern "win64" fn accept(s: usize, addr: *mut u8, len: *mut c_int) -> usize {
    let Some(fd) = fd(s) else {
        return INVALID_SOCKET;
    };
    // SAFETY: all-zero is a valid `sockaddr_storage`.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: room for any address.
    let new = through_signals(fd, false, || unsafe {
        size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        libc::accept4(fd, (&raw mut storage).cast(), &mut size, libc::SOCK_CLOEXEC) as isize
    }) as c_int;
    if new < 0 {
        host_failed();
        return INVALID_SOCKET;
    }
    sockets().insert(new);
    // SAFETY: the caller's address buffer, or null.
    unsafe { write_addr(from_host(&storage), addr, len) };
    new as usize
}

pub(crate) unsafe extern "win64" fn connect(s: usize, addr: *const u8, len: c_int) -> c_int {
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    // SAFETY: the caller's address.
    let Some(a) = (unsafe { read_addr(addr, len) }) else {
        set_last_error(if addr.is_null() || len < 2 { WSAEFAULT } else { WSAEAFNOSUPPORT });
        return SOCKET_ERROR;
    };
    let (storage, len) = host_addr(a);
    // SAFETY: a host address of `len` bytes.
    if unsafe { libc::connect(fd, (&raw const storage).cast(), len) } < 0 {
        if errno() != libc::EINTR {
            return host_failed();
        }
        // Interrupted, the connect goes on in the kernel (see `through_signals`): it is done when
        // the socket is writable, within the socket's send timeout, and says how in `SO_ERROR`.
        if !ready_within_timeout(fd, true, std::time::Instant::now()) {
            set_errno(libc::ETIMEDOUT);
            return host_failed();
        }
        // SAFETY: `SO_ERROR` is an `int`.
        match unsafe { host_option::<c_int>(fd, libc::SOL_SOCKET, libc::SO_ERROR) } {
            Ok(0) => {}
            Ok(e) => {
                set_errno(e);
                return host_failed();
            }
            Err(failed) => return failed,
        }
    }
    0
}

unsafe fn local_or_peer(s: usize, addr: *mut u8, len: *mut c_int, peer: bool) -> c_int {
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    if addr.is_null() || len.is_null() {
        set_last_error(WSAEFAULT);
        return SOCKET_ERROR;
    }
    // SAFETY: all-zero is a valid `sockaddr_storage`.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let got = if peer {
        // SAFETY: room for any address.
        unsafe { libc::getpeername(fd, (&raw mut storage).cast(), &mut size) }
    } else {
        // SAFETY: as above.
        unsafe { libc::getsockname(fd, (&raw mut storage).cast(), &mut size) }
    };
    if got < 0 {
        return host_failed();
    }
    // SAFETY: the caller's buffer.
    if unsafe { write_addr(from_host(&storage), addr, len) } { 0 } else { SOCKET_ERROR }
}

pub(crate) unsafe extern "win64" fn getsockname(s: usize, addr: *mut u8, len: *mut c_int) -> c_int {
    // SAFETY: the caller's buffer.
    unsafe { local_or_peer(s, addr, len, false) }
}

pub(crate) unsafe extern "win64" fn getpeername(s: usize, addr: *mut u8, len: *mut c_int) -> c_int {
    // SAFETY: the caller's buffer.
    unsafe { local_or_peer(s, addr, len, true) }
}

fn msg_flags(flags: c_int) -> Option<c_int> {
    if flags & !0xF != 0 {
        set_last_error(WSAEINVAL);
        return None;
    }
    let mut host = flags & (libc::MSG_OOB | libc::MSG_PEEK | libc::MSG_DONTROUTE);
    if flags & 8 != 0 {
        host |= libc::MSG_WAITALL;
    }
    Some(host)
}

fn set_errno(errno: c_int) {
    // SAFETY: this thread's errno.
    unsafe { *libc::__errno_location() = errno };
}

fn errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn socket_timeout(fd: c_int, out: bool) -> Option<std::time::Duration> {
    let option = if out { libc::SO_SNDTIMEO } else { libc::SO_RCVTIMEO };
    // SAFETY: a `timeval` option.
    let t = unsafe { host_option::<libc::timeval>(fd, libc::SOL_SOCKET, option) }.ok()?;
    let t = std::time::Duration::new(t.tv_sec.max(0) as u64, (t.tv_usec.max(0) as u32) * 1000);
    (!t.is_zero()).then_some(t)
}

fn ready_within_timeout(fd: c_int, out: bool, started: std::time::Instant) -> bool {
    let deadline = socket_timeout(fd, out).map(|t| started + t);
    let mut poll = libc::pollfd { fd, events: if out { libc::POLLOUT } else { libc::POLLIN }, revents: 0 };
    loop {
        let left = deadline.map_or(-1, |d| {
            d.saturating_duration_since(std::time::Instant::now()).as_millis().min(c_int::MAX as u128) as c_int
        });
        // SAFETY: one `pollfd`.
        match unsafe { libc::poll(&mut poll, 1, left) } {
            0 => {
                set_errno(libc::EAGAIN);
                return false;
            }
            n if n > 0 => return true,
            _ if errno() == libc::EINTR => {}
            _ => return false,
        }
    }
}

/// Linux ends a call on a socket with a timeout with `EINTR` after the suspension signal even
/// under `SA_RESTART`; Windows never interrupts it, so wait the rest of the timeout and run again.
fn through_signals(fd: c_int, out: bool, mut call: impl FnMut() -> isize) -> isize {
    let started = std::time::Instant::now();
    loop {
        let n = call();
        if n >= 0 || errno() != libc::EINTR {
            return n;
        }
        if !ready_within_timeout(fd, out, started) {
            return -1;
        }
    }
}

fn sent(fd: c_int, n: isize) -> c_int {
    if n >= 0 {
        return n as c_int;
    }
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    // SAFETY: no pointers.
    let blocking = unsafe { libc::fcntl(fd, libc::F_GETFL) } & libc::O_NONBLOCK == 0;
    set_last_error(if errno == libc::EAGAIN && blocking { WSAETIMEDOUT } else { wsa_error(errno) });
    SOCKET_ERROR
}

pub(crate) unsafe extern "win64" fn send(s: usize, buf: *const c_char, len: c_int, flags: c_int) -> c_int {
    let (Some(fd), Some(flags)) = (fd(s), msg_flags(flags)) else {
        return SOCKET_ERROR;
    };
    // SAFETY: the caller's `len` bytes; a closed peer is an error, not SIGPIPE.
    sent(fd, through_signals(fd, true, || unsafe { libc::send(fd, buf.cast(), len.max(0) as usize, flags | libc::MSG_NOSIGNAL) }))
}

pub(crate) unsafe extern "win64" fn recv(s: usize, buf: *mut c_char, len: c_int, flags: c_int) -> c_int {
    let (Some(fd), Some(flags)) = (fd(s), msg_flags(flags)) else {
        return SOCKET_ERROR;
    };
    // The kernel writes into the caller's buffer: write-watched card pages are opened for it.
    let _opened = pengvin_linux::mem::dirty::open(buf as usize, len.max(0) as usize);
    // SAFETY: the caller's `len` bytes.
    sent(fd, through_signals(fd, false, || unsafe { libc::recv(fd, buf.cast(), len.max(0) as usize, flags) }))
}

pub(crate) unsafe extern "win64" fn sendto(
    s: usize,
    buf: *const c_char,
    len: c_int,
    flags: c_int,
    to: *const u8,
    to_len: c_int,
) -> c_int {
    let (Some(fd), Some(flags)) = (fd(s), msg_flags(flags)) else {
        return SOCKET_ERROR;
    };
    let flags = flags | libc::MSG_NOSIGNAL;
    // SAFETY: `SO_TYPE` is an `int`.
    let stream = unsafe { host_option::<c_int>(fd, libc::SOL_SOCKET, libc::SO_TYPE) } == Ok(libc::SOCK_STREAM);
    if to.is_null() || stream {
        // SAFETY: the caller's `len` bytes.
        return sent(fd, through_signals(fd, true, || unsafe { libc::send(fd, buf.cast(), len.max(0) as usize, flags) }));
    }
    // SAFETY: the caller's address.
    let Some(a) = (unsafe { read_addr(to, to_len) }) else {
        set_last_error(if to_len < 2 { WSAEFAULT } else { WSAEAFNOSUPPORT });
        return SOCKET_ERROR;
    };
    let (storage, size) = host_addr(a);
    // SAFETY: the caller's `len` bytes, a host address of `size` bytes.
    sent(fd, through_signals(fd, true, || unsafe { libc::sendto(fd, buf.cast(), len.max(0) as usize, flags, (&raw const storage).cast(), size) }))
}

pub(crate) unsafe extern "win64" fn recvfrom(
    s: usize,
    buf: *mut c_char,
    len: c_int,
    flags: c_int,
    from: *mut u8,
    from_len: *mut c_int,
) -> c_int {
    let (Some(fd), Some(flags)) = (fd(s), msg_flags(flags)) else {
        return SOCKET_ERROR;
    };
    // SAFETY: all-zero is a valid `sockaddr_storage`.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // The kernel writes into the caller's buffer: write-watched card pages are opened for it.
    let opened = pengvin_linux::mem::dirty::open(buf as usize, len.max(0) as usize);
    // SAFETY: the caller's `len` bytes; room for any address.
    let n = through_signals(fd, false, || unsafe {
        size = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        libc::recvfrom(fd, buf.cast(), len.max(0) as usize, flags, (&raw mut storage).cast(), &mut size)
    });
    drop(opened);
    if n < 0 {
        return sent(fd, n);
    }
    // SAFETY: the caller's address buffer, or null.
    if unsafe { write_addr(from_host(&storage), from, from_len) } { n as c_int } else { SOCKET_ERROR }
}

pub(crate) unsafe extern "win64" fn shutdown(s: usize, how: c_int) -> c_int {
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    // SAFETY: no pointers; `SD_RECEIVE`, `SD_SEND`, `SD_BOTH` are Linux's 0, 1, 2.
    if unsafe { libc::shutdown(fd, how) } < 0 {
        return host_failed();
    }
    0
}

const SOL_SOCKET: c_int = 0xFFFF;
const SO_LINGER: c_int = 0x0080;
const SO_DONTLINGER: c_int = !SO_LINGER;
const SO_EXCLUSIVEADDRUSE: c_int = !4;
const SO_SNDTIMEO: c_int = 0x1005;
const SO_RCVTIMEO: c_int = 0x1006;
const SO_ERROR: c_int = 0x1007;
const IPPROTO_IP: c_int = 0;
const IPPROTO_TCP: c_int = 6;
const IPPROTO_IPV6: c_int = 41;

enum Opt {
    Int(c_int, c_int),
    Timeout(c_int),
    Linger,
    DontLinger,
    Error,
    /// Accepted and nothing to do: `SO_EXCLUSIVEADDRUSE` (Linux never lets another socket
    /// take a bound port).
    Nothing,
}

fn option(level: c_int, name: c_int) -> Option<Opt> {
    Some(match (level, name) {
        (SOL_SOCKET, 0x0004) => Opt::Int(libc::SOL_SOCKET, libc::SO_REUSEADDR),
        (SOL_SOCKET, 0x0008) => Opt::Int(libc::SOL_SOCKET, libc::SO_KEEPALIVE),
        (SOL_SOCKET, 0x0020) => Opt::Int(libc::SOL_SOCKET, libc::SO_BROADCAST),
        (SOL_SOCKET, 0x0100) => Opt::Int(libc::SOL_SOCKET, libc::SO_OOBINLINE),
        (SOL_SOCKET, 0x1001) => Opt::Int(libc::SOL_SOCKET, libc::SO_SNDBUF),
        (SOL_SOCKET, 0x1002) => Opt::Int(libc::SOL_SOCKET, libc::SO_RCVBUF),
        (SOL_SOCKET, 0x1008) => Opt::Int(libc::SOL_SOCKET, libc::SO_TYPE),
        (SOL_SOCKET, 0x0002) => Opt::Int(libc::SOL_SOCKET, libc::SO_ACCEPTCONN),
        (SOL_SOCKET, SO_SNDTIMEO) => Opt::Timeout(libc::SO_SNDTIMEO),
        (SOL_SOCKET, SO_RCVTIMEO) => Opt::Timeout(libc::SO_RCVTIMEO),
        (SOL_SOCKET, SO_LINGER) => Opt::Linger,
        (SOL_SOCKET, SO_DONTLINGER) => Opt::DontLinger,
        (SOL_SOCKET, SO_ERROR) => Opt::Error,
        (SOL_SOCKET, SO_EXCLUSIVEADDRUSE) => Opt::Nothing,
        (IPPROTO_TCP, 0x0001) => Opt::Int(libc::IPPROTO_TCP, libc::TCP_NODELAY),
        (IPPROTO_IP, 4) => Opt::Int(libc::IPPROTO_IP, libc::IP_TTL),
        (IPPROTO_IPV6, 27) => Opt::Int(libc::IPPROTO_IPV6, libc::IPV6_V6ONLY),
        _ => return None,
    })
}

/// An `int` option value the caller passes in `len` bytes (Winsock takes a `BOOL` in 1 byte too).
unsafe fn int_value(value: *const c_char, len: c_int) -> Option<c_int> {
    if value.is_null() || len < 1 {
        return None;
    }
    // SAFETY: the caller's `len` bytes.
    Some(unsafe {
        if len >= 4 {
            value.cast::<c_int>().read_unaligned()
        } else {
            c_int::from(value.cast::<u8>().read())
        }
    })
}

unsafe fn set_host_option<T>(fd: c_int, level: c_int, name: c_int, value: &T) -> c_int {
    // SAFETY: `value` is a `T` the option takes.
    if unsafe { libc::setsockopt(fd, level, name, (value as *const T).cast(), size_of::<T>() as libc::socklen_t) } < 0 {
        return host_failed();
    }
    0
}

unsafe fn host_option<T>(fd: c_int, level: c_int, name: c_int) -> Result<T, c_int> {
    // SAFETY: the option types here are plain integers and structs of them.
    let mut value: T = unsafe { std::mem::zeroed() };
    let mut size = size_of::<T>() as libc::socklen_t;
    // SAFETY: room for a `T`.
    if unsafe { libc::getsockopt(fd, level, name, (&raw mut value).cast(), &mut size) } < 0 {
        return Err(host_failed());
    }
    Ok(value)
}

pub(crate) unsafe extern "win64" fn setsockopt(
    s: usize,
    level: c_int,
    name: c_int,
    value: *const c_char,
    len: c_int,
) -> c_int {
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    let Some(opt) = option(level, name) else {
        once("socket option not supported", format!("level {level:#x} option {name:#x}"));
        set_last_error(WSAENOPROTOOPT);
        return SOCKET_ERROR;
    };
    if value.is_null() {
        set_last_error(WSAEFAULT);
        return SOCKET_ERROR;
    }
    // SAFETY: the caller's `len` bytes.
    let int = unsafe { int_value(value, len) };
    // SAFETY: each option gets the host shape it takes.
    unsafe {
        match opt {
            Opt::Int(l, n) => match int {
                Some(v) => set_host_option(fd, l, n, &v),
                None => fault(),
            },
            Opt::Timeout(n) => match int {
                Some(ms) => {
                    let ms = ms.max(0) as i64;
                    let tv = libc::timeval { tv_sec: ms / 1000, tv_usec: (ms % 1000) * 1000 };
                    set_host_option(fd, libc::SOL_SOCKET, n, &tv)
                }
                None => fault(),
            },
            Opt::Linger if len >= 4 => {
                let on = value.cast::<u16>().read_unaligned();
                let secs = value.cast::<u16>().add(1).read_unaligned();
                let l = libc::linger { l_onoff: c_int::from(on), l_linger: c_int::from(secs) };
                set_host_option(fd, libc::SOL_SOCKET, libc::SO_LINGER, &l)
            }
            Opt::Linger => fault(),
            Opt::DontLinger => match int {
                Some(v) => {
                    let l = libc::linger { l_onoff: c_int::from(v == 0), l_linger: 0 };
                    set_host_option(fd, libc::SOL_SOCKET, libc::SO_LINGER, &l)
                }
                None => fault(),
            },
            Opt::Error => {
                set_last_error(WSAENOPROTOOPT);
                SOCKET_ERROR
            }
            Opt::Nothing => 0,
        }
    }
}

fn fault() -> c_int {
    set_last_error(WSAEFAULT);
    SOCKET_ERROR
}

pub(crate) unsafe extern "win64" fn getsockopt(
    s: usize,
    level: c_int,
    name: c_int,
    value: *mut c_char,
    len: *mut c_int,
) -> c_int {
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    let Some(opt) = option(level, name) else {
        once("socket option not supported", format!("level {level:#x} option {name:#x}"));
        set_last_error(WSAENOPROTOOPT);
        return SOCKET_ERROR;
    };
    if value.is_null() || len.is_null() {
        return fault();
    }
    // SAFETY: the caller's length.
    let room = unsafe { *len };
    // SAFETY: each option read in its host shape.
    let out: Result<Vec<u8>, c_int> = unsafe {
        match opt {
            Opt::Int(l, n) => host_option::<c_int>(fd, l, n).map(|v| v.to_le_bytes().to_vec()),
            Opt::Timeout(n) => host_option::<libc::timeval>(fd, libc::SOL_SOCKET, n)
                .map(|tv| ((tv.tv_sec * 1000 + tv.tv_usec / 1000) as u32).to_le_bytes().to_vec()),
            Opt::Linger => host_option::<libc::linger>(fd, libc::SOL_SOCKET, libc::SO_LINGER).map(|l| {
                [(l.l_onoff as u16).to_le_bytes(), (l.l_linger as u16).to_le_bytes()].concat()
            }),
            Opt::DontLinger => host_option::<libc::linger>(fd, libc::SOL_SOCKET, libc::SO_LINGER)
                .map(|l| c_int::from(l.l_onoff == 0).to_le_bytes().to_vec()),
            Opt::Error => host_option::<c_int>(fd, libc::SOL_SOCKET, libc::SO_ERROR)
                .map(|e| if e == 0 { 0u32 } else { wsa_error(e) }.to_le_bytes().to_vec()),
            Opt::Nothing => Ok(0u32.to_le_bytes().to_vec()),
        }
    };
    let out = match out {
        Ok(out) => out,
        Err(failed) => return failed,
    };
    if usize::try_from(room).unwrap_or(0) < out.len() {
        return fault();
    }
    // SAFETY: the caller's `room >= out.len()` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(out.as_ptr(), value.cast::<u8>(), out.len());
        *len = out.len() as c_int;
    }
    0
}

pub(crate) unsafe extern "win64" fn ioctlsocket(s: usize, cmd: c_int, arg: *mut u32) -> c_int {
    const FIONBIO: c_int = 0x8004_667E_u32 as c_int;
    const FIONREAD: c_int = 0x4004_667F;
    let Some(fd) = fd(s) else {
        return SOCKET_ERROR;
    };
    if arg.is_null() {
        return fault();
    }
    match cmd {
        FIONBIO => {
            // SAFETY: the caller's `u_long`.
            let on = unsafe { *arg } != 0;
            // SAFETY: no pointers.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            let flags = if on { flags | libc::O_NONBLOCK } else { flags & !libc::O_NONBLOCK };
            // SAFETY: as above.
            if unsafe { libc::fcntl(fd, libc::F_SETFL, flags) } < 0 {
                return host_failed();
            }
            0
        }
        FIONREAD => {
            let mut n: c_int = 0;
            // SAFETY: `FIONREAD` writes an `int`.
            if unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) } < 0 {
                return host_failed();
            }
            // SAFETY: the caller's `u_long`.
            unsafe { *arg = n.max(0) as u32 };
            0
        }
        _ => {
            once("socket ioctl not supported", format!("{cmd:#x}"));
            set_last_error(WSAEINVAL);
            SOCKET_ERROR
        }
    }
}

#[repr(C)]
pub struct FdSet {
    count: u32,
    sockets: [usize; 64],
}

#[repr(C)]
pub struct Timeval {
    sec: i32,
    usec: i32,
}

fn set_sockets<'a>(set: *const FdSet) -> &'a [usize] {
    // SAFETY: the caller's `fd_set`, or null.
    match unsafe { set.as_ref() } {
        Some(set) => {
            let n = (set.count as usize).min(set.sockets.len());
            // SAFETY: the caller's set, read within the call.
            unsafe { std::slice::from_raw_parts(set.sockets.as_ptr(), n) }
        }
        None => &[],
    }
}

pub(crate) unsafe extern "win64" fn select(
    _nfds: c_int,
    read: *mut FdSet,
    write: *mut FdSet,
    except: *mut FdSet,
    timeout: *const Timeval,
) -> c_int {
    let sets = [(read, libc::POLLIN), (write, libc::POLLOUT), (except, libc::POLLPRI)];
    let mut polls: Vec<libc::pollfd> = Vec::new();
    let mut asked: Vec<(usize, usize)> = Vec::new();
    for (which, &(set, events)) in sets.iter().enumerate() {
        for &s in set_sockets(set) {
            let Some(fd) = fd(s) else {
                return SOCKET_ERROR;
            };
            asked.push((which, polls.len()));
            polls.push(libc::pollfd { fd, events, revents: 0 });
        }
    }
    if polls.is_empty() {
        set_last_error(WSAEINVAL);
        return SOCKET_ERROR;
    }
    // SAFETY: the caller's `timeval`, or null.
    let wait = match unsafe { timeout.as_ref() } {
        Some(t) => (i64::from(t.sec) * 1000 + i64::from(t.usec) / 1000).clamp(0, i64::from(c_int::MAX)) as c_int,
        None => -1,
    };
    let deadline = (wait >= 0).then(|| std::time::Instant::now() + std::time::Duration::from_millis(wait as u64));
    loop {
        let left = deadline.map_or(-1, |d| {
            d.saturating_duration_since(std::time::Instant::now()).as_millis().min(c_int::MAX as u128) as c_int
        });
        // SAFETY: `polls` holds `polls.len()` entries.
        if unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, left) } >= 0 {
            break;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return host_failed();
        }
    }
    let mut total = 0;
    for (which, &(set, events)) in sets.iter().enumerate() {
        // SAFETY: the caller's `fd_set`, or null.
        let Some(set) = (unsafe { set.as_mut() }) else {
            continue;
        };
        let ready: Vec<usize> = asked
            .iter()
            .filter(|&&(w, _)| w == which)
            .map(|&(_, i)| &polls[i])
            // A hang-up or an error makes a socket readable; a failed connect shows in the except
            // set, not the write set, as Winsock reports it.
            .filter(|p| match events {
                libc::POLLIN => p.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0,
                libc::POLLOUT => p.revents & libc::POLLOUT != 0 && p.revents & libc::POLLERR == 0,
                _ => p.revents & (libc::POLLPRI | libc::POLLERR) != 0,
            })
            .map(|p| p.fd as usize)
            .collect();
        set.count = ready.len() as u32;
        set.sockets[..ready.len()].copy_from_slice(&ready);
        total += ready.len() as c_int;
    }
    total
}

pub(crate) unsafe extern "win64" fn __WSAFDIsSet(s: usize, set: *const FdSet) -> c_int {
    set_sockets(set).contains(&s).into()
}

pub(crate) unsafe extern "win64" fn htons(value: u16) -> u16 {
    value.to_be()
}

pub(crate) unsafe extern "win64" fn inet_addr(text: *const c_char) -> u32 {
    if text.is_null() {
        return u32::MAX;
    }
    // SAFETY: a NUL-terminated string from the caller.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    text.trim()
        .parse::<Ipv4Addr>()
        .map_or(u32::MAX, |a| u32::from_ne_bytes(a.octets()))
}

pub(crate) unsafe extern "win64" fn gethostname(name: *mut c_char, len: c_int) -> c_int {
    const NAME: &[u8] = b"localhost\0";
    if name.is_null() || (len as usize) < NAME.len() {
        return fault();
    }
    // SAFETY: `len` bytes of the caller's buffer, at least the name's.
    unsafe { std::ptr::copy_nonoverlapping(NAME.as_ptr().cast(), name, NAME.len()) };
    0
}

/// The addresses a name has without asking the network: `localhost` and the empty name (this
/// machine's addresses on Windows, its loopback ones here; IPv6 first, as Windows orders them),
/// an IP literal, or none (logged) for any other name.
fn addresses(name: &str) -> Option<Vec<IpAddr>> {
    let bare = name.trim_start_matches('[').trim_end_matches(']');
    if bare.is_empty() || bare.eq_ignore_ascii_case("localhost") {
        return Some(vec![Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()]);
    }
    match bare.parse::<IpAddr>() {
        Ok(ip) => Some(vec![ip]),
        Err(_) => {
            once("network name lookup blocked", name.to_owned());
            None
        }
    }
}

struct HostEnt {
    entry: [usize; 4],
    _name: std::ffi::CString,
    _aliases: Box<[usize; 1]>,
    _addresses: Vec<[u8; 4]>,
    _list: Vec<usize>,
}

thread_local! {
    static HOSTENT: std::cell::RefCell<Option<Box<HostEnt>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) unsafe extern "win64" fn gethostbyname(name: *const c_char) -> *mut c_void {
    let name = if name.is_null() {
        "localhost".to_owned()
    } else {
        // SAFETY: a NUL-terminated string from the caller.
        unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
    };
    let v4: Vec<[u8; 4]> = addresses(&name)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) => Some(v4.octets()),
            IpAddr::V6(_) => None,
        })
        .collect();
    if v4.is_empty() {
        set_last_error(WSAHOST_NOT_FOUND);
        return null_mut();
    }
    let c_name = std::ffi::CString::new(name).unwrap_or_default();
    let aliases = Box::new([0usize; 1]);
    let mut list: Vec<usize> = v4.iter().map(|a| a.as_ptr() as usize).collect();
    list.push(0);
    // h_name, h_aliases, h_addrtype (2) and h_length (4) packed as two shorts, h_addr_list.
    let entry = [
        c_name.as_ptr() as usize,
        aliases.as_ptr() as usize,
        usize::from(WIN_AF_INET) | (4 << 16),
        list.as_ptr() as usize,
    ];
    let mut kept = Box::new(HostEnt { entry, _name: c_name, _aliases: aliases, _addresses: v4, _list: list });
    let at = kept.entry.as_mut_ptr().cast();
    HOSTENT.with(|h| *h.borrow_mut() = Some(kept));
    at
}

#[repr(C)]
pub struct AddrInfo {
    flags: c_int,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
    addrlen: usize,
    canonname: *mut c_char,
    addr: *mut u8,
    next: *mut AddrInfo,
}

const AI_PASSIVE: c_int = 0x1;
const AI_CANONNAME: c_int = 0x2;
const AI_NUMERICHOST: c_int = 0x4;

fn port(service: &str) -> Option<u16> {
    service.parse().ok().or(match service.to_ascii_lowercase().as_str() {
        "http" => Some(80),
        "https" => Some(443),
        "ftp" => Some(21),
        _ => None,
    })
}

pub(crate) unsafe extern "win64" fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const AddrInfo,
    res: *mut *mut AddrInfo,
) -> c_int {
    let fail = |code: u32| {
        set_last_error(code);
        code as c_int
    };
    if res.is_null() || (node.is_null() && service.is_null()) {
        return fail(WSAHOST_NOT_FOUND);
    }
    // SAFETY: the caller's writable pointer.
    unsafe { *res = null_mut() };
    // SAFETY: the caller's hints, or null.
    let hints = unsafe { hints.as_ref() };
    let (flags, family, socktype, protocol) =
        hints.map_or((0, 0, 0, 0), |h| (h.flags, h.family, h.socktype, h.protocol));
    if family != 0 && family != c_int::from(WIN_AF_INET) && family != c_int::from(WIN_AF_INET6) {
        return fail(WSAEAFNOSUPPORT);
    }
    let port = if service.is_null() {
        0
    } else {
        // SAFETY: a NUL-terminated string from the caller.
        let text = unsafe { CStr::from_ptr(service) }.to_string_lossy();
        match port(&text) {
            Some(port) => port,
            None => return fail(WSATYPE_NOT_FOUND),
        }
    };
    let name = (!node.is_null())
        // SAFETY: a NUL-terminated string from the caller.
        .then(|| unsafe { CStr::from_ptr(node) }.to_string_lossy().into_owned());
    let ips = match &name {
        None if flags & AI_PASSIVE != 0 => vec![Ipv6Addr::UNSPECIFIED.into(), Ipv4Addr::UNSPECIFIED.into()],
        None => vec![Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()],
        Some(name) if flags & AI_NUMERICHOST != 0 && name.parse::<IpAddr>().is_err() => {
            return fail(WSAHOST_NOT_FOUND);
        }
        Some(name) => match addresses(name) {
            Some(ips) => ips,
            None => return fail(WSAHOST_NOT_FOUND),
        },
    };
    let ips: Vec<IpAddr> = ips
        .into_iter()
        .filter(|ip| match family {
            0 => true,
            f if f == c_int::from(WIN_AF_INET) => ip.is_ipv4(),
            _ => ip.is_ipv6(),
        })
        .collect();
    if ips.is_empty() {
        return fail(WSAHOST_NOT_FOUND);
    }
    let mut next: *mut AddrInfo = null_mut();
    for (i, ip) in ips.iter().enumerate().rev() {
        let addr = Box::leak(win_addr(SocketAddr::new(*ip, port)).into_boxed_slice());
        let canonname = match (&name, i, flags & AI_CANONNAME != 0) {
            (Some(name), 0, true) => std::ffi::CString::new(name.as_str()).unwrap_or_default().into_raw(),
            _ => null_mut(),
        };
        next = Box::into_raw(Box::new(AddrInfo {
            flags: 0,
            family: c_int::from(if ip.is_ipv4() { WIN_AF_INET } else { WIN_AF_INET6 }),
            socktype,
            protocol,
            addrlen: addr.len(),
            canonname,
            addr: addr.as_mut_ptr(),
            next,
        }));
    }
    // SAFETY: the caller's writable pointer.
    unsafe { *res = next };
    0
}

pub(crate) unsafe extern "win64" fn freeaddrinfo(mut info: *mut AddrInfo) {
    while !info.is_null() {
        // SAFETY: an entry `getaddrinfo` boxed, its address a boxed slice of `addrlen` bytes.
        let entry = unsafe { Box::from_raw(info) };
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(entry.addr, entry.addrlen)));
            if !entry.canonname.is_null() {
                drop(std::ffi::CString::from_raw(entry.canonname));
            }
        }
        info = entry.next;
    }
}

fn ordinal_name(ordinal: &str) -> Option<&'static str> {
    Some(match ordinal.parse::<u16>().ok()? {
        1 => "accept",
        2 => "bind",
        3 => "closesocket",
        4 => "connect",
        5 => "getpeername",
        6 => "getsockname",
        7 => "getsockopt",
        9 => "htons",
        10 => "ioctlsocket",
        11 => "inet_addr",
        13 => "listen",
        16 => "recv",
        17 => "recvfrom",
        18 => "select",
        19 => "send",
        20 => "sendto",
        21 => "setsockopt",
        22 => "shutdown",
        23 => "socket",
        52 => "gethostbyname",
        57 => "gethostname",
        111 => "WSAGetLastError",
        112 => "WSASetLastError",
        115 => "WSAStartup",
        116 => "WSACleanup",
        151 => "__WSAFDIsSet",
        _ => return None,
    })
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    let name = match name.strip_prefix('#') {
        Some(ordinal) if dll.eq_ignore_ascii_case("ws2_32.dll") => ordinal_name(ordinal)?,
        _ => name,
    };
    Some(match name {
        "WSAStartup" => WSAStartup as *const () as usize,
        "WSACleanup" => WSACleanup as *const () as usize,
        "WSAGetLastError" => WSAGetLastError as *const () as usize,
        "WSASetLastError" => WSASetLastError as *const () as usize,
        "socket" => socket as *const () as usize,
        "accept" => accept as *const () as usize,
        "bind" => bind as *const () as usize,
        "closesocket" => closesocket as *const () as usize,
        "connect" => connect as *const () as usize,
        "getpeername" => getpeername as *const () as usize,
        "getsockname" => getsockname as *const () as usize,
        "getsockopt" => getsockopt as *const () as usize,
        "setsockopt" => setsockopt as *const () as usize,
        "ioctlsocket" => ioctlsocket as *const () as usize,
        "listen" => listen as *const () as usize,
        "shutdown" => shutdown as *const () as usize,
        "recv" => recv as *const () as usize,
        "recvfrom" => recvfrom as *const () as usize,
        "send" => send as *const () as usize,
        "sendto" => sendto as *const () as usize,
        "select" => select as *const () as usize,
        "__WSAFDIsSet" => __WSAFDIsSet as *const () as usize,
        "htons" => htons as *const () as usize,
        "inet_addr" => inet_addr as *const () as usize,
        "gethostbyname" => gethostbyname as *const () as usize,
        "gethostname" => gethostname as *const () as usize,
        "getaddrinfo" => getaddrinfo as *const () as usize,
        "freeaddrinfo" => freeaddrinfo as *const () as usize,
        _ => return None,
    })
}

const _: () = assert!(size_of::<AddrInfo>() == 48 && size_of::<FdSet>() == 520);

/// Held by every test that makes sockets: a descriptor one closes may be the next one another
/// test is given, and a close checked twice would close that one.
#[cfg(test)]
pub(crate) static TEST_SOCKETS: Mutex<()> = Mutex::new(());

#[cfg(test)]
const NAMESPACE_TESTS: &[&str] = &[
    "winsock::tests::a_wildcard_server_on_loopback_talks_to_a_client",
    "winsock::tests::nothing_leaves_the_machine",
    "winsock::tests::select_waits_its_timeout_through_signals",
    "winsock::tests::recv_waits_its_timeout_through_signals",
    "winsock::tests::two_threads_closing_one_socket_close_it_once",
    "winsock::tests::recv_and_recvfrom_read_into_the_card_driver_s_watched_pages",
];

// One `unshare -rn` child runs all of these, and each caller reads its own line of the result.
#[cfg(test)]
fn in_loopback_namespace(test_name: &str, body: impl FnOnce()) {
    if pengvin_linux::net::is_loopback_only().unwrap_or(false) {
        body();
        return;
    }
    assert!(NAMESPACE_TESTS.contains(&test_name), "{test_name} is not in NAMESPACE_TESTS");
    static CHILD: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let exe = std::env::current_exe().expect("current_exe");
        let _forking = crate::forks::starting();
        let run = std::process::Command::new("unshare")
            .arg("-rn")
            .arg(exe)
            .args(["--exact", "--include-ignored", "--test-threads=1"])
            .args(NAMESPACE_TESTS)
            .output();
        match run {
            Ok(out) => format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(err) => format!("failed to run unshare -rn: {err}"),
        }
    });
    assert!(
        CHILD.contains(&format!("test {test_name} ... ok\n")),
        "{test_name} did not pass inside unshare -rn:\n{}",
        *CHILD
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null;

    fn serial() -> pengvin_probe::MutexGuard<'static, ()> {
        TEST_SOCKETS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn v4(ip: [u8; 4], port: u16) -> [u8; 16] {
        let mut a = [0u8; 16];
        a[..2].copy_from_slice(&WIN_AF_INET.to_le_bytes());
        a[2..4].copy_from_slice(&port.to_be_bytes());
        a[4..8].copy_from_slice(&ip);
        a
    }

    #[test]
    fn startup_fills_wsadata_at_the_x64_offsets() {
        let mut data = [0xAAu8; 408];
        unsafe { assert_eq!(WSAStartup(0x0202, data.as_mut_ptr()), 0) };
        assert_eq!(&data[..4], &[2, 2, 2, 2]);
        assert_eq!(&data[8..16], &[0; 8], "lpVendorInfo is null");
        assert_eq!(&data[16..27], b"WinSock 2.0");
        assert_eq!(&data[273..280], b"Running");
    }

    #[test]
    fn socket_refuses_outside_loopback_namespace() {
        assert!(
            !pengvin_linux::net::is_loopback_only().unwrap(),
            "this runner is already loopback-only, so the refusal cannot be seen"
        );
        let _serial = serial();
        unsafe {
            assert_eq!(socket(2, 1, 6), INVALID_SOCKET);
            assert_eq!(WSAGetLastError(), WSAENETDOWN as c_int);
        }
    }

    #[test]
    #[ignore = "kernel: needs unprivileged user namespaces (unshare -rn)"]
    fn nothing_leaves_the_machine() {
        in_loopback_namespace("winsock::tests::nothing_leaves_the_machine", || {
        let _serial = serial();
        unsafe {
            let tcp = socket(2, 1, 6);
            assert_ne!(tcp, INVALID_SOCKET);
            let away = v4([93, 184, 216, 34], 80);
            assert_eq!(connect(tcp, away.as_ptr(), 16), -1);
            assert_eq!(WSAGetLastError(), 10051, "kernel ENETUNREACH -> WSAENETUNREACH");
            let non_local = v4([192, 0, 2, 1], 0);
            assert_eq!(bind(tcp, non_local.as_ptr(), 16), -1);
            assert_eq!(WSAGetLastError(), 10049, "kernel EADDRNOTAVAIL -> WSAEADDRNOTAVAIL");
            let mut not_ip = [0u8; 16];
            not_ip[0] = 1;
            assert_eq!(bind(tcp, not_ip.as_ptr(), 16), -1);
            assert_eq!(WSAGetLastError(), 10049);
            assert_eq!(bind(tcp, null(), 16), -1);
            assert_eq!(WSAGetLastError(), 10014);
            assert_eq!(setsockopt(tcp, 0, 9, (&raw const away).cast(), 4), -1);
            assert_eq!(WSAGetLastError(), 10042);
            closesocket(tcp);

            let udp = socket(2, 2, 17);
            assert_eq!(sendto(udp, c"x".as_ptr(), 1, 0, v4([8, 8, 8, 8], 53).as_ptr(), 16), -1);
            assert_eq!(WSAGetLastError(), 10051, "kernel ENETUNREACH -> WSAENETUNREACH");
            assert_eq!(sendto(udp, c"x".as_ptr(), 1, 0, v4([127, 0, 0, 1], 9).as_ptr(), 16), 1);
            let (mut name, mut len) = ([0u8; 16], 16);
            assert_eq!(getsockname(udp, name.as_mut_ptr(), &mut len), 0);
            assert_ne!(u16::from_be_bytes([name[2], name[3]]), 0, "auto-bound inside loopback-only netns");
            closesocket(udp);

            let v6 = socket(23, 2, 17);
            assert_ne!(v6, INVALID_SOCKET, "this host has no IPv6: error {}", WSAGetLastError());
            let (mut only, mut only_len) = (0i32, 4);
            assert_eq!(getsockopt(v6, 41, 27, (&raw mut only).cast(), &mut only_len), 0);
            assert_eq!(only, 1, "IPv6 only, as on Windows");
            let mut ext6 = [0u8; 28];
            ext6[..2].copy_from_slice(&WIN_AF_INET6.to_le_bytes());
            ext6[2..4].copy_from_slice(&53u16.to_be_bytes());
            ext6[8..24].copy_from_slice(&[0x20, 0x01, 0x48, 0x60, 0x48, 0x60, 0, 0, 0, 0, 0, 0, 0, 0, 0x88, 0x88]);
            assert_eq!(sendto(v6, c"x".as_ptr(), 1, 0, ext6.as_ptr(), 28), -1);
            assert_eq!(WSAGetLastError(), 10051, "kernel IPv6 ENETUNREACH -> WSAENETUNREACH");
            let mut lo6 = [0u8; 28];
            lo6[..2].copy_from_slice(&WIN_AF_INET6.to_le_bytes());
            lo6[2..4].copy_from_slice(&9u16.to_be_bytes());
            lo6[23] = 1;
            assert_eq!(sendto(v6, c"x".as_ptr(), 1, 0, lo6.as_ptr(), 28), 1);
            let (mut name6, mut len6) = ([0u8; 28], 28);
            assert_eq!(getsockname(v6, name6.as_mut_ptr(), &mut len6), 0);
            assert_eq!(u16::from_le_bytes([name6[0], name6[1]]), 23);
            assert_ne!(u16::from_be_bytes([name6[2], name6[3]]), 0);
            let (mut small, mut small_len) = ([0u8; 16], 16);
            assert_eq!(getsockname(v6, small.as_mut_ptr(), &mut small_len), -1);
            assert_eq!(WSAGetLastError(), 10014);
            closesocket(v6);
        }
        });
    }

    #[test]
    #[ignore = "kernel: needs unprivileged user namespaces (unshare -rn)"]
    fn recv_and_recvfrom_read_into_the_card_driver_s_watched_pages() {
        in_loopback_namespace("winsock::tests::recv_and_recvfrom_read_into_the_card_driver_s_watched_pages", || {
        use crate::winmem::tests::{DriverPages, serial as watch_serial};
        const PAGE: usize = pengvin_linux::mem::PAGE;
        let _serial = serial();
        let _watch = watch_serial();
        let pages = DriverPages::new();
        unsafe {
            let rx = socket(2, 2, 17);
            assert_eq!(bind(rx, v4([127, 0, 0, 1], 0).as_ptr(), 16), 0);
            let (mut name, mut len) = ([0u8; 16], 16);
            assert_eq!(getsockname(rx, name.as_mut_ptr(), &mut len), 0);
            let ms = 2000u32;
            assert_eq!(setsockopt(rx, 0xffff, 0x1006, (&raw const ms).cast(), 4), 0);
            let tx = socket(2, 2, 17);
            assert_eq!(sendto(tx, c"hello".as_ptr(), 5, 0, name.as_ptr(), 16), 5);
            let got = recv(rx, (pages.at + PAGE + 8) as *mut c_char, 64, 0);
            assert_eq!(got, 5, "recv: error {}", WSAGetLastError());
            assert_eq!(std::slice::from_raw_parts((pages.at + PAGE + 8) as *const u8, 5), b"hello");
            assert_eq!(pages.listed(), [PAGE], "recv");
            assert_eq!(sendto(tx, c"again".as_ptr(), 5, 0, name.as_ptr(), 16), 5);
            let (mut from, mut from_len) = ([0u8; 16], 16);
            let got = recvfrom(rx, (pages.at + 3 * PAGE) as *mut c_char, 64, 0, from.as_mut_ptr(), &mut from_len);
            assert_eq!(got, 5, "recvfrom: error {}", WSAGetLastError());
            assert_eq!(pages.listed(), [PAGE, 3 * PAGE], "recvfrom");
            assert_eq!(closesocket(tx), 0);
            assert_eq!(closesocket(rx), 0);
        }
        });
    }
}
