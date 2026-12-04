//! CI harness: drive the *product* downlink from a PulseAudio null sink into
//! the Android emulator's UDP port forwarding. Not part of the default suite.
#![cfg(target_os = "linux")]
use cardboard_bridge::{app::AppState, audio::downlink::AudioDownlink};
use std::{io::Write, process::{Command, Stdio}, sync::{Arc, Mutex}, time::Duration};

#[test]
#[ignore = "requires a private PulseAudio daemon and Android UDP port forwarding"]
fn play_tone_into_product_downlink() {
    let mut app = AppState::default();
    app.phone_ip = "127.0.0.1".into(); app.phone_connected = true;
    let mut audio = AudioDownlink::start(Arc::new(Mutex::new(app)));
    let mut player = Command::new("pacat").args(["--playback", "--raw", "--format=s16le", "--rate=48000", "--channels=2", "--latency-msec=40"])
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut input = player.stdin.take().unwrap();
    // The device paces pacat; keep producing while instrumentation starts.
    for n in 0..3000 {
        let mut frame = Vec::with_capacity(3840);
        for i in 0..960 {
            let v = (((n * 960 + i) as f32 * 0.0576).sin() * 10000.0) as i16;
            frame.extend_from_slice(&v.to_le_bytes()); frame.extend_from_slice(&v.to_le_bytes());
        }
        if input.write_all(&frame).is_err() { break; }
        std::thread::sleep(Duration::from_millis(20));
    }
    audio.stop();
    let _ = player.kill(); let _ = player.wait();
}
