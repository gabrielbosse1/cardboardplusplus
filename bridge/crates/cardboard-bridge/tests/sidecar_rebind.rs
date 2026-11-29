//! Back-to-back bind guard for the MediaPipe sidecar port: a test process
//! that exits with open sidecar connections leaves TIME_WAIT entries on
//! 42073 behind, and the next `cargo test` run must still bind the fake
//! sidecar immediately (see `support::bind_reusable_tcp_listener`). Runs as
//! its own test binary so the e2e suite's live listener never coexists with
//! these binds, and so the first bind here also lands on top of whatever
//! earlier targets in the same `cargo test` invocation left on the port.
mod support;
use std::net::TcpStream;
/// MediaPipe sidecar port — locked wire contract (AGENTS.md).
const PORT: u16 = 42073;

#[test]
fn sidecar_port_binds_immediately_while_time_wait_entries_linger() {
    // Round 1 leaves the exact shape a finished test process leaves: one
    // connection whose server side closes while the client is still
    // attached, putting the accepted socket into TIME_WAIT with local port
    // 42073.
    let listener = support::bind_reusable_tcp_listener(PORT).expect("bind 42073 (port must be free)");
    let client = TcpStream::connect(("127.0.0.1", PORT)).expect("client connects to the listener");
    let (accepted, _peer) = listener.accept().expect("listener accepts the client");
    drop(accepted); // server-side close first: TIME_WAIT with local port 42073
    drop(listener);
    drop(client);

    // Two immediate rebinds: the second pass binds on top of the first
    // pass's own TIME_WAIT entries too. Each rebind must both bind and
    // serve a fresh connection.
    for _ in 0..2 {
        let rebound =
            support::bind_reusable_tcp_listener(PORT).expect("rebind 42073 while TIME_WAIT entries exist");
        let c = TcpStream::connect(("127.0.0.1", PORT)).expect("client connects to the rebound listener");
        let (a, _peer) = rebound.accept().expect("rebound listener accepts the client");
        drop(a); // server-side close first again
        drop(c);
        drop(rebound);
    }
}
