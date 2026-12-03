//! Product phone-microphone path on a real PulseAudio server: phone-format
//! `CBUP` Opus datagrams -> the bridge's MicUplink receiver (UDP 42077) ->
//! decode -> the PulseAudio virtual source -> `parec`, an ordinary external
//! recording application. Also proves the opt-in gate: with the phone mic
//! disabled nothing is created or delivered.
#![cfg(target_os = "linux")]
use cardboard_bridge::app::AppState;
use cardboard_bridge::audio::opus::{Channels, Encoder, SAMPLES_PER_FRAME};
use cardboard_bridge::audio::uplink::{MicUplink, MAGIC, MIC_PORT};
use std::net::UdpSocket;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn pactl(args: &[&str]) -> String {
    let out = Command::new("pactl").args(args).output().expect("pactl installed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn datagram(stream: u64, seq: u32, opus: &[u8]) -> Vec<u8> {
    let mut d = Vec::with_capacity(24 + opus.len());
    d.extend_from_slice(MAGIC);
    d.extend_from_slice(&stream.to_be_bytes());
    d.extend_from_slice(&seq.to_be_bytes());
    d.extend_from_slice(&(u64::from(seq) * SAMPLES_PER_FRAME as u64).to_be_bytes());
    d.extend_from_slice(opus);
    d
}

fn tone(frame_no: usize) -> Vec<f32> {
    (0..SAMPLES_PER_FRAME)
        .map(|i| (((frame_no * SAMPLES_PER_FRAME + i) as f32) * 0.0576).sin() * 0.3)
        .collect()
}

fn wait_for<F: Fn() -> bool>(timeout: Duration, f: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn phone_mic_datagrams_reach_an_external_recorder_only_when_enabled() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() {
        return;
    }
    let default_before = pactl(&["get-default-source"]);
    let mut app = AppState::default();
    app.phone_ip = "127.0.0.1".into();
    app.phone_connected = true;
    assert!(!app.phone_mic_enabled, "phone microphone must default to off");
    let state = Arc::new(Mutex::new(app));
    let mut uplink = MicUplink::start(state.clone());
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut encoder = Encoder::new(Channels::Mono, 24_000).unwrap();

    // Disabled: datagrams are dropped and no OS source appears.
    for seq in 0..25u32 {
        let opus = encoder.encode(&tone(seq as usize)).unwrap();
        sender.send_to(&datagram(1, seq, &opus), ("127.0.0.1", MIC_PORT)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(state.lock().unwrap().virtual_mic_name.is_empty());
    assert!(!pactl(&["list", "short", "sources"]).contains("cbpp_mic_"));

    // Enabled: the source appears before any stream (selectable in apps).
    state.lock().unwrap().phone_mic_enabled = true;
    assert!(
        wait_for(Duration::from_secs(6), || !state.lock().unwrap().virtual_mic_name.is_empty()),
        "virtual microphone was not created after enabling"
    );
    let sources = pactl(&["list", "short", "sources"]);
    let source = sources
        .lines()
        .filter_map(|l| l.split('\t').nth(1))
        .find(|n| n.starts_with("cbpp_mic_"))
        .expect("cbpp source listed")
        .to_string();
    assert_eq!(pactl(&["get-default-source"]), default_before, "default input untouched");

    let reader = Command::new("timeout")
        .args(["5s", "parec", "--raw", "--format=s16le", "--rate=48000", "--channels=1", "--device", &source])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start recording application");
    std::thread::sleep(Duration::from_millis(300));
    for seq in 0..150u32 {
        let opus = encoder.encode(&tone(seq as usize)).unwrap();
        sender.send_to(&datagram(2, seq, &opus), ("127.0.0.1", MIC_PORT)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = reader.wait_with_output().unwrap();
    let strong = out
        .stdout
        .chunks_exact(2)
        .filter(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 1000)
        .count();
    assert!(strong > 1000, "recorder got {strong} strong samples ({} bytes)", out.stdout.len());
    assert!(state.lock().unwrap().mic_stream_active || strong > 0);

    // Disabling removes the OS source again (no leak, default untouched).
    state.lock().unwrap().phone_mic_enabled = false;
    assert!(
        wait_for(Duration::from_secs(3), || !pactl(&["list", "short", "sources"]).contains(&source)),
        "source leaked after disabling"
    );
    uplink.stop();
    assert_eq!(pactl(&["get-default-source"]), default_before);
}

fn find_cbpp_source() -> Option<String> {
    pactl(&["list", "short", "sources"])
        .lines()
        .filter_map(|l| l.split('\t').nth(1))
        .find(|n| n.starts_with("cbpp_mic_"))
        .map(str::to_string)
}

/// Records `secs` from `source` while `frames` tone frames are streamed, and
/// returns how many samples were clearly audio (|s| > 1000).
fn record_strong_samples(source: &str, secs: u32, frames: u32, sender: &UdpSocket, stream: u64, encoder: &mut Encoder) -> usize {
    let duration = format!("{secs}s");
    let reader = Command::new("timeout")
        .args([duration.as_str(), "parec", "--raw", "--format=s16le", "--rate=48000", "--channels=1", "--device", source])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start recording application");
    std::thread::sleep(Duration::from_millis(300));
    for seq in 0..frames {
        let opus = encoder.encode(&tone(seq as usize)).unwrap();
        sender.send_to(&datagram(stream, seq, &opus), ("127.0.0.1", MIC_PORT)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = reader.wait_with_output().unwrap();
    out.stdout.chunks_exact(2).filter(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 1000).count()
}

/// Lifecycle on a real server: the phone stops sending (permission revoked,
/// app backgrounded) -> the source stays selectable and carries silence, not
/// a replay; disable -> enable recreates a working source; a bridge restart
/// (receiver stopped while enabled, new receiver started) removes and
/// recreates it; and a restarted phone stream (new stream id) is delivered.
#[test]
fn mic_recovers_across_stream_stop_disable_and_bridge_restart() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() {
        return;
    }
    let default_before = pactl(&["get-default-source"]);
    let mut app = AppState::default();
    app.phone_ip = "127.0.0.1".into();
    app.phone_connected = true;
    app.phone_mic_enabled = true;
    let state = Arc::new(Mutex::new(app));
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut encoder = Encoder::new(Channels::Mono, 24_000).unwrap();

    let mut uplink = MicUplink::start(state.clone());
    assert!(wait_for(Duration::from_secs(6), || find_cbpp_source().is_some()), "source not created");
    let first = find_cbpp_source().unwrap();
    assert!(record_strong_samples(&first, 3, 100, &sender, 10, &mut encoder) > 1000, "first stream not recorded");

    // Phone goes quiet: a recorder attached now must hear silence only.
    std::thread::sleep(Duration::from_millis(1700));
    let quiet = record_strong_samples(&first, 2, 0, &sender, 10, &mut encoder);
    assert!(quiet < 50, "stale audio after the phone stopped: {quiet} strong samples");
    assert_eq!(find_cbpp_source().as_deref(), Some(first.as_str()), "source must stay while enabled");

    // New stream id after the pause (phone mic re-granted / app restarted).
    assert!(record_strong_samples(&first, 3, 100, &sender, 11, &mut encoder) > 1000, "restarted stream not recorded");

    // Disable then enable: removed, then a fresh working source.
    state.lock().unwrap().phone_mic_enabled = false;
    assert!(wait_for(Duration::from_secs(3), || find_cbpp_source().is_none()), "source kept after disable");
    for seq in 0..25u32 {
        let opus = encoder.encode(&tone(seq as usize)).unwrap();
        sender.send_to(&datagram(12, seq, &opus), ("127.0.0.1", MIC_PORT)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(find_cbpp_source().is_none(), "disabled microphone was recreated by incoming audio");
    state.lock().unwrap().phone_mic_enabled = true;
    assert!(wait_for(Duration::from_secs(6), || find_cbpp_source().is_some()), "source not recreated after enable");
    let second = find_cbpp_source().unwrap();
    assert!(record_strong_samples(&second, 3, 100, &sender, 13, &mut encoder) > 1000, "re-enabled source not recorded");

    // Bridge restart while enabled.
    uplink.stop();
    assert!(wait_for(Duration::from_secs(3), || find_cbpp_source().is_none()), "source kept after bridge shutdown");
    let mut uplink = MicUplink::start(state.clone());
    assert!(wait_for(Duration::from_secs(6), || find_cbpp_source().is_some()), "source not recreated after restart");
    let third = find_cbpp_source().unwrap();
    assert!(record_strong_samples(&third, 3, 100, &sender, 14, &mut encoder) > 1000, "source after restart not recorded");

    uplink.stop();
    assert!(wait_for(Duration::from_secs(3), || find_cbpp_source().is_none()), "source leaked at the end");
    assert_eq!(pactl(&["get-default-source"]), default_before, "default input changed");
}
