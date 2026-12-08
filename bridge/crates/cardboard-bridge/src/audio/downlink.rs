//! Live PC-output audio to the phone. The video path remains independent:
//! this module never touches the driver, the video ports, or the video
//! settings the user applies. Capture runs against the output device the
//! user selected (default: whatever the system default output is) and
//! self-heals: default-device changes, endpoint disconnections and
//! audio-service restarts reopen the capture. A selected device that
//! vanishes is reported as missing; it is never silently replaced.
//! Quality changes retune the running Opus encoder within one frame.
//!
//! Wire format (one Opus frame per datagram, 20 ms @ 48 kHz stereo):
//! `CBA1` | stream_id u64 BE | seq u32 BE | timestamp u64 BE | Opus packet.
//! The stream id changes on every capture reopen, so a receiver can reject
//! delayed packets from an earlier device or connection lifetime. The
//! timestamp is seq * 960 samples and is framing metadata only — never a
//! network-capacity estimate.
use crate::app::SharedState;
use crate::audio::devices::{self, CaptureStatus, Resolution};
use crate::audio::opus::{Channels, Encoder, SAMPLES_PER_FRAME};
use std::net::{IpAddr, UdpSocket};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};

pub const AUDIO_PORT: u16 = 42076;
pub const MAGIC: &[u8; 4] = b"CBA1";
pub const HEADER_LEN: usize = 24;

pub struct AudioDownlink { stop: Arc<AtomicBool>, thread: Option<std::thread::JoinHandle<()>> }
impl AudioDownlink {
    pub fn start(state: SharedState) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || run(state, flag));
        Self { stop, thread: Some(thread) }
    }
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}
impl Drop for AudioDownlink { fn drop(&mut self) { self.stop(); } }

fn log(state: &SharedState, message: String) { if let Ok(mut s) = state.lock() { s.push_log(message); } }
/// The user-controlled inputs, read once per frame under one lock.
#[derive(Clone, PartialEq)]
struct Controls { target: Option<IpAddr>, bitrate: u32, endpoint: String }
fn controls(state: &SharedState) -> Controls {
    let Ok(s) = state.lock() else { return Controls { target: None, bitrate: crate::audio::Quality::default().downlink_bitrate(), endpoint: String::new() } };
    let target = if s.phone_connected && s.audio_playback_enabled { s.phone_ip.parse().ok() } else { None };
    Controls { target, bitrate: s.audio_bitrate_bps, endpoint: s.audio_capture_endpoint.clone() }
}
fn phone(state: &SharedState) -> Option<IpAddr> { controls(state).target }

fn set_capture(state: &SharedState, status: CaptureStatus) {
    if let Ok(mut s) = state.lock() {
        if s.audio_capture != status { s.audio_capture = status; }
    }
}
fn set_capture_error(state: &SharedState, error: &str) {
    if let Ok(mut s) = state.lock() {
        if s.audio_capture.error != error || !s.audio_capture.endpoint_id.is_empty() {
            s.audio_capture = CaptureStatus { error: error.to_string(), backend: s.audio_capture.backend, ..CaptureStatus::default() };
        }
    }
}

/// Applies a quality change to the running encoder. Returns false (and the
/// caller reopens) only if libopus refuses the value.
fn retune(state: &SharedState, enc: &mut Encoder, applied: &mut u32, want: u32) -> bool {
    if want == *applied { return true; }
    match enc.set_bitrate(want) {
        Ok(()) => {
            *applied = want;
            if let Ok(mut s) = state.lock() {
                s.audio_capture.bitrate_applied_bps = want;
                s.push_log(format!("audio: encoder bitrate now {want} bps"));
            }
            true
        }
        Err(e) => { log(state, format!("audio: encoder rejected {want} bps ({e:?})")); false }
    }
}

/// Picks the device to capture from the user's selection.
fn choose_device(selected: &str) -> Result<(devices::OutputDevice, bool), String> {
    let list = devices::list_outputs()?;
    match devices::resolve(selected, &list) {
        Resolution::Default(Some(d)) => Ok((d, true)),
        Resolution::Default(None) => Err("no default output device".into()),
        Resolution::Selected(d) => Ok((d, false)),
        Resolution::Missing(id) => Err(format!("the selected output device is not present ({id}); pick another device or the system default")),
    }
}

fn run(state: SharedState, stop: Arc<AtomicBool>) {
    let socket = match UdpSocket::bind("0.0.0.0:0") { Ok(s) => s, Err(e) => { log(&state, format!("audio: UDP socket failed: {e}")); return; } };
    let mut last_error = String::new();
    while !stop.load(Ordering::Acquire) {
        let Some(target) = phone(&state) else {
            set_active(&state, false);
            set_capture(&state, CaptureStatus::default());
            last_error.clear();
            std::thread::sleep(std::time::Duration::from_millis(200));
            continue;
        };
        match capture_and_send(&state, &stop, &socket, target) {
            Ok(()) => last_error.clear(),
            Err(e) => {
                set_active(&state, false);
                set_capture_error(&state, &e);
                if e != last_error {
                    log(&state, format!("audio: {e}; retrying"));
                    raise_alert(&state, &e);
                    last_error = e;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }
    set_active(&state, false);
    set_capture(&state, CaptureStatus::default());
}

/// Popup classification for a capture failure (one per distinct error; the
/// alert queue additionally rate-limits per kind).
fn raise_alert(state: &SharedState, error: &str) {
    use crate::alerts::AlertKind;
    let kind = if is_device_error(error) { AlertKind::AudioDeviceUnavailable } else { AlertKind::AudioInitFailed };
    if let Ok(mut s) = state.lock() { s.alert(kind, error.to_string()); }
}

/// Device-side failures (missing server/sink, endpoint vanished) versus
/// everything else (format/encoder/platform), which is an init failure.
fn is_device_error(error: &str) -> bool {
    ["unavailable", "no default", "ended", "endpoint", "device", "not present"].iter().any(|k| error.contains(k))
}

fn set_active(state: &SharedState, active: bool) {
    if let Ok(mut s) = state.lock() {
        if s.audio_stream_active != active {
            s.audio_stream_active = active;
        }
    }
}

// New stream identity on every capture reopen: the receiver rejects delayed
// packets from earlier device/connection lifetimes.
fn stream_id() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64 }

fn send_frame(socket: &UdpSocket, target: IpAddr, enc: &mut Encoder, id: u64, seq: u32, frame: &[f32]) {
    let Ok(packet) = enc.encode(frame) else {
        crate::audio::stats::DOWNLINK.failures.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let mut data = Vec::with_capacity(HEADER_LEN + packet.len());
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(&id.to_be_bytes());
    data.extend_from_slice(&seq.to_be_bytes());
    data.extend_from_slice(&(u64::from(seq) * SAMPLES_PER_FRAME as u64).to_be_bytes());
    data.extend_from_slice(&packet);
    match socket.send_to(&data, (target, AUDIO_PORT)) {
        Ok(n) => {
            let s = &crate::audio::stats::DOWNLINK;
            s.packets.fetch_add(1, Ordering::Relaxed);
            s.wire_bytes.fetch_add(n as u64, Ordering::Relaxed);
            s.payload_bytes.fetch_add(packet.len() as u64, Ordering::Relaxed);
        }
        Err(_) => { crate::audio::stats::DOWNLINK.failures.fetch_add(1, Ordering::Relaxed); }
    }
}

#[cfg(target_os = "linux")]
fn capture_and_send(state: &SharedState, stop: &AtomicBool, socket: &UdpSocket, target: IpAddr) -> Result<(), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{sync_channel, TrySendError::Full, RecvTimeoutError};
    // The chosen sink is captured through its monitor device. This works on
    // PulseAudio and on PipeWire through its PulseAudio replacement
    // (pipewire-pulse), which ships with PipeWire on current distros.
    fn default_sink() -> Result<String, String> {
        let o = Command::new("pactl").arg("get-default-sink").env("LC_ALL", "C").output().map_err(|e| e.to_string())?;
        if !o.status.success() { return Err("PulseAudio/PipeWire server unavailable".into()); }
        let name = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        if name.is_empty() { return Err("no default output sink".into()); }
        Ok(name)
    }
    let start = controls(state);
    let (device, following) = choose_device(&start.endpoint)?;
    let sink = device.id.clone();
    let mut bitrate = start.bitrate;
    let mut child = Command::new("parec").args(["--raw", "--format=float32le", "--rate=48000", "--channels=2", "--latency-msec=40", "--device", &format!("{sink}.monitor")])
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("cannot start parec: {e}"))?;
    let mut output = child.stdout.take().ok_or("no capture output")?;
    let (tx, rx) = sync_channel::<Vec<f32>>(4);
    let reader = std::thread::spawn(move || {
        let mut bytes = vec![0; SAMPLES_PER_FRAME * 2 * 4];
        while output.read_exact(&mut bytes).is_ok() {
            let samples = bytes.chunks_exact(4).map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]])).collect();
            match tx.try_send(samples) { Ok(()) | Err(Full(_)) => {}, Err(_) => break }
        }
    });
    let result = (|| {
        let mut enc = Encoder::new(Channels::Stereo, bitrate).map_err(|e| format!("Opus init: {e:?}"))?;
        let id = stream_id(); let mut seq = 0u32;
        let mut last_check = std::time::Instant::now();
        // PulseAudio/PipeWire corking: a monitor source goes quiet while the
        // sink is idle, so the phone would stop receiving packets and its
        // jitter buffer would starve (every stall looks like a stream reset).
        // Keep the 20 ms cadence with digital silence instead, mirroring what
        // WASAPI loopback already delivers on Windows.
        let silence = vec![0.0f32; SAMPLES_PER_FRAME * 2];
        let mut next_silence = std::time::Instant::now();
        log(state, format!("audio: capturing {} ({sink}) via PulseAudio monitor ({bitrate} bps)", device.name));
        crate::audio::stats::DOWNLINK.restarts.fetch_add(1, Ordering::Relaxed);
        set_capture(state, CaptureStatus {
            endpoint_id: sink.clone(), endpoint_name: device.name.clone(), following_default: following,
            error: String::new(), bitrate_applied_bps: bitrate, backend: "pulse-monitor",
        });
        set_active(state, true);
        loop {
            if stop.load(Ordering::Acquire) { return Ok(()); }
            let now = controls(state);
            // Target lost, playback disabled or a different device chosen:
            // end this capture; the outer loop reopens as needed.
            if now.target != Some(target) || now.endpoint != start.endpoint { return Ok(()); }
            if !retune(state, &mut enc, &mut bitrate, now.bitrate) { return Ok(()); }
            match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(frame) => {
                    send_frame(socket, target, &mut enc, id, seq, &frame);
                    seq = seq.wrapping_add(1);
                    next_silence = std::time::Instant::now() + std::time::Duration::from_millis(20);
                },
                Err(RecvTimeoutError::Timeout) => {
                    // Idle sink: nothing arrived for 100 ms. Emit the silence
                    // frames that came due (capped) so the phone keeps a
                    // steady cadence.
                    let now = std::time::Instant::now();
                    if now.duration_since(next_silence) > std::time::Duration::from_millis(100) {
                        // Long gap (capture stalled, not just idle): re-anchor
                        // instead of bursting a backlog.
                        next_silence = now;
                    }
                    let mut sent = 0u32;
                    while next_silence <= now && sent < 5 {
                        send_frame(socket, target, &mut enc, id, seq, &silence);
                        seq = seq.wrapping_add(1);
                        next_silence += std::time::Duration::from_millis(20);
                        sent += 1;
                    }
                },
                Err(RecvTimeoutError::Disconnected) => return Err(format!("output capture ended ({} disappeared or the audio server stopped)", device.name)),
            }
            if following && last_check.elapsed() >= std::time::Duration::from_secs(1) {
                // A default-sink switch (headphones, Bluetooth) ends this
                // capture; the outer loop reopens against the new sink.
                if default_sink()? != sink { return Ok(()); }
                last_check = std::time::Instant::now();
            }
        }
    })();
    drop(rx);
    let _ = child.kill(); let _ = child.wait(); let _ = reader.join();
    result
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn capture_and_send(_state: &SharedState, _stop: &AtomicBool, _socket: &UdpSocket, _target: IpAddr) -> Result<(), String> {
    Err("system audio capture is not implemented on this platform".into())
}

/// Windows: WASAPI loopback of the chosen render endpoint (the default one
/// unless the user picked another), via cpal's loopback capture (an input
/// stream opened on the output device captures exactly what the endpoint
/// mixes). Recovery story:
/// - stream errors (endpoint invalidated, service restart) surface through
///   the error callback and end this capture;
/// - default-endpoint changes (headphones, Bluetooth, unplugged device) are
///   detected once a second by comparing the current default endpoint's
///   name; the outer loop reopens against the new endpoint;
/// - a missing endpoint makes `default_output_device()` return None, which
///   also ends this capture so the outer loop retries.
/// Every reopen creates a fresh stream id, so the phone never mixes samples
/// across device lifetimes. A selected endpoint is matched to cpal's device
/// list by its friendly name (cpal 0.15 exposes no endpoint ID); a name
/// shared by two active endpoints is refused rather than guessed.
#[cfg(target_os = "windows")]
fn capture_and_send(state: &SharedState, stop: &AtomicBool, socket: &UdpSocket, target: IpAddr) -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use std::collections::VecDeque;
    use std::sync::mpsc::{sync_channel, TrySendError::Full, RecvTimeoutError};
    let host = cpal::default_host();
    let start = controls(state);
    let (chosen, following) = choose_device(&start.endpoint)?;
    let device = if following {
        host.default_output_device().ok_or("no default output endpoint")?
    } else {
        let mut matches: Vec<cpal::Device> = host.output_devices().map_err(|e| format!("output endpoints: {e}"))?
            .filter(|d| d.name().map_or(false, |n| n == chosen.name)).collect();
        match matches.len() {
            1 => matches.remove(0),
            0 => return Err(format!("the selected output device is not present ({})", chosen.name)),
            n => return Err(format!("{n} output devices are named \"{}\"; rename one in the Windows Sound settings", chosen.name)),
        }
    };
    let name = device.name().unwrap_or_else(|_| "default output".into());
    let supported = device.default_output_config().map_err(|e| format!("endpoint config: {e}"))?;
    let channels = supported.channels() as usize;
    let rate = supported.sample_rate().0;
    if channels == 0 || rate < 8000 || rate > 384_000 { return Err("unsupported endpoint format".into()); }
    let config: cpal::StreamConfig = supported.config();
    let mut bitrate = start.bitrate;
    let (tx, rx) = sync_channel::<Vec<f32>>(4);
    let failed = Arc::new(AtomicBool::new(false));
    // Capture callbacks never block. On overload a callback drops its chunk
    // instead of queueing stale audio behind newer samples.
    macro_rules! stream_for {
        ($t:ty, $convert:expr) => {{
            let tx = tx.clone();
            let failed = failed.clone();
            device.build_input_stream(&config,
                move |data: &[$t], _| {
                    if data.is_empty() || data.len() > (rate as usize / 5) * channels { return; }
                    let convert = $convert;
                    let samples: Vec<f32> = data.iter().map(|x| convert(*x)).collect();
                    let _ = tx.try_send(samples);
                },
                move |_| { failed.store(true, Ordering::Release); }, None)
                .map_err(|e| format!("WASAPI loopback: {e}"))?
        }};
    }
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => stream_for!(f32, |x: f32| x),
        cpal::SampleFormat::I16 => stream_for!(i16, |x: i16| x as f32 / 32768.0),
        cpal::SampleFormat::U16 => stream_for!(u16, |x: u16| (x as f32 - 32768.0) / 32768.0),
        cpal::SampleFormat::I8 => stream_for!(i8, |x: i8| x as f32 / 128.0),
        cpal::SampleFormat::I32 => stream_for!(i32, |x: i32| x as f32 / 2147483648.0),
        cpal::SampleFormat::I64 => stream_for!(i64, |x: i64| x as f32 / 9223372036854775808.0),
        cpal::SampleFormat::F64 => stream_for!(f64, |x: f64| x as f32),
        other => return Err(format!("unsupported WASAPI mix format {other:?}")),
    };
    stream.play().map_err(|e| format!("WASAPI stream start: {e}"))?;
    let mut encoder = Encoder::new(Channels::Stereo, bitrate).map_err(|e| format!("Opus init: {e:?}"))?;
    let id = stream_id(); let mut seq = 0u32;
    let mut input = VecDeque::<[f32; 2]>::new();
    let mut out = Vec::with_capacity(SAMPLES_PER_FRAME * 2);
    // Linear resampling between the endpoint's mix rate and the 48 kHz Opus
    // frame rate; bounded to ~200 ms of captured audio, dropping oldest on
    // overload so latency can never accumulate.
    let mut phase = 0.0f64;
    let step = f64::from(rate) / 48_000.0;
    let mut check = std::time::Instant::now();
    log(state, format!("audio: WASAPI loopback on {name} ({rate} Hz, {channels} ch, {bitrate} bps)"));
    crate::audio::stats::DOWNLINK.restarts.fetch_add(1, Ordering::Relaxed);
    set_capture(state, CaptureStatus {
        endpoint_id: chosen.id.clone(), endpoint_name: name.clone(), following_default: following,
        error: String::new(), bitrate_applied_bps: bitrate, backend: "wasapi-loopback",
    });
    set_active(state, true);
    let result = (|| {
        loop {
            if stop.load(Ordering::Acquire) { return Ok(()); }
            let now = controls(state);
            if now.target != Some(target) || now.endpoint != start.endpoint { return Ok(()); }
            if !retune(state, &mut encoder, &mut bitrate, now.bitrate) { return Ok(()); }
            // WASAPI loopback delivers nothing while the endpoint is silent.
            // Treat a 20 ms gap as 20 ms of silence so the phone keeps a
            // continuous stream instead of counting idle time as underruns.
            let chunk = match rx.recv_timeout(std::time::Duration::from_millis(20)) {
                Ok(samples) => Ok(samples),
                Err(RecvTimeoutError::Timeout) => Ok(vec![0.0f32; (rate as usize / 50) * channels]),
                Err(e) => Err(e),
            };
            match chunk {
                Ok(samples) => {
                    for frame in samples.chunks_exact(channels) {
                        let l = frame[0];
                        let r = if channels > 1 { frame[1] } else { l };
                        input.push_back([l, r]);
                    }
                    // Bound: keep at most 200 ms of stereo input.
                    let cap = 48_000 / 5 * 2;
                    while input.len() > cap {
                        input.pop_front();
                        crate::audio::stats::DOWNLINK.frames_dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    while input.len() >= 2 {
                        while phase >= 1.0 && input.len() > 1 { input.pop_front(); phase -= 1.0; }
                        if phase >= 1.0 || input.len() < 2 { break; }
                        let a = input[0]; let b = input[1]; let frac = phase as f32;
                        out.push(a[0] + (b[0] - a[0]) * frac);
                        out.push(a[1] + (b[1] - a[1]) * frac);
                        if out.len() == SAMPLES_PER_FRAME * 2 {
                            send_frame(socket, target, &mut encoder, id, seq, &out);
                            seq = seq.wrapping_add(1); out.clear();
                        }
                        phase += step;
                    }
                },
                Err(_) => return Err("WASAPI capture ended".into()),
            }
            if failed.load(Ordering::Acquire) { return Err(format!("WASAPI endpoint failed ({name} disconnected or disabled)")); }
            if following && check.elapsed() >= std::time::Duration::from_secs(1) {
                // cpal exposes no endpoint identity across instances; the
                // name is compared against the endpoint captured at open
                // time. Two endpoints with the same friendly name are a
                // corner case, and at worst cost one extra reopen.
                match host.default_output_device() {
                    Some(current) => {
                        let current_name = current.name().unwrap_or_default();
                        if current_name != name { return Ok(()); }
                    }
                    None => return Ok(()),
                }
                check = std::time::Instant::now();
            }
        }
    })();
    drop(stream);
    result
}
