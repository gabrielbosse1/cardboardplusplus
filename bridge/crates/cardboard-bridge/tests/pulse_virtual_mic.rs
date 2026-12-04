//! Exercises a real audio server, not a mocked source. CI runs this file
//! twice: against a private PulseAudio daemon and against PipeWire with
//! pipewire-pulse and WirePlumber, each with a separate default source that
//! stands in for the user's own microphone.
#![cfg(target_os = "linux")]
use cardboard_bridge::audio::linux_virtual_mic::{self, LinuxVirtualMic};
use cardboard_bridge::audio::virtual_mic::{self, Availability, VirtualMicBackend, WriteOutcome};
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
        assert!(mic.write_frame(&[0; 3840]).is_err());

        // parec opens the OS recording endpoint an ordinary application uses.
        // A bounded timeout prevents a broken daemon from hanging the suite.
        let reader = Command::new("timeout").args(["4s", "parec", "--raw", "--format=s16le", "--rate=48000", "--channels=1", "--device", &name])
            .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("start recording application");
        std::thread::sleep(Duration::from_millis(300));
        let mut frame = vec![0u8; 1920];
        for sample in frame.chunks_exact_mut(2) { sample.copy_from_slice(&[0x34, 0x12]); }
        let mut accepted = 0;
        for _ in 0..100 {
            if mic.write_frame(&frame).expect("write virtual microphone") == WriteOutcome::Accepted { accepted += 1; }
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
        if mic.write_frame(&pcm).unwrap() == WriteOutcome::Accepted { accepted += 1; }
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

/// The server under test is the one CI meant to start: a PipeWire run that
/// silently fell back to PulseAudio (or the reverse) would prove nothing.
#[test]
fn detects_the_expected_audio_server() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    let Availability::Ready(server) = virtual_mic::detect() else { panic!("no audio server detected") };
    println!("audio server: {server}");
    if let Ok(expected) = std::env::var("CBPP_EXPECT_SERVER") {
        assert!(server.contains(&expected), "server {server:?} is not {expected:?}");
    }
}

/// Device pickers show the human-readable description, and opening through
/// the platform-neutral entry point yields the same backend.
#[test]
fn source_carries_the_product_description() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    let mic = virtual_mic::open().expect("open platform backend");
    assert_eq!(mic.backend(), "module-pipe-source");
    assert_eq!(mic.format(), virtual_mic::PcmFormat::PHONE_MIC);
    let listing = pactl(&["list", "sources"]);
    assert!(listing.contains(linux_virtual_mic::DEVICE_DESCRIPTION),
        "description missing from source list");
    drop(mic);
    assert!(!pactl(&["list", "sources"]).contains(linux_virtual_mic::DEVICE_DESCRIPTION), "source leaked");
}

/// A bridge that crashed (SIGKILL, power loss of the process) leaves its
/// module loaded. The next bridge must remove it instead of accumulating
/// dead "Cardboard++ Phone Microphone" entries.
#[test]
fn stale_source_from_a_dead_bridge_is_reaped() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    let mut child = Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait().unwrap();
    let stale = format!("cbpp_mic_{dead_pid}_0");
    let dir = std::path::PathBuf::from("/tmp").join(&stale);
    std::fs::create_dir_all(&dir).unwrap();
    let file_arg = format!("file={}", dir.join("audio").display());
    pactl(&["load-module", "module-pipe-source", &format!("source_name={stale}"), &file_arg,
        "format=s16le", "rate=48000", "channels=1"]);
    assert!(pactl(&["list", "short", "sources"]).contains(&stale));
    let mic = LinuxVirtualMic::create().expect("create after crash");
    assert!(!pactl(&["list", "short", "sources"]).contains(&stale), "stale source survived");
    assert!(!dir.exists(), "stale FIFO directory survived");
    drop(mic);
}

/// Removing the device underneath the bridge (server restart, user unloading
/// the module) is detected so the receiver can rebuild the source.
#[test]
fn external_removal_is_detected() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    let mut mic = LinuxVirtualMic::create().expect("create virtual source");
    mic.check_alive().expect("fresh source is alive");
    let name = mic.source_name().to_string();
    let modules = pactl(&["list", "short", "modules"]);
    let id = modules.lines()
        .find(|l| l.contains("module-pipe-source") && l.contains(&format!("source_name={name}")))
        .and_then(|l| l.split('\t').next())
        .expect("module listed")
        .to_string();
    pactl(&["unload-module", &id]);
    std::thread::sleep(Duration::from_millis(200));
    assert!(mic.check_alive().is_err(), "removal not detected");
    // The read side is gone: writes now fail instead of pretending success.
    let frame = vec![0u8; 1920];
    let failed = (0..20).any(|_| { let r = mic.write_frame(&frame); std::thread::sleep(Duration::from_millis(5)); r.is_err() });
    assert!(failed, "writes kept succeeding after the source was removed");
    drop(mic);
    assert!(!pactl(&["list", "short", "sources"]).contains(&name));
}
