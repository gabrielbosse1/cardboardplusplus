//! Windows phone microphone on a real VB-CABLE installation.
//!
//! Every test here needs VB-Audio's VB-CABLE driver installed (or, for the
//! "absent" test, verifiably not installed) plus ffmpeg as the independent
//! recording application, so they are `#[ignore]`d in the default suite and
//! run explicitly, one scenario per step, by the `windows-vbcable` CI job
//! (which installs the pinned VB-Audio package, flips endpoint states, and
//! restarts the audio service between steps). A test that runs without its
//! precondition fails instead of passing vacuously.
//!
//! The definitive check is end to end: deterministic audio is Opus-encoded
//! as the phone would, sent as `CBUP` datagrams to the bridge's real
//! receiver (`MicUplink`), decoded and played by the real backend into
//! "CABLE Input", recorded from "CABLE Output" by ffmpeg (DirectShow, a
//! separate process that knows nothing about Cardboard++), and compared
//! against the expected decoder output segment by segment.
#![cfg(windows)]
use cardboard_bridge::app::{AppState, SharedState};
use cardboard_bridge::audio::opus::{Channels, Decoder, Encoder, SAMPLES_PER_FRAME};
use cardboard_bridge::audio::uplink::{MicUplink, MAGIC, MIC_PORT};
use cardboard_bridge::audio::vbcable::{self, EndpointState};
use cardboard_bridge::audio::virtual_mic::{self, Availability, VirtualMicBackend, WriteOutcome};
use cardboard_bridge::audio::windows_vbcable::{self, VbCable};
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RATE: usize = 48_000;

// ---------------------------------------------------------------- helpers

fn require_expectation(expected: &str) {
    let got = std::env::var("CBPP_VBCABLE_EXPECT").unwrap_or_default();
    assert_eq!(
        got, expected,
        "scenario precondition: run with CBPP_VBCABLE_EXPECT={expected} (set by the windows-vbcable CI job)"
    );
}

fn wait_for<F: FnMut() -> bool>(timeout: Duration, mut f: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn powershell(script: &str) -> String {
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .output()
        .expect("powershell");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "powershell failed: {script}\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// Disables or enables one audio endpoint the way the Sound control panel
/// does (CI fixture `scripts/ci-audio-policy.ps1`).
fn set_endpoint_enabled(id: &str, enabled: bool) {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/ci-audio-policy.ps1");
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .args(["-Id", id, "-Visible", if enabled { "1" } else { "0" }])
        .output()
        .expect("powershell");
    assert!(
        out.status.success(),
        "ci-audio-policy.ps1 failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    println!("policy: {}", String::from_utf8_lossy(&out.stdout).trim());
}

/// Runs VB-Audio's setup from the pinned package (`-i -h` install, `-u -h`
/// uninstall); returns its exit code.
fn vbcable_setup(arg: &str) -> i32 {
    let setup = std::env::var("CBPP_VBCABLE_SETUP").expect("CBPP_VBCABLE_SETUP (set by scripts/ci-vbcable.ps1)");
    let status = Command::new(&setup).args([arg, "-h"]).status().expect("run VB-CABLE setup");
    println!("setup {arg} -h: {status}");
    status.code().unwrap_or(-1)
}

/// The cable's endpoints as WASAPI lists them right now (diagnostics).
fn cable_report() -> String {
    match windows_vbcable::list_endpoints() {
        Ok(list) => list
            .iter()
            .filter(|e| e.adapter == vbcable::ADAPTER_NAME)
            .map(|e| format!("{:?} {:?} {:?}", e.flow, e.device_desc, e.state))
            .collect::<Vec<_>>()
            .join("; "),
        Err(e) => format!("list_endpoints failed: {e}"),
    }
}

fn mic_state() -> SharedState {
    let mut app = AppState::default();
    app.phone_ip = "127.0.0.1".into();
    app.phone_connected = true;
    app.phone_mic_enabled = true;
    Arc::new(Mutex::new(app))
}

fn sink_name(state: &SharedState) -> String {
    state.lock().unwrap().virtual_mic_name.clone()
}

fn drain_alerts(state: &SharedState) -> Vec<(String, String)> {
    let mut st = state.lock().unwrap();
    let mut out = Vec::new();
    while let Some(ev) = st.alerts.pop() {
        out.push((ev.key.to_string(), ev.detail));
    }
    out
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

/// Deterministic, non-periodic test signal: every 20 ms frame hops to a
/// pseudo-random frequency (300..3400 Hz) and level, with continuous phase,
/// so the cross-correlation against it has a single unambiguous peak.
struct Signal {
    rng: u32,
    phase: f64,
    amp: f32,
}

impl Signal {
    fn new(seed: u32) -> Self {
        Self { rng: seed.wrapping_mul(2_654_435_761).wrapping_add(1), phase: 0.0, amp: 0.3 }
    }

    fn next_rand(&mut self) -> u32 {
        self.rng = self.rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.rng >> 8
    }

    fn frame(&mut self) -> Vec<f32> {
        let freq = 300.0 + f64::from(self.next_rand() % 3100);
        let target = 0.15 + (self.next_rand() % 100) as f32 / 250.0;
        let start = self.amp;
        self.amp = target;
        (0..SAMPLES_PER_FRAME)
            .map(|i| {
                self.phase += 2.0 * std::f64::consts::PI * freq / RATE as f64;
                let a = start + (target - start) * i as f32 / SAMPLES_PER_FRAME as f32;
                (self.phase.sin() as f32) * a
            })
            .collect()
    }
}

/// ffmpeg's DirectShow name for VB-CABLE's recording endpoint, or the
/// whole device listing when it has none.
fn ffmpeg_find_cable_output() -> Result<String, String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .output()
        .expect("ffmpeg on PATH");
    let listing = String::from_utf8_lossy(&out.stderr).to_string();
    listing
        .lines()
        .filter(|l| l.contains("(audio)") && l.contains(vbcable::CAPTURE_PIN))
        .find_map(|l| l.split('"').nth(1).map(str::to_string))
        .ok_or(listing)
}

fn ffmpeg_cable_output() -> String {
    ffmpeg_find_cable_output().unwrap_or_else(|listing| panic!("ffmpeg lists no CABLE Output capture device:\n{listing}"))
}

/// Starts an independent recording of "CABLE Output" (mono, 48 kHz s16le
/// on stdout) for `secs` seconds.
fn start_recorder(secs: f32) -> Child {
    let device = format!("audio={}", ffmpeg_cable_output());
    let duration = format!("{secs:.2}");
    Command::new("ffmpeg")
        .args([
            "-hide_banner", "-nostdin", "-loglevel", "error", "-f", "dshow", "-audio_buffer_size", "20",
            "-i", device.as_str(), "-t", duration.as_str(), "-ac", "1", "-ar", "48000", "-f", "s16le", "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start ffmpeg recorder")
}

fn finish_recorder(child: Child) -> Vec<f32> {
    let out = child.wait_with_output().expect("ffmpeg exit");
    assert!(out.status.success(), "ffmpeg recorder failed: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout.chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0).collect()
}

fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

fn ncc(a: &[f32], b: &[f32]) -> f32 {
    let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        ab += f64::from(*x) * f64::from(*y);
        aa += f64::from(*x) * f64::from(*x);
        bb += f64::from(*y) * f64::from(*y);
    }
    if aa == 0.0 || bb == 0.0 { 0.0 } else { (ab / (aa * bb).sqrt()) as f32 }
}

/// Best offset of `probe` inside `hay[lo..hi]` by normalized correlation.
fn best_offset(hay: &[f32], probe: &[f32], lo: usize, hi: usize) -> (usize, f32) {
    let mut best = (lo, f32::MIN);
    let hi = hi.min(hay.len().saturating_sub(probe.len()));
    for off in lo..=hi {
        let c = ncc(&hay[off..off + probe.len()], probe);
        if c > best.1 {
            best = (off, c);
        }
    }
    best
}

/// Integrity verdict of a recording against the expected signal.
#[derive(Debug)]
struct Verdict {
    start: usize,
    segments: Vec<f32>,
    recorded_rms: f32,
    expected_rms: f32,
}

impl Verdict {
    fn mean(&self) -> f32 {
        self.segments.iter().sum::<f32>() / self.segments.len().max(1) as f32
    }

    fn assert_intact(&self, label: &str, floor: f32) {
        println!(
            "{label}: start {} samples, {} segments, mean correlation {:.4}, min {:.4}, recorded/expected rms {:.3}/{:.3}",
            self.start,
            self.segments.len(),
            self.mean(),
            self.segments.iter().copied().fold(f32::MAX, f32::min),
            self.recorded_rms,
            self.expected_rms
        );
        assert!(self.segments.len() >= 4, "{label}: only {} segments compared", self.segments.len());
        // At most one segment in ten may miss the floor: a scheduling stall
        // longer than the jitter buffer inserts a short silence (counted as
        // an underrun), which breaks the correlation of that one segment.
        // Any change to the waveform itself fails many segments. Short
        // recordings still get one bad segment: `good * 10 >= len * 9`
        // allows zero bad segments below ten segments (7/8 = 87.5% fails),
        // rejecting the single-stall case this comment tolerates.
        let good = self.segments.iter().filter(|&&c| c >= floor).count();
        let allowed_bad = (self.segments.len() / 10).max(1);
        assert!(
            good >= self.segments.len() - allowed_bad,
            "{label}: signal integrity failed: {:?}",
            self.segments
        );
        assert!(self.recorded_rms > self.expected_rms * 0.25, "{label}: recording is nearly silent");
    }
}

/// Locates `expected` inside `recorded` (coarse envelope match, then fine
/// alignment) and correlates it in 250 ms segments, re-aligning each segment
/// within +-50 ms so a jitter-buffer re-prime does not count as corruption
/// while any change of the waveform itself does.
fn compare(recorded: &[f32], expected: &[f32]) -> Verdict {
    const BLOCK: usize = 240;
    let env = |x: &[f32]| x.chunks(BLOCK).map(rms).collect::<Vec<f32>>();
    let (re, ee) = (env(recorded), env(expected));
    assert!(re.len() > ee.len(), "recording ({} samples) shorter than the signal ({})", recorded.len(), expected.len());
    let probe_len = ee.len().min(200);
    let (coarse, _) = best_offset(&re, &ee[..probe_len], 0, re.len() - probe_len);
    let probe = &expected[..RATE / 10];
    let lo = (coarse * BLOCK).saturating_sub(2 * BLOCK);
    let (start, _) = best_offset(recorded, probe, lo, coarse * BLOCK + 2 * BLOCK);
    let seg = RATE / 4;
    let radius = RATE / 20;
    let mut drift = 0isize;
    let mut segments = Vec::new();
    let mut aligned = Vec::new();
    for i in 0..expected.len() / seg {
        let want = &expected[i * seg..(i + 1) * seg];
        let predicted = (start + i * seg) as isize + drift;
        if predicted < 0 || predicted as usize + seg + radius > recorded.len() {
            break;
        }
        let p = predicted as usize;
        let (off, _) = best_offset(recorded, &want[..RATE / 20], p.saturating_sub(radius), p + radius);
        drift = off as isize - (start + i * seg) as isize;
        let got = &recorded[off..off + seg];
        segments.push(ncc(got, want));
        aligned.extend_from_slice(got);
    }
    Verdict { start, segments, recorded_rms: rms(&aligned), expected_rms: rms(expected) }
}

/// Streams `frames` frames of `Signal::new(seed)` to the bridge's receiver
/// as phone datagrams at real-time pace while ffmpeg records CABLE Output,
/// and compares the recording with what the decoder must have produced.
fn stream_through_bridge(sender: &UdpSocket, stream: u64, seed: u32, frames: u32) -> Verdict {
    let mut encoder = Encoder::new(Channels::Mono, 24_000).unwrap();
    let mut reference = Decoder::new(Channels::Mono).unwrap();
    let mut signal = Signal::new(seed);
    let recorder = start_recorder(frames as f32 * 0.02 + 4.0);
    std::thread::sleep(Duration::from_millis(2000));
    let mut expected = Vec::with_capacity(frames as usize * SAMPLES_PER_FRAME);
    let t0 = Instant::now();
    for seq in 0..frames {
        let opus = encoder.encode(&signal.frame()).unwrap();
        expected.extend(reference.decode(Some(&opus)).unwrap());
        let due = t0 + Duration::from_millis(20 * u64::from(seq));
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        sender.send_to(&datagram(stream, seq, &opus), ("127.0.0.1", MIC_PORT)).unwrap();
    }
    // Bridge output is s16: quantize the reference the same way.
    let expected: Vec<f32> =
        expected.iter().map(|v| (v.clamp(-1.0, 1.0) * 32767.0).round() / 32768.0).collect();
    compare(&finish_recorder(recorder), &expected)
}

fn open_uplink_sink(state: &SharedState, what: &str) {
    assert!(
        wait_for(Duration::from_secs(20), || !sink_name(state).is_empty()),
        "{what}: the bridge did not open VB-CABLE; log tail: {:?}",
        state.lock().unwrap().log.iter().rev().take(6).collect::<Vec<_>>()
    );
    let name = sink_name(state);
    assert!(name.contains(vbcable::CAPTURE_PIN), "{what}: unexpected device {name}");
}

fn wait_sink_lost(state: &SharedState, what: &str) {
    let lost = wait_for(Duration::from_secs(20), || sink_name(state).is_empty());
    println!("endpoints after {what}: {}", cable_report());
    assert!(
        lost,
        "{what}: the bridge did not notice; endpoints: {}; log tail: {:?}",
        cable_report(),
        state.lock().unwrap().log.iter().rev().take(6).collect::<Vec<_>>()
    );
}

// ------------------------------------------------------------------ tests

/// VB-CABLE missing: the platform reports it as not installed with the
/// official link, `open` carries the install hint, and with the mic enabled
/// the bridge shows the setup state (URL + popup) and keeps no sink.
#[test]
#[ignore = "needs a Windows host without VB-CABLE (windows-vbcable CI job)"]
fn vbcable_absent_reports_install_hint() {
    require_expectation("absent");
    match windows_vbcable::detect() {
        Availability::NotInstalled(msg) => {
            println!("detect: {msg}");
            assert!(msg.contains(vbcable::DOWNLOAD_URL), "{msg}");
        }
        other => panic!("expected NotInstalled, got {other:?}"),
    }
    let err = virtual_mic::open().err().expect("open must fail without VB-CABLE");
    let hint = virtual_mic::missing_dependency(&err).expect("missing-dependency payload");
    assert_eq!((hint.product, hint.vendor, hint.url), (vbcable::PRODUCT, vbcable::VENDOR, vbcable::DOWNLOAD_URL));

    let state = mic_state();
    let mut uplink = MicUplink::start(state.clone());
    assert!(
        wait_for(Duration::from_secs(8), || state.lock().unwrap().virtual_mic_setup_url == vbcable::DOWNLOAD_URL),
        "setup URL not published"
    );
    let alerts = drain_alerts(&state);
    assert!(alerts.iter().any(|(k, _)| k == "virtual_mic_setup_required"), "no setup popup: {alerts:?}");
    assert!(sink_name(&state).is_empty());
    // Disabling the mic withdraws the hint.
    state.lock().unwrap().phone_mic_enabled = false;
    assert!(wait_for(Duration::from_secs(3), || state.lock().unwrap().virtual_mic_setup_url.is_empty()));
    uplink.stop();
}

/// Discovery by metadata: both halves found, active, from the right
/// adapter; the IDs are logged for the reinstall comparison; opening and
/// closing the backend leaves the default devices untouched.
#[test]
#[ignore = "needs VB-CABLE installed (windows-vbcable CI job)"]
fn vbcable_pair_is_discovered_by_metadata() {
    require_expectation("present");
    for e in windows_vbcable::list_endpoints().unwrap() {
        println!(
            "endpoint {:?} {:?} desc={:?} adapter={:?} name={:?} form={:?} id={}",
            e.flow, e.state, e.device_desc, e.adapter, e.friendly_name, e.form_factor, e.id
        );
    }
    let pair = windows_vbcable::discover().expect("VB-CABLE pair");
    assert_eq!(pair.render.adapter, vbcable::ADAPTER_NAME);
    assert_eq!(pair.capture.adapter, vbcable::ADAPTER_NAME);
    assert_eq!(pair.render.state, EndpointState::Active);
    assert_eq!(pair.capture.state, EndpointState::Active);
    assert!(pair.render.friendly_name.starts_with(vbcable::RENDER_PIN), "{}", pair.render.friendly_name);
    assert!(pair.capture.friendly_name.starts_with(vbcable::CAPTURE_PIN), "{}", pair.capture.friendly_name);
    assert!(matches!(windows_vbcable::detect(), Availability::Ready(ref n) if n == &pair.capture.friendly_name));
    if let Ok(path) = std::env::var("CBPP_VBCABLE_IDS_FILE") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(f, "{} {}", pair.render.id, pair.capture.id).unwrap();
    }

    let defaults = windows_vbcable::default_endpoint_ids().unwrap();
    println!(
        "defaults before: {defaults:?} (Windows made the cable the default playback device: {}, recording device: {})",
        defaults.0.as_deref() == Some(pair.render.id.as_str()),
        defaults.1.as_deref() == Some(pair.capture.id.as_str())
    );
    let mic = VbCable::open().expect("open VB-CABLE");
    assert_eq!(mic.info().render.id, pair.render.id, "renders into the discovered CABLE Input");
    println!("mix format: {} (engine buffer {} frames)", mic.info().mix.describe(), mic.info().buffer_frames);
    std::thread::sleep(Duration::from_millis(500));
    assert!(mic.stats().frames_rendered > 0, "render thread is not pacing the device");
    drop(mic);
    assert_eq!(windows_vbcable::default_endpoint_ids().unwrap(), defaults, "default devices changed");
}

/// The definitive test: phone datagrams -> bridge receiver -> decode ->
/// VB-CABLE -> ffmpeg recording of CABLE Output, compared with the expected
/// signal. Also checks the opt-in gate and the endpoint mix format the CI
/// step configured (sample-rate / channel conversion paths).
#[test]
#[ignore = "needs VB-CABLE and ffmpeg (windows-vbcable CI job)"]
fn phone_mic_reaches_an_independent_recorder() {
    require_expectation("present");
    {
        let mic = VbCable::open().expect("open VB-CABLE");
        let mix = mic.info().mix;
        println!("CABLE Input mix format: {}", mix.describe());
        if let Ok(want) = std::env::var("CBPP_VBCABLE_EXPECT_MIX") {
            let got = format!("{}x{}", mix.sample_rate, mix.channels);
            assert_eq!(got, want, "the CI step did not take effect or the backend misread the mix format");
        }
    }
    let defaults = windows_vbcable::default_endpoint_ids().unwrap();
    let state = mic_state();
    state.lock().unwrap().phone_mic_enabled = false;
    let mut uplink = MicUplink::start(state.clone());
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();

    // Opt-in gate: disabled -> nothing opened, nothing delivered.
    let gated = stream_through_bridge(&sender, 1, 7, 100);
    println!("gated recording rms {:.5}", gated.recorded_rms);
    assert!(gated.recorded_rms < 0.01, "audio delivered while the phone mic was disabled");
    assert!(sink_name(&state).is_empty());

    state.lock().unwrap().phone_mic_enabled = true;
    open_uplink_sink(&state, "enable");
    let verdict = stream_through_bridge(&sender, 2, 42, 300);
    verdict.assert_intact("bridge -> CABLE Input -> CABLE Output -> ffmpeg", 0.9);
    assert_eq!(windows_vbcable::default_endpoint_ids().unwrap(), defaults, "default devices changed");
    uplink.stop();
    assert!(sink_name(&state).is_empty());
}

/// Continuous injection straight into the backend, a producer stall
/// (underrun -> silence, then re-prime) and an overflow burst (latency
/// bounded), all observed by the external recorder.
#[test]
#[ignore = "needs VB-CABLE and ffmpeg (windows-vbcable CI job)"]
fn continuous_injection_underrun_and_overflow() {
    require_expectation("present");
    let mut mic = VbCable::open().expect("open VB-CABLE");
    let mut signal = Signal::new(99);
    let frames_a: Vec<Vec<f32>> = (0..200).map(|_| signal.frame()).collect();
    let frames_b: Vec<Vec<f32>> = (0..150).map(|_| signal.frame()).collect();
    let to_pcm = |f: &[f32]| -> Vec<u8> {
        f.iter().flat_map(|v| ((v * 32767.0).round() as i16).to_le_bytes()).collect()
    };
    let recorder = start_recorder(13.0);
    std::thread::sleep(Duration::from_millis(2000));
    let pace = |mic: &mut VbCable, frames: &[Vec<f32>]| {
        let t0 = Instant::now();
        for (i, f) in frames.iter().enumerate() {
            if let Some(w) = (t0 + Duration::from_millis(20 * i as u64)).checked_duration_since(Instant::now()) {
                std::thread::sleep(w);
            }
            assert_eq!(mic.write_frame(&to_pcm(f)).unwrap(), WriteOutcome::Accepted);
        }
    };
    pace(&mut mic, &frames_a);
    let before_gap = mic.stats();
    std::thread::sleep(Duration::from_millis(1500));
    let after_gap = mic.stats();
    assert!(after_gap.underruns > before_gap.underruns, "producer stall did not register an underrun");
    mic.check_alive().expect("stream survives the underrun");
    pace(&mut mic, &frames_b);
    std::thread::sleep(Duration::from_millis(300));
    // Overflow: 2 s at once must be trimmed to the bound, not queued.
    let burst = to_pcm(&vec![0.0f32; SAMPLES_PER_FRAME]);
    for _ in 0..100 {
        mic.write_frame(&burst).unwrap();
    }
    let s = mic.stats();
    println!("stats after burst: {s:?}");
    assert!(s.overflows >= 1 && s.queued_samples <= RATE / 5, "queue not bounded: {s:?}");
    let recorded = finish_recorder(recorder);
    let quantize = |frames: &[Vec<f32>]| -> Vec<f32> {
        frames.iter().flatten().map(|v| (v * 32767.0).round() / 32768.0).collect()
    };
    let a = compare(&recorded, &quantize(&frames_a));
    a.assert_intact("continuous segment A", 0.95);
    let gap_start = a.start + frames_a.len() * SAMPLES_PER_FRAME + RATE / 5;
    let gap = &recorded[gap_start..gap_start + RATE];
    println!("gap rms {:.5}", rms(gap));
    assert!(rms(gap) < 0.005, "underrun must render silence, not stale or repeated audio");
    let b = compare(&recorded[gap_start..], &quantize(&frames_b));
    b.assert_intact("segment B after re-prime", 0.95);
    drop(mic);
}

/// "CABLE Output" disabled (apps could not record it) and "CABLE Input"
/// disabled (nothing to play into): each is detected while streaming,
/// reported per side, and the bridge recovers by itself once re-enabled.
#[test]
#[ignore = "needs VB-CABLE, ffmpeg and admin rights (windows-vbcable CI job)"]
fn endpoint_disable_is_detected_and_recovered() {
    require_expectation("present");
    let pair = windows_vbcable::discover().unwrap();
    let state = mic_state();
    let mut uplink = MicUplink::start(state.clone());
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    open_uplink_sink(&state, "initial");
    drain_alerts(&state);
    let mut stream = 10u64;
    for (id, pin) in [(&pair.capture.id, vbcable::CAPTURE_PIN), (&pair.render.id, vbcable::RENDER_PIN)] {
        // Fresh queue: the 45 s same-kind cooldown would otherwise fold the
        // second side's alert into the first.
        state.lock().unwrap().alerts = Default::default();
        set_endpoint_enabled(id, false);
        wait_sink_lost(&state, &format!("{pin} disabled"));
        match windows_vbcable::detect() {
            Availability::Unavailable(msg) => {
                println!("detect with {pin} disabled: {msg}");
                assert!(msg.contains(pin), "{msg}");
            }
            other => panic!("{pin} disabled: expected Unavailable, got {other:?}"),
        }
        assert!(
            wait_for(Duration::from_secs(6), || drain_alerts(&state).iter().any(|(k, d)| k == "virtual_mic_failure" && d.contains(pin))),
            "{pin} disabled: no failure alert naming the device"
        );
        assert!(state.lock().unwrap().virtual_mic_setup_url.is_empty(), "a disabled device is not a missing install");
        set_endpoint_enabled(id, true);
        open_uplink_sink(&state, &format!("{pin} re-enabled"));
        stream += 1;
        stream_through_bridge(&sender, stream, 500 + stream as u32, 150).assert_intact(&format!("after {pin} re-enabled"), 0.9);
    }
    uplink.stop();
}

/// VB-Audio's uninstaller run while the bridge streams into the cable.
/// Windows does not remove an audio device a client is using; the test
/// records what the uninstaller does and requires the bridge to survive
/// it: no crash or hang, and either the loss is reported or delivery
/// continues -- verified by ffmpeg when DirectShow still lists the cable,
/// otherwise by the uplink's write counters (no drops, no write failures).
#[test]
#[ignore = "needs VB-CABLE, its setup, ffmpeg and admin rights (windows-vbcable CI job)"]
fn uninstall_while_in_use_leaves_the_bridge_working() {
    use cardboard_bridge::audio::stats::UPLINK;
    use std::sync::atomic::Ordering::Relaxed;
    require_expectation("present");
    let state = mic_state();
    let mut uplink = MicUplink::start(state.clone());
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    open_uplink_sink(&state, "initial");
    let code = vbcable_setup("-u");
    let lost = wait_for(Duration::from_secs(10), || sink_name(&state).is_empty());
    println!(
        "endpoints after setup -u while streaming (exit {code}): {}; bridge stream {}",
        cable_report(),
        if lost { "lost" } else { "kept" }
    );
    if lost {
        assert!(
            wait_for(Duration::from_secs(8), || state.lock().unwrap().virtual_mic_setup_url == vbcable::DOWNLOAD_URL
                || !sink_name(&state).is_empty()),
            "after losing the cable the bridge neither reopened it nor offered the download"
        );
    }
    if windows_vbcable::discover().is_err() {
        uplink.stop();
        return;
    }
    open_uplink_sink(&state, "after setup -u");
    match ffmpeg_find_cable_output() {
        Ok(_) => stream_through_bridge(&sender, 19, 1919, 100).assert_intact("streaming after setup -u while in use", 0.9),
        Err(listing) => {
            println!(
                "after setup -u: DirectShow lists no CABLE Output (recorder-side check impossible until reboot): {}",
                listing.lines().filter(|l| l.contains("(audio)")).collect::<Vec<_>>().join(" | ")
            );
            let (dropped, failures) = (UPLINK.frames_dropped.load(Relaxed), UPLINK.failures.load(Relaxed));
            let mut encoder = Encoder::new(Channels::Mono, 24_000).unwrap();
            let mut signal = Signal::new(1919);
            for seq in 0..100 {
                let opus = encoder.encode(&signal.frame()).unwrap();
                sender.send_to(&datagram(19, seq, &opus), ("127.0.0.1", MIC_PORT)).unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(500));
            let (dropped, failures) = (UPLINK.frames_dropped.load(Relaxed) - dropped, UPLINK.failures.load(Relaxed) - failures);
            println!("uplink after 100 frames: dropped {dropped}, write failures {failures}, sink {:?}", sink_name(&state));
            assert!(!sink_name(&state).is_empty() && dropped == 0 && failures == 0, "the bridge stopped delivering after setup -u");
        }
    }
    uplink.stop();
}

/// VB-CABLE installed while the bridge is running with the phone mic
/// enabled: the "install VB-CABLE" state clears and the cable is used
/// without restarting the bridge.
#[test]
#[ignore = "needs a host without VB-CABLE plus its setup and ffmpeg (windows-vbcable CI job)"]
fn install_is_picked_up_without_restarting_the_bridge() {
    require_expectation("absent");
    let state = mic_state();
    let mut uplink = MicUplink::start(state.clone());
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    assert!(
        wait_for(Duration::from_secs(8), || state.lock().unwrap().virtual_mic_setup_url == vbcable::DOWNLOAD_URL),
        "no install hint before the install"
    );
    assert_eq!(vbcable_setup("-i"), 0, "VB-CABLE setup -i -h failed");
    let services = powershell("Restart-Service -Name Audiosrv -Force; (Get-Service Audiosrv).Status");
    println!("setup done; Audiosrv {}", services.trim());
    assert!(
        wait_for(Duration::from_secs(120), || windows_vbcable::discover().is_ok()),
        "VB-CABLE endpoints did not appear after the install: {}",
        cable_report()
    );
    open_uplink_sink(&state, "after the install");
    assert!(state.lock().unwrap().virtual_mic_setup_url.is_empty(), "install hint still shown");
    stream_through_bridge(&sender, 21, 2121, 150).assert_intact("cable installed while the bridge ran", 0.9);
    uplink.stop();
}

/// Windows Audio service restart while streaming: the stream dies with the
/// service, the bridge reopens on its own afterwards.
#[test]
#[ignore = "needs VB-CABLE, ffmpeg and admin rights (windows-vbcable CI job)"]
fn audio_service_restart_is_recovered() {
    require_expectation("present");
    let state = mic_state();
    let mut uplink = MicUplink::start(state.clone());
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    open_uplink_sink(&state, "initial");
    let lost_lines = |state: &SharedState| {
        state.lock().unwrap().log.iter().filter(|l| l.contains("virtual microphone lost")).count()
    };
    let before = lost_lines(&state);
    let status = powershell("Restart-Service -Name Audiosrv -Force; (Get-Service Audiosrv).Status");
    println!("Audiosrv after restart: {}", status.trim());
    assert!(
        wait_for(Duration::from_secs(15), || lost_lines(&state) > before),
        "the bridge did not notice the service restart; log tail: {:?}",
        state.lock().unwrap().log.iter().rev().take(6).collect::<Vec<_>>()
    );
    open_uplink_sink(&state, "after Audiosrv restart");
    stream_through_bridge(&sender, 30, 3030, 150).assert_intact("after the Windows Audio restart", 0.9);
    uplink.stop();
}

/// Bridge restart: the receiver is stopped (stream released) and a new one
/// takes the cable again; nothing from the old session is replayed.
#[test]
#[ignore = "needs VB-CABLE and ffmpeg (windows-vbcable CI job)"]
fn bridge_restart_releases_and_reacquires_the_cable() {
    require_expectation("present");
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let state = mic_state();
    let mut uplink = MicUplink::start(state.clone());
    open_uplink_sink(&state, "first bridge");
    stream_through_bridge(&sender, 40, 4040, 100).assert_intact("first bridge", 0.9);
    uplink.stop();
    assert!(sink_name(&state).is_empty());
    let quiet = finish_recorder(start_recorder(1.5));
    assert!(rms(&quiet) < 0.005, "audio after the bridge stopped: rms {}", rms(&quiet));
    let state = mic_state();
    let mut uplink = MicUplink::start(state.clone());
    open_uplink_sink(&state, "restarted bridge");
    stream_through_bridge(&sender, 41, 4141, 150).assert_intact("restarted bridge", 0.9);
    uplink.stop();
}
