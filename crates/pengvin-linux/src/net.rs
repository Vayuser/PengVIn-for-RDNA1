
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::io;
use std::os::fd::AsFd;
use std::ptr::null_mut;

use crate::sys;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub flags: u32,
}

impl Interface {
    pub fn is_loopback(&self) -> bool {
        self.flags & (libc::IFF_LOOPBACK as u32) != 0
    }

    pub fn is_up(&self) -> bool {
        self.flags & (libc::IFF_UP as u32) != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkIsolation {
    AlreadyIsolated,
    EnteredNamespace,
}

pub fn interfaces() -> Result<Vec<Interface>, String> {
    let mut head: *mut libc::ifaddrs = null_mut();
    // SAFETY: `getifaddrs` writes the head of a linked list freed below with `freeifaddrs`.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(format!("getifaddrs failed: {}", io::Error::last_os_error()));
    }
    struct Guard(*mut libc::ifaddrs);
    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `getifaddrs`.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }
    let _guard = Guard(head);

    let mut by_name: BTreeMap<String, u32> = BTreeMap::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a valid node in the `getifaddrs` list until `_guard` drops.
        let entry = unsafe { &*cur };
        if !entry.ifa_name.is_null() {
            // SAFETY: kernel-provided NUL-terminated interface name.
            let name = unsafe { CStr::from_ptr(entry.ifa_name) }
                .to_string_lossy()
                .into_owned();
            by_name
                .entry(name)
                .and_modify(|flags| *flags |= entry.ifa_flags)
                .or_insert(entry.ifa_flags);
        }
        cur = entry.ifa_next;
    }

    Ok(by_name
        .into_iter()
        .map(|(name, flags)| Interface { name, flags })
        .collect())
}

fn interfaces_are_loopback_only(ifaces: &[Interface]) -> bool {
    !ifaces.is_empty() && ifaces.iter().all(Interface::is_loopback)
}

fn loopback_interface_is_up(ifaces: &[Interface]) -> bool {
    ifaces
        .iter()
        .any(|iface| iface.is_loopback() && iface.is_up())
}

pub fn is_loopback_only() -> Result<bool, String> {
    Ok(interfaces_are_loopback_only(&interfaces()?))
}

pub fn loopback_is_up() -> Result<bool, String> {
    Ok(loopback_interface_is_up(&interfaces()?))
}

pub fn bring_loopback_up() -> Result<(), String> {
    if loopback_is_up()? {
        return Ok(());
    }

    let socket = std::net::UdpSocket::bind("0.0.0.0:0")
        .or_else(|_| std::net::UdpSocket::bind("[::]:0"))
        .map_err(|e| format!("cannot open control socket to bring lo up: {e}"))?;
    let flags = sys::interface_flags(socket.as_fd(), "lo")
        .map_err(|e| format!("SIOCGIFFLAGS on lo failed: {e}"))?;
    if flags & libc::IFF_UP == 0 {
        sys::set_interface_flags(socket.as_fd(), "lo", flags | libc::IFF_UP)
            .map_err(|e| format!("SIOCSIFFLAGS(IFF_UP) on lo failed: {e}"))?;
    }
    Ok(())
}

pub fn isolate_loopback_only() -> Result<NetworkIsolation, String> {
    let ifaces = interfaces()?;
    if interfaces_are_loopback_only(&ifaces) {
        if !loopback_interface_is_up(&ifaces) {
            bring_loopback_up()?;
        }
        verify_isolated()?;
        return Ok(NetworkIsolation::AlreadyIsolated);
    }

    let euid = sys::euid();
    let egid = sys::egid();

    if let Err(err) = sys::unshare_user_net() {
        let hint = match err.raw_os_error() {
            Some(libc::EINVAL) => " (process is already multi-threaded; isolate before spawning threads or launch via unshare -rnm)",
            Some(libc::EPERM | libc::EACCES) => " (unprivileged user namespaces are restricted on this host; launch via unshare -rnm)",
            _ => "",
        };
        return Err(format!(
            "unshare(CLONE_NEWUSER | CLONE_NEWNET) failed: {err}{hint}"
        ));
    }

    // Kernel requires writing "deny" to setgroups before unprivileged gid_map updates.
    if let Err(err) = std::fs::write("/proc/self/setgroups", "deny\n")
        && err.kind() != io::ErrorKind::NotFound
    {
        return Err(format!("writing /proc/self/setgroups failed: {err}"));
    }
    std::fs::write("/proc/self/uid_map", format!("{euid} {euid} 1\n"))
        .map_err(|err| format!("writing /proc/self/uid_map failed: {err}"))?;
    std::fs::write("/proc/self/gid_map", format!("{egid} {egid} 1\n"))
        .map_err(|err| format!("writing /proc/self/gid_map failed: {err}"))?;

    bring_loopback_up()?;
    verify_isolated()?;
    Ok(NetworkIsolation::EnteredNamespace)
}

fn verify_isolated() -> Result<(), String> {
    let ifaces = interfaces()?;
    if !interfaces_are_loopback_only(&ifaces) {
        let non_lo: Vec<&str> = ifaces
            .iter()
            .filter(|i| !i.is_loopback())
            .map(|i| i.name.as_str())
            .collect();
        return Err(format!(
            "network namespace still exposes non-loopback interfaces: {}",
            non_lo.join(", ")
        ));
    }
    if !loopback_interface_is_up(&ifaces) {
        return Err("loopback interface lo is still down after isolation".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
    use std::process::Command;

    const CHILD: &str = "wrapped";

    fn iface(name: &str, flags: i32) -> Interface {
        Interface {
            name: name.to_owned(),
            flags: flags as u32,
        }
    }

    #[test]
    fn loopback_predicates_classify_interface_lists() {
        let lo_down = [iface("lo", libc::IFF_LOOPBACK)];
        assert!(interfaces_are_loopback_only(&lo_down));
        assert!(!loopback_interface_is_up(&lo_down));

        let lo_up = [iface("lo", libc::IFF_LOOPBACK | libc::IFF_UP)];
        assert!(interfaces_are_loopback_only(&lo_up));
        assert!(loopback_interface_is_up(&lo_up));

        let with_eth = [
            iface("lo", libc::IFF_LOOPBACK | libc::IFF_UP),
            iface("eth0", libc::IFF_UP),
        ];
        assert!(!interfaces_are_loopback_only(&with_eth));
        assert!(loopback_interface_is_up(&with_eth));

        assert!(!interfaces_are_loopback_only(&[]));
        assert!(!loopback_interface_is_up(&[]));
    }

    fn assert_kernel_enforces_no_cable_with_loopback_up() {
        assert!(is_loopback_only().expect("is_loopback_only"));
        assert!(loopback_is_up().expect("loopback_is_up"));
        assert_eq!(
            isolate_loopback_only().expect("idempotent isolate"),
            NetworkIsolation::AlreadyIsolated
        );

        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("bind 0.0.0.0:0");
        let port = listener.local_addr().expect("local_addr").port();
        let client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect 127.0.0.1");
        let (_accepted, peer) = listener.accept().expect("accept");
        assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
        drop(client);

        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("bind udp");
        assert_eq!(udp.send_to(b"ok", (Ipv4Addr::LOCALHOST, 9)).expect("lo udp"), 2);
        let ext_udp = udp.send_to(b"no", SocketAddr::from(([8, 8, 8, 8], 53)));
        assert_eq!(
            ext_udp.unwrap_err().raw_os_error(),
            Some(libc::ENETUNREACH),
            "external UDP must be blocked by the kernel"
        );
        let ext_tcp = TcpStream::connect(SocketAddr::from(([93, 184, 216, 34], 80)));
        assert_eq!(
            ext_tcp.unwrap_err().raw_os_error(),
            Some(libc::ENETUNREACH),
            "external TCP must be blocked by the kernel"
        );
        let ext_bind = TcpListener::bind(SocketAddr::from(([192, 0, 2, 1], 0)));
        assert_eq!(
            ext_bind.unwrap_err().raw_os_error(),
            Some(libc::EADDRNOTAVAIL),
            "non-local bind must be rejected by the kernel"
        );
    }

    #[test]
    #[ignore = "kernel: needs unshare(1) and unprivileged user namespaces"]
    fn unshare_wrapper_brings_lo_up_and_enforces_no_cable() {
        if std::env::args().any(|a| a == CHILD) {
            assert!(is_loopback_only().expect("is_loopback_only"));
            assert!(!loopback_is_up().expect("lo starts down under unshare -rn"));
            assert_eq!(
                isolate_loopback_only().expect("bring lo up in already-isolated netns"),
                NetworkIsolation::AlreadyIsolated
            );
            assert_kernel_enforces_no_cable_with_loopback_up();
            return;
        }

        let exe = std::env::current_exe().expect("current_exe");
        let out = Command::new("unshare")
            .args([
                "-rn",
                exe.to_str().expect("utf-8 test exe path"),
                "--exact",
                "net::tests::unshare_wrapper_brings_lo_up_and_enforces_no_cable",
                "--test-threads=1",
                "--nocapture",
                "--include-ignored",
                CHILD,
            ])
            .output()
            .expect("run unshare -rn");
        assert!(
            out.status.success(),
            "wrapped netns child failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
