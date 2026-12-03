//! Exercise the product downlink capture and packet sender on a real null sink.
#![cfg(target_os = "linux")]
use cardboard_bridge::{app::AppState, audio::{downlink::{AudioDownlink, AUDIO_PORT}, opus::{Channels, Decoder}}};
use std::{io::Write, net::UdpSocket, process::{Command, Stdio}, sync::{Arc, Mutex}, time::{Duration, Instant}};

#[test]
fn real_sink_monitor_is_encoded_and_sent_to_the_phone_port() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    let socket = UdpSocket::bind(("127.0.0.1", AUDIO_PORT)).unwrap();
    socket.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let mut app = AppState::default();
    app.phone_ip = "127.0.0.1".into(); app.phone_connected = true;
    let state = Arc::new(Mutex::new(app));
    let mut downlink = AudioDownlink::start(state);
    let mut playback = Command::new("pacat").args(["--playback", "--raw", "--format=s16le", "--rate=48000", "--channels=2", "--latency-msec=40"])
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = playback.stdin.take().unwrap();
    let feeder = std::thread::spawn(move || {
        for n in 0..200 {
            let mut frame = Vec::with_capacity(3840);
            for i in 0..960 {
                let v = (((n * 960 + i) as f32 * 0.0576).sin() * 10000.0) as i16;
                frame.extend_from_slice(&v.to_le_bytes()); frame.extend_from_slice(&v.to_le_bytes());
            }
            if stdin.write_all(&frame).is_err() { break; }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut decoder = Decoder::new(Channels::Stereo).unwrap();
    let mut packet = [0u8; 1300]; let mut found = false;
    while Instant::now() < deadline {
        if let Ok((n, _)) = socket.recv_from(&mut packet) {
            assert!(n > 24 && n <= 1299 && &packet[..4] == b"CBA1");
            if let Ok(samples) = decoder.decode(Some(&packet[24..n])) {
                if samples.iter().any(|v| v.abs() > 0.02) { found = true; break; }
            }
        }
    }
    downlink.stop();
    let _ = playback.kill(); let _ = playback.wait(); let _ = feeder.join();
    assert!(found, "no audible samples captured from the default sink and decoded from UDP");
}
