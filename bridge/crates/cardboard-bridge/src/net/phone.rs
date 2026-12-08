use std::net::{SocketAddr, UdpSocket};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use crate::app::SharedState;
use crate::net::telemetry::{self, TelemetryPacket};
use crate::net::{SENSOR_PORT, TELEMETRY_PORT};
/// Lazily-bound socket for the sensor forward path (bridge -> driver, UDP
/// 42074). Created on first relay so unit tests using apply_packet never bind.
static SENSOR_SOCK: OnceLock<UdpSocket> = OnceLock::new();
fn sensor_sock() -> &'static UdpSocket {
    SENSOR_SOCK.get_or_init(|| UdpSocket::bind("0.0.0.0:0").expect("sensor forward socket"))
}
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const PHONE_TIMEOUT: Duration = Duration::from_secs(4);
/// Starts the telemetry listener (UDP 42071) on a background thread. Binds the
/// socket, logs-and-returns on failure, and hands ownership to telemetry_loop.
pub fn spawn(state: SharedState) {
    let sock = match UdpSocket::bind(format!("0.0.0.0:{TELEMETRY_PORT}")) {
        Ok(sock) => sock,
        Err(err) => {
            if let Ok(mut s) = state.lock() {
                s.push_log(format!("telemetry bind on {TELEMETRY_PORT} failed: {err}"));
            }
            return;
        }
    };
    let _ = sock.set_read_timeout(Some(POLL_INTERVAL));
    if let Ok(mut s) = state.lock() {
        s.push_log(format!("telemetry listener on udp {TELEMETRY_PORT}"));
    }
    std::thread::spawn(move || telemetry_loop(sock, state));
}
/// Receive loop: parses each datagram, relays raw gyro/rotation frames to the
/// driver (latest-wins, no decode needed), and folds the parsed packet into
/// shared state. Read timeouts just re-arm the loop; after 10s of total
/// silence it logs a one-time firewall hint, and every tick refreshes the
/// phone-timeout check so a vanished phone clears the connected pill. The
/// same loop paces the small RTT echo probes (tag 0x21) the phone answers.
fn telemetry_loop(sock: UdpSocket, state: SharedState) {
    let mut buf = [0u8; 65535];
    let mut last_seen = None::<Instant>;
    let started = Instant::now();
    let mut silence_hinted = false;
    let mut next_echo = Instant::now() + ECHO_INTERVAL;
    let mut outstanding: Option<(u64, Instant)> = None;
    let mut next_nonce: u64 = 0;
    loop {
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                let packet = telemetry::parse_packet(&buf[..n]);
                if matches!(packet, TelemetryPacket::Unknown) {
                    crate::debug_log!(
                        state,
                        "[phone] ignored unknown {}-byte datagram from {src}",
                        n
                    );
                } else {
                    last_seen = Some(Instant::now());
                }
                let raw = &buf[..n];
                if !raw.is_empty()
                    && ((raw[0] == 0x10 && n == 45) || (raw[0] == 0x12 && n == 25))
                {
                    relay_raw_to_driver(raw);
                }
                if let TelemetryPacket::EchoResp(resp) = packet {
                    let now = Instant::now();
                    if let Some((nonce, sent)) = outstanding {
                        if nonce == resp.nonce {
                            crate::net_monitor::ECHO_RECEIVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let rtt = now.duration_since(sent).as_secs_f32() * 1000.0;
                            if let Ok(mut s) = state.lock() {
                                s.note_rtt(now, rtt);
                            }
                            outstanding = None;
                        }
                    }
                } else {
                    let hello = matches!(packet, TelemetryPacket::Hello(_));
                    apply_packet(&state, packet, src);
                    // A fresh hello means a (re)started phone app: re-assert
                    // the desired microphone state so the phone and the
                    // bridge never disagree across a reconnect.
                    if hello {
                        send_mic_control_current(&state);
                    }
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
            {
            }
            Err(_) => {
            }
        }
        // Echo probes: 9 bytes every 2 s while the phone is known. An
        // unanswered probe is simply lost evidence (the monitor reports the
        // echo gap); probes never retransmit and never block the loop.
        if next_echo.elapsed() >= ECHO_INTERVAL {
            next_echo = Instant::now();
            let addr = state.lock().ok().and_then(|s| {
                if s.phone_connected { s.phone_addr } else { None }
            });
            if let Some(addr) = addr {
                if outstanding.map_or(true, |(_, sent)| sent.elapsed() > ECHO_INTERVAL) {
                    next_nonce = next_nonce.wrapping_add(1);
                    let mut datagram = [0u8; 9];
                    datagram[0] = ECHO_REQ_TAG;
                    datagram[1..9].copy_from_slice(&next_nonce.to_le_bytes());
                    if sock.send_to(&datagram, addr).is_ok() {
                        crate::net_monitor::ECHO_SENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        outstanding = Some((next_nonce, Instant::now()));
                    }
                }
            }
        }
        if !silence_hinted && last_seen.is_none() && started.elapsed() > Duration::from_secs(10) {
            silence_hinted = true;
            if let Ok(mut s) = state.lock() {
                let fw = if cfg!(windows) { "Windows firewall" } else { "firewall (ufw/firewalld/nftables)" };
                s.push_log(format!(
                    "telemetry bound but silent after 10s — check {fw} inbound UDP 42070/42071/42072/42077 and the phone's Wi-Fi"
                ));
            }
        }
        mark_phone_gone_if_stale(&state, last_seen);
    }
}

const ECHO_REQ_TAG: u8 = 0x21;
const ECHO_INTERVAL: Duration = Duration::from_secs(2);
/// Folds one parsed packet into shared state. Hello/gyro/rotation adopt the
/// sender IP (the phone roams DHCP); hand/net-stats from a non-connected IP
/// are ignored so a second phone on the LAN cannot inject input. Gyro samples
/// feed the diagnostics FPS meter; rotation samples are debug-logged here
/// (the actual forward to the driver happens unparsed in telemetry_loop).
fn apply_packet(state: &SharedState, packet: TelemetryPacket, src: SocketAddr) {
    let mut debug_msg: Option<String> = None;
    if let Ok(mut s) = state.lock() {
        match packet {
            TelemetryPacket::Hello(version) => {
                let new_ip = src.ip().to_string();
                if s.phone_ip != new_ip {
                    s.phone_ip = new_ip;
                    s.push_log(format!("phone hello from {src}"));
                } else if !s.phone_connected {
                    s.push_log(format!("phone hello from {src}"));
                }
                if !version.is_empty() && s.phone_version != version {
                    s.phone_version = version.clone();
                    s.push_log(format!("phone version {version}"));
                }
                s.phone_connected = true;
                // The telemetry socket is the phone's control channel target
                // (echo probes, mic control datagrams).
                s.phone_addr = Some(src);
            }
            TelemetryPacket::Ping => {
                s.packets_total += 1;
                s.phone_connected = true;
            }
            TelemetryPacket::Gyro(sample) => {
                let ip = src.ip().to_string();
                if s.phone_ip != ip {
                    s.phone_ip = ip;
                    s.push_log(format!("phone IP updated to {src} (gyro)"));
                }
                s.note_gyro(&sample);
                s.phone_connected = true;
            }
            TelemetryPacket::Hand(frame) => {
                if s.phone_connected && s.phone_ip == src.ip().to_string() {
                    s.note_hand(frame.hands);
                } else {
                    debug_msg = Some(format!(
                        "[phone] ignored hand frame from {src} (not the connected phone)"
                    ));
                }
            }
            TelemetryPacket::Rotation(sample) => {
                let ip = src.ip().to_string();
                if s.phone_ip != ip {
                    s.phone_ip = ip;
                    s.push_log(format!("phone IP updated to {src} (rotation)"));
                }
                s.phone_connected = true;
                s.note_rotation(sample.quat);
                // Rotation arrives at ~50-100Hz. Logging every sample evicts
                // the whole ring log within seconds, so sample it: the live
                // values are already on /status and in the phone telemetry.
                if s.log_rotation_tick() {
                    debug_msg = Some(format!(
                        "[phone] rotation quat=({:.4},{:.4},{:.4},{:.4}) ts={}",
                        sample.quat[0], sample.quat[1], sample.quat[2], sample.quat[3],
                        sample.timestamp_ms
                    ));
                }
            }
            TelemetryPacket::NetStats(stats) => {
                if s.phone_connected && s.phone_ip == src.ip().to_string() {
                    s.note_net_stats(&stats);
                } else {
                    debug_msg = Some(format!(
                        "[phone] ignored net-stats from {src} (not the connected phone)"
                    ));
                }
            }
            TelemetryPacket::MicStatus(status) => {
                if s.phone_connected && s.phone_ip == src.ip().to_string() {
                    s.note_mic_status(status.state, status.aec, status.ns, status.agc, "");
                } else {
                    debug_msg = Some(format!(
                        "[phone] ignored mic status from {src} (not the connected phone)"
                    ));
                }
            }
            TelemetryPacket::AudioStats(stats) => {
                if s.phone_connected && s.phone_ip == src.ip().to_string() {
                    s.note_phone_audio(crate::net_monitor::PhoneAudioTotals {
                        lost: u64::from(stats.lost),
                        concealed: u64::from(stats.concealed),
                        late_resets: u64::from(stats.late_resets),
                    });
                } else {
                    debug_msg = Some(format!(
                        "[phone] ignored audio stats from {src} (not the connected phone)"
                    ));
                }
            }
            TelemetryPacket::Pad(message) => {
                if s.phone_connected && s.phone_ip == src.ip().to_string() {
                    apply_pad_telemetry(&mut s, message);
                } else {
                    debug_msg = Some(format!(
                        "[phone] ignored gamepad data from {src} (not the connected phone)"
                    ));
                }
            }
            // Matched against the outstanding probe in telemetry_loop.
            TelemetryPacket::EchoResp(_) => {}
            TelemetryPacket::Unknown => {}
        }
        s.recompute_fps();
    }
    if let Some(m) = debug_msg {
        crate::debug_log!(state, "{m}");
    }
}
/// Feeds a phone gamepad message into the shared pad engine.
///
/// A descriptor registers the device (identity and capabilities) and a frame is
/// a sample. Both paths end in `PadEngine`, which is the same object the PC
/// source drives, so a pad on the phone and a pad on this machine are
/// indistinguishable downstream.
fn apply_pad_telemetry(s: &mut crate::app::AppState, message: crate::net::telemetry::PadTelemetry) {
    match message {
        crate::net::telemetry::PadTelemetry::Descriptor(descriptor) => {
            let now = std::time::Instant::now();
            let cleared = s.pad_engine.device_connected(
                &descriptor.name,
                descriptor.vendor,
                descriptor.product,
                descriptor.family(),
                descriptor.connection(),
                crate::gamepad::schema::PadSource::Phone,
                descriptor.caps,
                descriptor.device_id,
                now,
            );
            if !cleared.is_empty() {
                s.push_log(format!(
                    "phone gamepad: {} binding(s) dropped, this pad lacks those inputs",
                    cleared.len()
                ));
                s.pad_cleared_rows = cleared;
            }
        }
        crate::net::telemetry::PadTelemetry::Frame(frame) => {
            // A frame from an unknown device still needs a registry entry, or
            // its samples would be ignored until the descriptor arrives. The
            // descriptor is authoritative when it comes; this is the fallback
            // for a phone that sends frames first.
            if !s
                .pad_engine
                .registry()
                .entries()
                .iter()
                .any(|e| {
                    e.identity.source == crate::gamepad::schema::PadSource::Phone
                        && e.device_id == frame.device_id
                })
            {
                s.pad_engine.device_connected(
                    "Phone controller",
                    0,
                    0,
                    crate::gamepad::device::PadFamily::Generic,
                    if frame.bluetooth {
                        crate::gamepad::device::PadConnection::PhoneBluetooth
                    } else {
                        crate::gamepad::device::PadConnection::PhoneUsb
                    },
                    crate::gamepad::schema::PadSource::Phone,
                    crate::gamepad::device::PadCaps::default(),
                    frame.device_id,
                    std::time::Instant::now(),
                );
            }
            if !frame.connected {
                s.pad_engine
                    .device_disconnected(crate::gamepad::schema::PadSource::Phone, frame.device_id);
            }
            let state = frame.to_state();
            let now = std::time::Instant::now();
            // This handler runs on the telemetry thread and must not block it on
            // a UDP send. The engine keeps the sample; the pad runtime's tick
            // ships it from its own socket, either as the keepalive or when the
            // sample's age exceeds one poll interval.
            let _ = s.pad_engine.on_state(state, now);
        }
    }
}

/// Clears the phone-connected pill when nothing decodable arrived within
/// PHONE_TIMEOUT. Logs the transition once; Unknown datagrams never count as
/// activity so noise cannot hold the connection open.
fn mark_phone_gone_if_stale(state: &SharedState, last_seen: Option<Instant>) {
    let stale = last_seen
        .map(|t| t.elapsed() > PHONE_TIMEOUT)
        .unwrap_or(true);
    if stale {
        if let Ok(mut s) = state.lock() {
            if s.phone_connected {
                s.push_log("phone timed out".into());
                // Only a live session losing its phone is worth a popup; an
                // idle bridge with no stream just shows the status pill.
                if s.driver_connected {
                    s.alert(crate::alerts::AlertKind::ConnectionLost, String::new());
                }
            }
            s.phone_connected = false;
        }
    }
}
/// Forwards one raw gyro/rotation datagram to the driver (UDP 42074) without
/// parsing it. Best-effort: a dropped forward is superseded by the next phone
/// sample within milliseconds, so failures only log to stderr.
fn relay_raw_to_driver(raw: &[u8]) {
    if let Err(e) = sensor_sock().send_to(raw, format!("127.0.0.1:{SENSOR_PORT}")) {
        eprintln!("[sensor-fwd] send_to 42074 failed: {e}");
    }
}

/// Bridge -> phone control datagram (magic `CBMC` + 1 byte desired state)
/// sent to the phone's telemetry socket. This is a request, not an order:
/// the phone decides whether its RECORD_AUDIO permission dialog may appear
/// (foreground only) and reports its real state back on tag 0x14.
pub const MIC_CONTROL_MAGIC: &[u8; 4] = b"CBMC";

/// Sends the current bridge-side microphone preference to the phone.
/// No-op when the phone address is unknown (never connected) — the control
/// is re-asserted on the next hello instead.
pub fn send_mic_control(state: &SharedState, enabled: bool) {
    let addr = state.lock().ok().and_then(|s| s.phone_addr);
    let Some(addr) = addr else { return };
    send_mic_datagram(addr, enabled, state);
}

/// Re-asserts the stored preference (used on phone hello/reconnect).
fn send_mic_control_current(state: &SharedState) {
    let target = state.lock().ok().and_then(|s| Some((s.phone_addr?, s.phone_mic_enabled)));
    if let Some((addr, enabled)) = target {
        send_mic_datagram(addr, enabled, state);
    }
}

fn send_mic_datagram(addr: SocketAddr, enabled: bool, state: &SharedState) {
    let datagram = [MIC_CONTROL_MAGIC.as_slice(), &[u8::from(enabled)]].concat();
    // One ephemeral socket per control send: the phone replies by telemetry,
    // not on this socket, so there is nothing to keep bound.
    match UdpSocket::bind("0.0.0.0:0") {
        Ok(sock) => {
            if sock.send_to(&datagram, addr).is_err() {
                crate::debug_log!(state, "[phone] mic control send to {addr} failed");
            } else {
                crate::debug_log!(state, "[phone] mic control {} -> {addr}", if enabled { "on" } else { "off" });
            }
        }
        Err(_) => {}
    }
}
#[cfg(test)]
mod tests {
    // State-transition tests over apply_packet with a fake phone IP: hello
    // adopts IP/version, gyro feeds the FPS meter, hand/net-stats from
    // strangers are ignored, stalls never auto-push bitrate, and the stale
    // check clears the pill exactly once. Test names read as the spec.
    use super::*;
    use crate::app::AppState;
    use crate::net::telemetry::{GyroSample, HandFrame, RotationSample, TelemetryPacket};
    use std::sync::{Arc, Mutex};
    fn fresh_state() -> SharedState {
        Arc::new(Mutex::new(AppState::default()))
    }
    fn fake_src() -> SocketAddr {
        "192.168.1.100:12345".parse().unwrap()
    }
    #[test]
    fn hello_sets_phone_connected() {
        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        let s = state.lock().unwrap();
        assert!(s.phone_connected);
    }
    #[test]
    fn hello_records_phone_ip() {
        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        let s = state.lock().unwrap();
        assert_eq!(s.phone_ip, "192.168.1.100");
    }
    #[test]
    fn hello_logs_on_first_connect() {
        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        let s = state.lock().unwrap();
        assert!(s.log.iter().any(|l| l.contains("phone hello")));
    }
    #[test]
    fn hello_records_phone_version_and_logs_once() {
        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Hello("542".into()), fake_src());
        assert_eq!(state.lock().unwrap().phone_version, "542");
        assert!(state.lock().unwrap().log.iter().any(|l| l.contains("phone version 542")));
        let count_first = state.lock().unwrap().log.len();
        apply_packet(&state, TelemetryPacket::Hello("542".into()), fake_src());
        assert_eq!(state.lock().unwrap().log.len(), count_first);
        apply_packet(&state, TelemetryPacket::Hello("543".into()), fake_src());
        assert_eq!(state.lock().unwrap().phone_version, "543");
    }
    #[test]
    fn hello_does_not_log_on_repeat() {
        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        let count_first = state.lock().unwrap().log.len();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        let count_second = state.lock().unwrap().log.len();
        assert_eq!(count_first, count_second);
    }
    #[test]
    fn gyro_sets_phone_connected() {
        let state = fresh_state();
        let sample = GyroSample::default();
        apply_packet(&state, TelemetryPacket::Gyro(sample), fake_src());
        let s = state.lock().unwrap();
        assert!(s.phone_connected);
    }
        #[test]
    fn rotation_caches_head_quat_for_hand_pipeline() {
        let state = fresh_state();
        assert_eq!(state.lock().unwrap().head_quat, [1.0, 0.0, 0.0, 0.0]);
        let sample = RotationSample {
            timestamp_ms: 7,
            quat: [0.5, 0.5, 0.5, 0.5],
        };
        apply_packet(&state, TelemetryPacket::Rotation(sample), fake_src());
        assert_eq!(state.lock().unwrap().head_quat, [0.5, 0.5, 0.5, 0.5]);
    }
    #[test]
    fn gyro_increments_packets_total() {
        let state = fresh_state();
        let sample = GyroSample::default();
        apply_packet(&state, TelemetryPacket::Gyro(sample), fake_src());
        apply_packet(&state, TelemetryPacket::Gyro(sample), fake_src());
        let s = state.lock().unwrap();
        assert_eq!(s.packets_total, 2);
    }
    #[test]
    fn hand_hint_marks_the_phone_connected_without_setting_hand_count() {
        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        let frame = HandFrame {
            timestamp_ms: 100,
            hands: 2,
            landmarks_per_hand: 21,
            confidence: 0.9,
        };
        apply_packet(&state, TelemetryPacket::Hand(frame), fake_src());
        let s = state.lock().unwrap();
        assert!(s.phone_connected);
        assert_eq!(s.hands_detected, 0);
    }
    #[test]
    fn hand_from_unknown_phone_is_ignored() {
        let state = fresh_state();
        let frame = HandFrame {
            timestamp_ms: 100,
            hands: 2,
            landmarks_per_hand: 21,
            confidence: 0.9,
        };
        apply_packet(&state, TelemetryPacket::Hand(frame), fake_src());
        let s = state.lock().unwrap();
        assert!(!s.phone_connected);
        assert_eq!(s.hands_detected, 0);
    }
    #[test]
    fn hand_from_roamed_ip_is_ignored_until_hello() {
        use std::net::SocketAddr;
        let state = fresh_state();
        let home: SocketAddr = fake_src();
        let rogue: SocketAddr = "192.168.1.200:9999".parse().unwrap();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), home);
        let frame = HandFrame {
            timestamp_ms: 100,
            hands: 2,
            landmarks_per_hand: 21,
            confidence: 0.9,
        };
        apply_packet(&state, TelemetryPacket::Hand(frame), rogue);
        let s = state.lock().unwrap();
        assert_eq!(s.phone_ip, "192.168.1.100");
        assert_eq!(s.hands_detected, 0);
    }
    #[test]
    fn ping_never_moves_phone_ip() {
        use std::net::SocketAddr;
        let state = fresh_state();
        let home: SocketAddr = fake_src();
        let rogue: SocketAddr = "192.168.1.200:9999".parse().unwrap();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), home);
        apply_packet(&state, TelemetryPacket::Ping, rogue);
        let s = state.lock().unwrap();
        assert!(s.phone_connected);
        assert_eq!(s.phone_ip, "192.168.1.100");
    }
    #[test]
    fn ping_sets_phone_connected() {
        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Ping, fake_src());
        let s = state.lock().unwrap();
        assert!(s.phone_connected);
        assert_eq!(s.packets_total, 1);
    }
    #[test]
    fn unknown_packet_does_not_set_phone_connected() {        let state = fresh_state();
        apply_packet(&state, TelemetryPacket::Unknown, fake_src());
        let s = state.lock().unwrap();
        assert!(!s.phone_connected);
    }
    #[test]
    fn net_stats_sets_phone_connected_and_records_counters() {
        use crate::net::telemetry::NetStats;
        let state = fresh_state();
        {
            let mut s = state.lock().unwrap();
            s.driver_connected = true;
        }
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        let stats = NetStats {
            timestamp_ms: 1,
            frames_decoded: 120,
            stalls: 0,
            decoded_fps: 60.0,
        };
        apply_packet(&state, TelemetryPacket::NetStats(stats), fake_src());
        let s = state.lock().unwrap();
        assert!(s.phone_connected);
        assert_eq!(s.net_frames_decoded, 120);
        assert_eq!(s.net_decoded_fps, 60.0);
    }
    #[test]
    fn net_stats_from_unknown_phone_is_ignored() {
        use crate::net::telemetry::NetStats;
        let state = fresh_state();
        let stats = NetStats {
            timestamp_ms: 1,
            frames_decoded: 120,
            stalls: 0,
            decoded_fps: 60.0,
        };
        apply_packet(&state, TelemetryPacket::NetStats(stats), fake_src());
        let s = state.lock().unwrap();
        assert!(!s.phone_connected);
        assert_eq!(s.net_frames_decoded, 0);
    }
    #[test]
    fn net_stats_stall_never_pushes_by_itself() {
        use crate::net::telemetry::NetStats;
        let state = fresh_state();
        {
            let mut s = state.lock().unwrap();
            s.driver_connected = true;
            assert_eq!(s.applied_bitrate_mbps, 20);
        }
        let stats = NetStats {
            timestamp_ms: 1,
            frames_decoded: 10,
            stalls: 2,
            decoded_fps: 5.0,
        };
        apply_packet(&state, TelemetryPacket::Hello("1".into()), fake_src());
        apply_packet(&state, TelemetryPacket::NetStats(stats), fake_src());
        let s = state.lock().unwrap();
        assert_eq!(s.net_stalls, 2);
        assert_eq!(s.applied_bitrate_mbps, 20);
    }
    #[test]
    fn stale_phone_clears_connected_flag() {
        let state = fresh_state();
        {
            let mut s = state.lock().unwrap();
            s.phone_connected = true;
        }
        let stale_time = Some(Instant::now() - Duration::from_secs(10));
        mark_phone_gone_if_stale(&state, stale_time);
        let s = state.lock().unwrap();
        assert!(!s.phone_connected);
    }
    #[test]
    fn fresh_phone_keeps_connected_flag() {
        let state = fresh_state();
        {
            let mut s = state.lock().unwrap();
            s.phone_connected = true;
        }
        let fresh_time = Some(Instant::now());
        mark_phone_gone_if_stale(&state, fresh_time);
        let s = state.lock().unwrap();
        assert!(s.phone_connected);
    }
    #[test]
    fn never_received_hello_marks_phone_gone() {
        let state = fresh_state();
        mark_phone_gone_if_stale(&state, None);
        let s = state.lock().unwrap();
        assert!(!s.phone_connected);
    }
    #[test]
    fn stale_phone_timeout_logs_once() {
        let state = fresh_state();
        {
            let mut s = state.lock().unwrap();
            s.phone_connected = true;
        }
        let stale_time = Some(Instant::now() - Duration::from_secs(10));
        mark_phone_gone_if_stale(&state, stale_time);
        let log_count_first = state.lock().unwrap().log.len();
        mark_phone_gone_if_stale(&state, stale_time);
        let log_count_second = state.lock().unwrap().log.len();
        assert_eq!(log_count_first, log_count_second);
    }
    #[test]
    fn phone_lifecycle_connect_timeout_reconnect() {
        let state = fresh_state();
        let src = fake_src();
        apply_packet(&state, TelemetryPacket::Hello("1".into()), src);
        assert!(state.lock().unwrap().phone_connected);
        let stale = Some(Instant::now() - Duration::from_secs(5));
        mark_phone_gone_if_stale(&state, stale);
        assert!(!state.lock().unwrap().phone_connected);
        apply_packet(&state, TelemetryPacket::Hello("1".into()), src);
        assert!(state.lock().unwrap().phone_connected);
    }
}