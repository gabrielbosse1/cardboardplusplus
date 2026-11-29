//! Shared helpers for the integration-test targets. The e2e suite includes
//! this module via `#[path]`; each other user declares `mod support;`.
use std::net::TcpListener;

/// Binds 127.0.0.1:`port` with SO_REUSEADDR set before bind. The test
/// fixtures bind the fixed wire-contract ports (42070-42074), and sockets a
/// finished test process leaves behind sit in TIME_WAIT for ~60s on Linux
/// and minutes on Windows; a plain bind of the same port fails for that
/// whole window. A listener created here rebinds immediately in
/// back-to-back `cargo test` runs.
pub fn bind_reusable_tcp_listener(port: u16) -> std::io::Result<TcpListener> {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    // Windows note: SO_REUSEADDR here also permits a second live socket to
    // bind the same address. Every caller owns its port for the whole test
    // process (cargo runs test binaries one at a time, the fake sidecar
    // keeps its listener for its process lifetime, and the rebind test
    // closes each listener before rebinding), so two live binds never
    // coexist by construction.
    sock.set_reuse_address(true)?;
    sock.bind(&socket2::SockAddr::from(std::net::SocketAddr::from((
        [127, 0, 0, 1],
        port,
    ))))?;
    sock.listen(128)?;
    Ok(sock.into())
}
