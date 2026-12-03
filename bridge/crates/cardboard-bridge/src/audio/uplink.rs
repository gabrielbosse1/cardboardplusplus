//! Phone microphone uplink: Opus speech datagrams from the Android app,
//! decoded and fed into the operating system's recording stack as a real
//! input device. The feature is fully opt-in: datagrams are only decoded and
//! delivered while the user has enabled the phone microphone in the bridge
//! (the phone additionally gates on its own runtime RECORD_AUDIO permission).
//!
//! Wire format (one Opus frame per datagram, 20 ms @ 48 kHz mono):
//! `CBUP` | stream_id u64 BE | seq u32 BE | timestamp u64 BE | Opus packet.
//! Stream ids mirror the downlink semantics: a new id invalidates everything
//! buffered for the previous one, and packets from a retired id are dropped.
//!
//! Reception is bounded everywhere: at most 8 frames are held for
//! reordering, gaps conceal through Opus PLC for at most 4 consecutive
//! frames before waiting for evidence of more audio, and the
//! virtual-microphone write is nonblocking so a slow consumer can never
//! back-pressure the network loop.
use crate::app::SharedState;
use crate::audio::opus::{Channels, Decoder, SAMPLES_PER_FRAME};
use crate::audio::virtual_mic::{self, VirtualMicBackend, WriteOutcome};
use std::collections::{HashMap, VecDeque};
use std::net::UdpSocket;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};

pub const MIC_PORT: u16 = 42077;
pub const MAGIC: &[u8; 4] = b"CBUP";
pub const HEADER_LEN: usize = 24;
pub const MAX_OPUS_BYTES: usize = 1275;

/// Ordering window: packets up to this far ahead of the in-order sequence
/// are held for reordering; anything beyond is treated as a stream jump.
const REORDER_WINDOW: u32 = 8;
/// Sequence numbers more than half the u32 space behind the in-order
/// sequence are old duplicates, not reordering.
const SEQ_HALF: u32 = 0x8000_0000;
/// Consecutive concealed (PLC) frames allowed before waiting for real data.
const MAX_CONCEAL: u32 = 4;
/// A stream that has been silent this long is considered ended even without
/// a replacement stream id.
const STREAM_SILENCE_MS: u64 = 1500;

pub struct MicUplink { stop: Arc<AtomicBool>, thread: Option<std::thread::JoinHandle<()>> }
impl MicUplink {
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
impl Drop for MicUplink { fn drop(&mut self) { self.stop(); } }

/// One parsed mic datagram. `stream`/`seq`/`stamp` are big-endian on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicPacket<'a> {
    pub stream: u64,
    pub seq: u32,
    pub stamp: u64,
    pub payload: &'a [u8],
}

/// Header/payload validation shared by the product loop and the tests.
/// Rejects short datagrams, wrong magic, stale framing stamps, and
/// impossible Opus sizes so malformed input can never reach the decoder.
pub fn parse_mic_packet(buf: &[u8]) -> Option<MicPacket<'_>> {
    if buf.len() <= HEADER_LEN || buf.len() > HEADER_LEN + MAX_OPUS_BYTES { return None; }
    if &buf[..4] != MAGIC { return None; }
    let stream = u64::from_be_bytes(buf[4..12].try_into().ok()?);
    let seq = u32::from_be_bytes(buf[12..16].try_into().ok()?);
    let stamp = u64::from_be_bytes(buf[16..24].try_into().ok()?);
    if stamp != u64::from(seq) * SAMPLES_PER_FRAME as u64 { return None; }
    Some(MicPacket { stream, seq, stamp, payload: &buf[HEADER_LEN..] })
}

/// What the network loop should decode for one tick.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    Nothing,
    /// Decode this Opus payload.
    Decode(Vec<u8>),
    /// Decode packet-loss concealment instead (missing in-order frame).
    Conceal,
}

/// Reorder/loss/state machine for one uplink receiver. Pure and testable:
/// no sockets, no decoder, no OS objects. `now_ms` is any monotonic clock.
pub struct MicSession {
    stream: Option<u64>,
    retired: VecDeque<u64>,
    next_seq: u32,
    last_seq: Option<u32>,
    pending: HashMap<u32, Vec<u8>>,
    last_packet_ms: u64,
    last_poll_ms: u64,
    plc_streak: u32,
    pub losses: u64,
    pub stale_drops: u64,
    pub restarts: u64,
}

impl MicSession {
    pub fn new() -> Self {
        Self {
            stream: None,
            retired: VecDeque::new(),
            next_seq: 0,
            last_seq: None,
            pending: HashMap::new(),
            last_packet_ms: 0,
            last_poll_ms: 0,
            plc_streak: 0,
            losses: 0,
            stale_drops: 0,
            restarts: 0,
        }
    }

    /// Ingests one validated packet. Returns the payload immediately when it
    /// is exactly the in-order next frame; otherwise buffers it for `poll`.
    /// A new stream id retires the old one and resets all buffering.
    pub fn ingest(&mut self, stream: u64, seq: u32, payload: &[u8], now_ms: u64) -> Option<Vec<u8>> {
        if let Some(current) = self.stream {
            if current != stream {
                if self.retired.contains(&stream) {
                    self.stale_drops += 1;
                    return None;
                }
                self.retired.push_back(current);
                if self.retired.len() > 16 { self.retired.pop_front(); }
                self.reset_to(stream, seq);
            }
        } else {
            self.reset_to(stream, seq);
        }
        self.last_packet_ms = now_ms;
        let delta = seq.wrapping_sub(self.next_seq);
        if delta >= SEQ_HALF {
            // An old duplicate (or extreme reorder): drop without touching
            // the sequence so latency can never run backwards.
            self.stale_drops += 1;
            return None;
        }
        if delta == 0 {
            if self.last_seq == Some(seq) {
                self.stale_drops += 1;
                return None;
            }
            self.plc_streak = 0;
            self.next_seq = seq.wrapping_add(1);
            self.last_seq = Some(seq);
            return Some(payload.to_vec());
        }
        if delta < REORDER_WINDOW {
            if self.plc_streak >= MAX_CONCEAL {
                // Stuck behind a long gap while newer audio keeps arriving:
                // the skipped frames are lost; jump forward and keep latency
                // bounded instead of stalling on stale audio.
                self.losses += u64::from(delta);
                self.jump_to(seq);
                return Some(payload.to_vec());
            }
            self.pending.insert(seq, payload.to_vec());
            self.pending.retain(|s, _| s.wrapping_sub(self.next_seq) < REORDER_WINDOW);
            return None;
        }
        // Far ahead: the link jumped; everything skipped is lost. Clear the
        // window so old frames cannot leak in behind the new sequence.
        self.losses += u64::from(delta);
        self.jump_to(seq);
        Some(payload.to_vec())
    }

    /// Advances decoding on the wall-clock cadence: in-order buffered frames
    /// first; then bounded PLC, but only while a later packet has actually
    /// arrived (evidence that an earlier one is missing) — a receiver that
    /// polls faster than the sender must not invent losses.
    pub fn poll(&mut self, now_ms: u64) -> Poll {
        self.last_poll_ms = now_ms;
        if let Some(p) = self.pop_in_order() {
            return Poll::Decode(p);
        }
        if self.stream.is_none() || self.pending.is_empty() {
            return Poll::Nothing;
        }
        let silent = now_ms.saturating_sub(self.last_packet_ms) > STREAM_SILENCE_MS;
        if silent || self.plc_streak >= MAX_CONCEAL {
            return Poll::Nothing;
        }
        self.plc_streak += 1;
        self.losses += 1;
        self.next_seq = self.next_seq.wrapping_add(1);
        Poll::Conceal
    }

    fn pop_in_order(&mut self) -> Option<Vec<u8>> {
        let p = self.pending.remove(&self.next_seq)?;
        self.last_seq = Some(self.next_seq);
        self.next_seq = self.next_seq.wrapping_add(1);
        self.plc_streak = 0;
        Some(p)
    }

    fn jump_to(&mut self, seq: u32) {
        self.next_seq = seq.wrapping_add(1);
        self.last_seq = Some(seq);
        self.pending.retain(|s, _| s.wrapping_sub(self.next_seq) < REORDER_WINDOW);
        self.plc_streak = 0;
    }

    fn reset_to(&mut self, stream: u64, seq: u32) {
        self.stream = Some(stream);
        self.next_seq = seq;
        self.last_seq = None;
        self.pending.clear();
        self.plc_streak = 0;
        self.restarts += 1;
    }
}

impl Default for MicSession {
    fn default() -> Self { Self::new() }
}

/// The OS virtual microphone decoded audio is written into; see
/// `virtual_mic` for the backend contract and the per-platform backends.
type MicSink = Box<dyn VirtualMicBackend>;

fn open_sink() -> std::io::Result<(MicSink, String)> {
    let sink = virtual_mic::open()?;
    let name = format!("{} via {}", sink.endpoint_name(), sink.backend());
    Ok((sink, name))
}

/// How often a live sink is probed for removal underneath the bridge
/// (cable removed or disabled, audio server restarted) when writes alone would not
/// notice, e.g. while no recorder is attached.
const SINK_HEALTH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// The live sink failed underneath the bridge (device disabled or removed,
/// audio service restarted); the lifecycle pass reopens it.
fn report_sink_lost(state: &SharedState, e: &std::io::Error) {
    if let Ok(mut st) = state.lock() {
        st.virtual_mic_name.clear();
        st.mic_stream_active = false;
        st.push_log(format!("audio: virtual microphone lost ({e}); reopening"));
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn run(state: SharedState, stop: Arc<AtomicBool>) {
    // Retrying bind: a port conflict (another bridge, or a stale test socket)
    // must not permanently disable the microphone. The message is logged once
    // until the failure text changes so a conflict cannot flood the ring.
    let sock = loop {
        if stop.load(Ordering::Acquire) { return; }
        match UdpSocket::bind(("0.0.0.0", MIC_PORT)) {
            Ok(s) => break s,
            Err(e) => {
                if let Ok(mut s) = state.lock() {
                    let msg = format!("mic bind on {MIC_PORT} failed: {e}");
                    let recent = s.log.iter().rev().take(4).any(|l| *l == msg);
                    if !recent { s.push_log(msg); }
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
    };
    // 20 ms: the loop doubles as the silence clock for an idle source.
    let _ = sock.set_read_timeout(Some(std::time::Duration::from_millis(20)));
    if let Ok(mut s) = state.lock() { s.push_log(format!("phone microphone receiver on udp {MIC_PORT}")); }
    let mut session = MicSession::new();
    let mut decoder: Option<Decoder> = None;
    let mut sink: Option<MicSink> = None;
    let mut sink_failed_note = String::new();
    let mut last_sink_attempt = std::time::Instant::now() - std::time::Duration::from_secs(10);
    let mut buf = vec![0u8; HEADER_LEN + MAX_OPUS_BYTES];
    let mut pcm = Vec::with_capacity(SAMPLES_PER_FRAME * 4);
    let mut silence: Vec<u8> = Vec::new();
    let mut next_silence = std::time::Instant::now();
    let mut last_health = std::time::Instant::now();
    while !stop.load(Ordering::Acquire) {
        // ---- receive ----
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                let s = &crate::audio::stats::UPLINK;
                match parse_mic_packet(&buf[..n]) {
                    Some(pkt) => {
                        // Only the connected phone may feed the microphone;
                        // everything else is counted and discarded.
                        let accepted = state.lock().map(|st| {
                            st.phone_connected && st.phone_ip == src.ip().to_string()
                        }).unwrap_or(false);
                        if !accepted {
                            s.frames_dropped.fetch_add(1, Ordering::Relaxed);
                        } else {
                            s.packets.fetch_add(1, Ordering::Relaxed);
                            s.wire_bytes.fetch_add(n as u64, Ordering::Relaxed);
                            let enabled = state.lock().map(|st| st.phone_mic_enabled).unwrap_or(false);
                            if enabled {
                                let restarts_before = session.restarts;
                                if let Some(payload) = session.ingest(pkt.stream, pkt.seq, pkt.payload, now_ms()) {
                                    if session.restarts != restarts_before || decoder.is_none() {
                                        decoder = Decoder::new(Channels::Mono).ok();
                                        if decoder.is_none() { s.failures.fetch_add(1, Ordering::Relaxed); }
                                        // New stream id: nothing from the old one may still play.
                                        if let Some(k) = sink.as_mut() { let _ = k.discard_queued(); }
                                    }
                                    decode_and_write(&state, &mut decoder, &mut sink, &mut pcm, Some(&payload));
                                }
                            } else {
                                // Opt-in guard: count the packet, decode nothing.
                                s.frames_dropped.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    None => { s.failures.fetch_add(1, Ordering::Relaxed); }
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => { crate::audio::stats::UPLINK.failures.fetch_add(1, Ordering::Relaxed); }
        }
        // ---- gap concealment ----
        if state.lock().map(|st| st.phone_mic_enabled).unwrap_or(false) {
            match session.poll(now_ms()) {
                Poll::Decode(p) => decode_and_write(&state, &mut decoder, &mut sink, &mut pcm, Some(&p)),
                Poll::Conceal => decode_and_write(&state, &mut decoder, &mut sink, &mut pcm, None),
                Poll::Nothing => {}
            }
        }
        // ---- sink lifecycle ----
        // The OS input exists for as long as the user keeps the phone mic
        // enabled (so applications can select it before the phone streams);
        // between streams it carries real-time silence instead of stalling.
        let enabled = state.lock().map(|st| st.phone_mic_enabled).unwrap_or(false);
        let streaming = session.stream.is_some()
            && now_ms().saturating_sub(session.last_packet_ms) <= STREAM_SILENCE_MS;
        if enabled && !streaming {
            if let Some(sink_slot) = sink.as_mut() {
                let now = std::time::Instant::now();
                if now >= next_silence {
                    let bytes = sink_slot.format().frame_bytes();
                    if silence.len() != bytes { silence = vec![0u8; bytes]; }
                    if let Err(e) = sink_slot.write_frame(&silence) {
                        sink = None;
                        report_sink_lost(&state, &e);
                    }
                    // Never catch up a backlog: at most one frame per tick.
                    next_silence = now + std::time::Duration::from_millis(20);
                }
                if let Ok(mut st) = state.lock() { st.mic_stream_active = false; }
            }
        }
        let lost = match sink.as_mut() {
            Some(k) if last_health.elapsed() >= SINK_HEALTH_INTERVAL => {
                last_health = std::time::Instant::now();
                k.check_alive().err()
            }
            _ => None,
        };
        if let Some(e) = lost {
            sink = None;
            crate::audio::stats::UPLINK.failures.fetch_add(1, Ordering::Relaxed);
            report_sink_lost(&state, &e);
        }
        if !enabled {
            if let Some(mut k) = sink.take() {
                // Disable: flush before releasing so the last words cannot
                // be replayed to a recorder that is still attached.
                let _ = k.discard_queued();
                drop(k);
                if let Ok(mut st) = state.lock() {
                    st.virtual_mic_name.clear();
                    st.mic_stream_active = false;
                }
            }
            if !sink_failed_note.is_empty() {
                // A later enable reports a still-missing component again.
                sink_failed_note.clear();
                if let Ok(mut st) = state.lock() { st.virtual_mic_setup_url.clear(); }
            }
        } else if sink.is_none() && last_sink_attempt.elapsed() >= std::time::Duration::from_secs(2) {
            last_sink_attempt = std::time::Instant::now();
            match open_sink() {
                Ok((s, name)) => {
                    sink_failed_note.clear();
                    if let Ok(mut st) = state.lock() {
                        st.push_log(format!("audio: phone microphone feeding {name}"));
                        st.virtual_mic_name = name;
                        st.virtual_mic_setup_url.clear();
                    }
                    sink = Some(s);
                }
                Err(e) => {
                    crate::audio::stats::UPLINK.failures.fetch_add(1, Ordering::Relaxed);
                    let missing = virtual_mic::missing_dependency(&e).cloned();
                    let note = format!("virtual microphone: {e}");
                    if let Ok(mut st) = state.lock() {
                        // Re-detected on every attempt: installing the
                        // component clears the hint without a restart.
                        st.virtual_mic_setup_url = missing.as_ref().map(|m| m.url.to_string()).unwrap_or_default();
                    }
                    if note != sink_failed_note {
                        sink_failed_note = note.clone();
                        if let Ok(mut st) = state.lock() {
                            st.push_log(format!("audio: {note}"));
                            match missing {
                                Some(m) => st.alert(crate::alerts::AlertKind::VirtualMicSetupRequired, m.detail),
                                None => st.alert(crate::alerts::AlertKind::VirtualMicFailure, note),
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(mut s) = sink { let _ = s.discard_queued(); }
    if let Ok(mut st) = state.lock() {
        st.mic_stream_active = false;
        st.virtual_mic_name.clear();
        st.virtual_mic_setup_url.clear();
    }
}

/// Decodes one Opus frame (or PLC when `payload` is None) and writes it to
/// the sink in the sink's PCM layout. Decoder failures rebuild the decoder
/// once; the network loop never panics on malformed input. `pcm` is the
/// output buffer, reused across frames.
fn decode_and_write(
    state: &SharedState,
    decoder: &mut Option<Decoder>,
    sink: &mut Option<MicSink>,
    pcm: &mut Vec<u8>,
    payload: Option<&[u8]>,
) {
    let s = &crate::audio::stats::UPLINK;
    let Some(d) = decoder.as_mut() else { return };
    let decoded = match d.decode(payload) {
        Ok(pcm) => pcm,
        Err(_) => {
            s.failures.fetch_add(1, Ordering::Relaxed);
            *decoder = Decoder::new(Channels::Mono).ok();
            return;
        }
    };
    if decoded.len() != SAMPLES_PER_FRAME {
        // PLC or a short decode: only exact 20 ms frames reach the sink so
        // the virtual device framing stays intact.
        return;
    }
    let Some(sink_slot) = sink.as_mut() else { return };
    if virtual_mic::encode_frame(&decoded, sink_slot.format(), pcm).is_err() {
        s.failures.fetch_add(1, Ordering::Relaxed);
        return;
    }
    match sink_slot.write_frame(pcm) {
        Ok(WriteOutcome::Accepted) => {
            s.payload_bytes.fetch_add(pcm.len() as u64, Ordering::Relaxed);
            if let Ok(mut st) = state.lock() { st.mic_stream_active = true; }
        }
        Ok(WriteOutcome::Dropped) => { s.frames_dropped.fetch_add(1, Ordering::Relaxed); }
        Err(e) => {
            // Sink died (server restart, device removal): recreate on the
            // next lifecycle pass.
            s.frames_dropped.fetch_add(1, Ordering::Relaxed);
            s.failures.fetch_add(1, Ordering::Relaxed);
            *sink = None;
            report_sink_lost(state, &e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(byte: u8) -> Vec<u8> { vec![byte; 17] }

    #[test]
    fn header_validation_rejects_malformed_datagrams() {
        let mut good = Vec::new();
        good.extend_from_slice(MAGIC);
        good.extend_from_slice(&7u64.to_be_bytes());
        good.extend_from_slice(&3u32.to_be_bytes());
        good.extend_from_slice(&(3u64 * SAMPLES_PER_FRAME as u64).to_be_bytes());
        good.extend_from_slice(&payload(1));
        let pkt = parse_mic_packet(&good).expect("valid packet");
        assert_eq!(pkt.stream, 7);
        assert_eq!(pkt.seq, 3);
        assert_eq!(pkt.payload, &payload(1));
        // Wrong magic, stale framing stamp, short, and oversized inputs.
        let mut bad = good.clone(); bad[0] = b'X';
        assert!(parse_mic_packet(&bad).is_none());
        let mut bad = good.clone(); bad[16] = 9;
        assert!(parse_mic_packet(&bad).is_none());
        assert!(parse_mic_packet(&good[..HEADER_LEN]).is_none());
        let mut bad = good; bad.extend_from_slice(&[0; MAX_OPUS_BYTES]);
        assert!(parse_mic_packet(&bad).is_none());
    }

    #[test]
    fn in_order_frames_decode_immediately() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        assert_eq!(s.ingest(1, 1, &payload(1), 20), Some(payload(1)));
        assert_eq!(s.losses, 0);
        assert_eq!(s.stale_drops, 0);
        assert_eq!(s.restarts, 1);
    }

    #[test]
    fn reordered_frames_hold_then_release_in_order() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        assert_eq!(s.ingest(1, 2, &payload(2), 40), None);
        assert_eq!(s.ingest(1, 1, &payload(1), 45), Some(payload(1)));
        assert_eq!(s.poll(50), Poll::Decode(payload(2)));
        assert_eq!(s.poll(52), Poll::Nothing);
        assert_eq!(s.losses, 0);
    }

    #[test]
    fn gaps_conceal_bounded_then_resume_real_audio() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        // Frames 1..4 lost; frame 5 arrives and is buffered.
        assert_eq!(s.ingest(1, 5, &payload(5), 100), None);
        assert_eq!(s.poll(100), Poll::Conceal);
        assert_eq!(s.poll(120), Poll::Conceal);
        assert_eq!(s.poll(140), Poll::Conceal);
        assert_eq!(s.poll(160), Poll::Conceal);
        assert_eq!(s.losses, 4);
        // The sequence has reached the buffered real frame: it decodes now
        // and the conceal streak resets.
        assert_eq!(s.poll(180), Poll::Decode(payload(5)));
        assert_eq!(s.poll(200), Poll::Nothing);
    }

    #[test]
    fn burst_loss_longer_than_the_window_jumps_forward_on_new_audio() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        assert_eq!(s.ingest(1, 6, &payload(6), 100), None);
        // Consume the conceal budget against the pending frame.
        for _ in 0..4 { assert_eq!(s.poll(100 + 20), Poll::Conceal); }
        assert_eq!(s.poll(200), Poll::Nothing, "budget exhausted");
        // Fresh audio still arriving ahead of the stuck sequence unblocks it.
        assert_eq!(s.ingest(1, 7, &payload(7), 300), Some(payload(7)));
        assert_eq!(s.losses, 6, "frames 1..5 concealed/lost, frame 6 skipped");
        assert_eq!(s.next_seq, 8);
    }

    #[test]
    fn far_ahead_sequence_jumps_and_counts_loss() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        assert_eq!(s.ingest(1, 50, &payload(50), 1000), Some(payload(50)));
        assert_eq!(s.losses, 49, "frames 1..49 never arrived");
        assert_eq!(s.next_seq, 51);
    }

    #[test]
    fn new_stream_id_resets_buffering_and_old_streams_go_stale() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        assert_eq!(s.ingest(1, 3, &payload(3), 20), None);
        assert_eq!(s.ingest(2, 10, &payload(10), 40), Some(payload(10)));
        assert_eq!(s.restarts, 2);
        // The retired stream id cannot resurrect stale state.
        assert_eq!(s.ingest(1, 4, &payload(4), 60), None);
        assert_eq!(s.stale_drops, 1);
        assert_eq!(s.next_seq, 11);
    }

    #[test]
    fn duplicates_never_decode_twice() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        assert_eq!(s.ingest(1, 1, &payload(1), 20), Some(payload(1)));
        assert_eq!(s.ingest(1, 1, &payload(1), 21), None, "duplicate of the decoded frame");
        assert_eq!(s.stale_drops, 1);
        assert_eq!(s.poll(40), Poll::Nothing);
        assert_eq!(s.losses, 0);
    }

    #[test]
    fn polling_faster_than_the_sender_invents_no_losses() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        // No pending evidence of loss: polls must not fabricate audio.
        for i in 1..20 { assert_eq!(s.poll(i * 20), Poll::Nothing); }
        assert_eq!(s.losses, 0);
        // The stream stays live and the next real frame decodes in order.
        assert_eq!(s.ingest(1, 1, &payload(1), 400), Some(payload(1)));
    }

    #[test]
    fn silence_after_stream_end_stops_concealment() {
        let mut s = MicSession::new();
        assert_eq!(s.ingest(1, 0, &payload(0), 0), Some(payload(0)));
        assert_eq!(s.ingest(1, 3, &payload(3), 100), None);
        assert_eq!(s.poll(120), Poll::Conceal);
        assert_eq!(s.poll(2000), Poll::Nothing, "a silent stream must not conceal forever");
        assert_eq!(s.poll(2020), Poll::Nothing, "and no buffered fake progress accrues either");
    }
}
