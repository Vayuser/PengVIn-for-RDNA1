//! Uses `harness = false` so the process stays strictly single-threaded before calling
//! `unshare(CLONE_NEWUSER | CLONE_NEWNET)` (just like `apps/pengvin/src/main.rs`).

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};

use pengvin_linux::net::{
    NetworkIsolation, is_loopback_only, isolate_loopback_only, loopback_is_up,
};

fn main() {
    let was_isolated = is_loopback_only().expect("is_loopback_only before isolate");
    match isolate_loopback_only() {
        Ok(mode) => {
            if was_isolated {
                assert_eq!(mode, NetworkIsolation::AlreadyIsolated);
            } else {
                assert_eq!(mode, NetworkIsolation::EnteredNamespace);
            }
        }
        Err(why)
            if why.contains("Operation not permitted") || why.contains("Permission denied") =>
        {
            eprintln!(
                "net_isolate: unprivileged user namespaces restricted on this host ({why}); skipping"
            );
            return;
        }
        Err(why) => panic!("isolate_loopback_only failed in single-threaded process: {why}"),
    }

    assert!(is_loopback_only().expect("is_loopback_only after isolate"));
    assert!(loopback_is_up().expect("loopback_is_up after isolate"));
    assert_eq!(
        isolate_loopback_only().expect("idempotent second isolate"),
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
    assert_eq!(
        udp.send_to(b"no", SocketAddr::from(([8, 8, 8, 8], 53)))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENETUNREACH),
        "external UDP must fail with ENETUNREACH from the kernel"
    );
    assert_eq!(
        TcpStream::connect(SocketAddr::from(([93, 184, 216, 34], 80)))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENETUNREACH),
        "external TCP must fail with ENETUNREACH from the kernel"
    );
    assert_eq!(
        TcpListener::bind(SocketAddr::from(([192, 0, 2, 1], 0)))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EADDRNOTAVAIL),
        "non-local bind must fail with EADDRNOTAVAIL from the kernel"
    );
}
