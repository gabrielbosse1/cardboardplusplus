//! Live PC-output audio to the phone.  The video path remains independent.
use crate::app::SharedState;
use crate::audio::opus::{Channels, Encoder, SAMPLES_PER_FRAME};
use std::net::{IpAddr, UdpSocket};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const AUDIO_PORT: u16 = 42076;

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
fn phone(state: &SharedState) -> Option<IpAddr> {
    let s = state.lock().ok()?;
    if !s.phone_connected { return None; }
    s.phone_ip.parse().ok()
}

fn run(state: SharedState, stop: Arc<AtomicBool>) {
    let socket = match UdpSocket::bind("0.0.0.0:0") { Ok(s) => s, Err(e) => { log(&state, format!("audio: UDP socket failed: {e}")); return; } };
    let mut last_error = String::new();
    while !stop.load(Ordering::Acquire) {
        let Some(target) = phone(&state) else { std::thread::sleep(Duration::from_millis(200)); continue; };
        match capture_and_send(&state, &stop, &socket, target) {
            Ok(()) => last_error.clear(),
            Err(e) => {
                if e != last_error { log(&state, format!("audio: {e}; retrying")); last_error = e; }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

// New stream identity on every capture reopen: receiver can reject delayed
// packets from earlier device/connection lifetimes. No timestamps are used as
// network-capacity estimates.
fn stream_id() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64 }
fn send_frame(socket: &UdpSocket, target: IpAddr, enc: &mut Encoder, id: u64, seq: u32, frame: &[f32]) {
    let Ok(packet) = enc.encode(frame) else { return; };
    let mut data = Vec::with_capacity(24 + packet.len());
    data.extend_from_slice(b"CBA1");
    data.extend_from_slice(&id.to_be_bytes());
    data.extend_from_slice(&seq.to_be_bytes());
    data.extend_from_slice(&(seq as u64 * SAMPLES_PER_FRAME as u64).to_be_bytes());
    data.extend_from_slice(&packet);
    let _ = socket.send_to(&data, (target, AUDIO_PORT));
}

#[cfg(target_os = "linux")]
fn capture_and_send(state: &SharedState, stop: &AtomicBool, socket: &UdpSocket, target: IpAddr) -> Result<(), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{sync_channel, RecvTimeoutError};
    fn default_sink() -> Result<String, String> {
        let o = Command::new("pactl").arg("get-default-sink").output().map_err(|e| e.to_string())?;
        if !o.status.success() { return Err("PulseAudio/PipeWire server unavailable".into()); }
        let name = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        if name.is_empty() { return Err("no default output sink".into()); }
        Ok(name)
    }
    let sink = default_sink()?;
    let mut child = Command::new("parec").args(["--raw", "--format=float32le", "--rate=48000", "--channels=2", "--latency-msec=40", "--device", &format!("{sink}.monitor")])
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("cannot start parec: {e}"))?;
    let mut output = child.stdout.take().ok_or("no capture output")?;
    let (tx, rx) = sync_channel::<Vec<f32>>(4);
    let reader = std::thread::spawn(move || {
        let mut bytes = vec![0; SAMPLES_PER_FRAME * 2 * 4];
        while output.read_exact(&mut bytes).is_ok() {
            let samples = bytes.chunks_exact(4).map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]])).collect();
            match tx.try_send(samples) { Ok(()) | Err(std::sync::mpsc::TrySendError::Full(_)) => {}, Err(_) => break }
        }
    });
    let result = (|| {
        let mut enc = Encoder::new(Channels::Stereo, 64_000).map_err(|e| format!("Opus init: {e:?}"))?;
        let id = stream_id(); let mut seq = 0u32;
        let mut last_check = std::time::Instant::now();
        log(state, format!("audio: capturing default output {sink} via PulseAudio monitor"));
        while !stop.load(Ordering::Acquire) && phone(state) == Some(target) {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(frame) => { send_frame(socket, target, &mut enc, id, seq, &frame); seq = seq.wrapping_add(1); },
                Err(RecvTimeoutError::Timeout) => {},
                Err(RecvTimeoutError::Disconnected) => return Err("output capture ended".into()),
            }
            if last_check.elapsed() >= Duration::from_secs(1) {
                if default_sink()? != sink { return Ok(()); }
                last_check = std::time::Instant::now();
            }
        }
        Ok(())
    })();
    drop(rx);
    let _ = child.kill(); let _ = child.wait(); let _ = reader.join();
    result
}

#[cfg(not(target_os = "linux"))]
fn capture_and_send(_state: &SharedState, _stop: &AtomicBool, _socket: &UdpSocket, _target: IpAddr) -> Result<(), String> {
    Err("system audio capture is not implemented on this platform".into())
}
