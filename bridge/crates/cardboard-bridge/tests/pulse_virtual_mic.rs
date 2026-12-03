//! Exercises a real PulseAudio server, not a mocked source. CI starts a
//! private daemon with a separate default source before invoking this test.
#![cfg(target_os = "linux")]
use cardboard_bridge::audio::linux_virtual_mic::LinuxVirtualMic;
use std::process::{Command, Stdio};
use std::time::Duration;

fn pactl(args: &[&str]) -> String {
    let result = Command::new("pactl").args(args).output().expect("pactl installed");
    assert!(result.status.success(), "pactl failed: {}", String::from_utf8_lossy(&result.stderr));
    String::from_utf8_lossy(&result.stdout).trim().to_string()
}

#[test]
fn creates_records_and_removes_a_real_source_without_changing_default() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    let default_before = pactl(&["get-default-source"]);
    for _ in 0..2 {
        let mut mic = LinuxVirtualMic::create().expect("create virtual source");
        let name = mic.source_name().to_string();
        assert!(pactl(&["list", "short", "sources"]).contains(&name));
        assert_eq!(pactl(&["get-default-source"]), default_before);
        assert!(mic.write_frame(&[0; 4]).is_err());

        // parec opens the OS recording endpoint an ordinary application uses.
        // A bounded timeout prevents a broken daemon from hanging the suite.
        let reader = Command::new("timeout").args(["4s", "parec", "--raw", "--format=s16le", "--rate=48000", "--channels=1", "--device", &name])
            .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("start recording application");
        std::thread::sleep(Duration::from_millis(300));
        let mut frame = vec![0u8; 1920];
        for sample in frame.chunks_exact_mut(2) { sample.copy_from_slice(&[0x34, 0x12]); }
        let mut accepted = 0;
        for _ in 0..100 {
            if mic.write_frame(&frame).expect("write virtual microphone") { accepted += 1; }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(accepted > 0, "no audio was accepted");
        let output = reader.wait_with_output().expect("recorded output");
        assert!(output.stdout.windows(64).any(|w| w.chunks_exact(2).all(|s| s == [0x34, 0x12])),
            "recording client did not receive the injected PCM ({} bytes)", output.stdout.len());
        drop(mic);
        assert!(!pactl(&["list", "short", "sources"]).contains(&name), "source leaked after shutdown");
        assert_eq!(pactl(&["get-default-source"]), default_before);
    }
}

#[test]
fn opus_udp_roundtrip_reaches_a_recording_application() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    use cardboard_bridge::audio::opus::{Channels, Decoder, Encoder, SAMPLES_PER_FRAME};
    use std::net::UdpSocket;
    let mut mic = LinuxVirtualMic::create().expect("create virtual source");
    let name = mic.source_name().to_string();
    let reader = Command::new("timeout")
        .args(["4s", "parec", "--raw", "--format=s16le", "--rate=48000", "--channels=1", "--device", &name])
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("start recording application");
    std::thread::sleep(Duration::from_millis(300));
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.connect(receiver.local_addr().unwrap()).unwrap();
    let mut encoder = Encoder::new(Channels::Mono, 24_000).unwrap();
    let mut decoder = Decoder::new(Channels::Mono).unwrap();
    let mut encoded = [0u8; 1275];
    let mut accepted = 0;
    for frame_no in 0..100 {
        let samples: Vec<f32> = (0..SAMPLES_PER_FRAME).map(|i| {
            (((frame_no * SAMPLES_PER_FRAME + i) as f32) * 0.0576).sin() * 0.3
        }).collect();
        sender.send(&encoder.encode(&samples).unwrap()).unwrap();
        let n = receiver.recv(&mut encoded).unwrap();
        let decoded = decoder.decode(Some(&encoded[..n])).unwrap();
        let pcm: Vec<u8> = decoded.iter().flat_map(|v| {
            (((*v).clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16).to_le_bytes()
        }).collect();
        if mic.write_frame(&pcm).unwrap() { accepted += 1; }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(accepted > 0);
    let out = reader.wait_with_output().unwrap();
    let strong_samples = out.stdout.chunks_exact(2)
        .filter(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 1000).count();
    assert!(strong_samples > 100, "recording did not receive decoded Opus audio");
    drop(mic);
    assert!(!pactl(&["list", "short", "sources"]).contains(&name));
}
