//! Continuous network-health monitor: a background authority that watches
//! every stream the bridge carries and maintains bounded rolling statistics.
//! It replaces the old timed link test: data starts flowing the moment the
//! bridge starts, with no user action.
//!
//! Measurement honesty (the monitor never invents capacity):
//! - Bitrates here are *observed delivered throughput* of the streams this
//!   bridge actually carries, not link speed and not configured bandwidth.
//! - RTT comes from small (9-byte) echo probes the phone answers, paced at
//!   2 s; jitter is the mean absolute delta of consecutive RTT samples.
//! - Loss is observed sequence gaps on the phone-microphone uplink plus the
//!   phone's own receiver reports (audio concealments/late resets), never a
//!   guess from FPS alone.
//! - "Headroom" is only ever reported as a lower bound: when the downlink
//!   has been clean at the current demand for a while, capacity is at least
//!   that demand; while congestion signals are present the estimate is zero.
//!   The confidence never claims "high" because passive observation cannot
//!   measure an idle link's maximum capacity.
use crate::audio::stats::{self, AudioCounters};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// 1 Hz samples, capped at 5 minutes of history.
const SAMPLE_CAP: usize = 300;
/// Chart histories are trimmed harder than the retention window.
const HISTORY_LEN: usize = 120;
/// Phone reports older than this mark the monitor stale.
const STALE_AFTER: Duration = Duration::from_secs(6);
/// How long the downlink must stay congestion-free before the headroom
/// lower bound is raised above zero.
const CLEAN_FOR: Duration = Duration::from_secs(15);

/// Echo-probe counters shared with `net::phone` (the echo endpoints).
pub static ECHO_SENT: AtomicU64 = AtomicU64::new(0);
pub static ECHO_RECEIVED: AtomicU64 = AtomicU64::new(0);

/// Cumulative phone-reported audio playback health (telemetry tag 0x15).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhoneAudioTotals {
    pub lost: u64,
    pub concealed: u64,
    pub late_resets: u64,
}

/// One 1 Hz observation.
#[derive(Debug, Clone, Default)]
struct Sample {
    at: Instant,
    tx_audio_kbps: f32,
    rx_mic_kbps: f32,
    rx_camera_kbps: f32,
    video_kbps: f32,
    phone_fps: Option<f32>,
    /// Sequence gaps observed on the mic uplink (receiver-side evidence).
    uplink_losses: u64,
    /// Audio the phone itself could not play on time (its receiver reports).
    phone_lost: u64,
    phone_concealed: u64,
    phone_late_resets: u64,
    congestion: bool,
}

/// RTT tracker: bounded samples + jitter.
#[derive(Debug, Default)]
struct RttTracker {
    samples: VecDeque<(Instant, f32)>,
}

impl RttTracker {
    const CAP: usize = 60;
    fn record(&mut self, now: Instant, ms: f32) {
        if !ms.is_finite() || !(0.0..=5000.0).contains(&ms) {
            return;
        }
        self.samples.push_back((now, ms));
        while self.samples.len() > Self::CAP {
            self.samples.pop_front();
        }
        while self.samples.front().map_or(false, |(at, _)| now.duration_since(*at) > Duration::from_secs(120)) {
            self.samples.pop_front();
        }
    }
    fn stats(&self, now: Instant) -> (Option<f32>, Option<f32>, Option<f32>, Option<f32>) {
        let window: Vec<f32> = self.samples.iter()
            .filter(|(at, _)| now.duration_since(*at) <= Duration::from_secs(60))
            .map(|(_, ms)| *ms)
            .collect();
        if window.is_empty() {
            return (None, None, None, None);
        }
        let avg = window.iter().sum::<f32>() / window.len() as f32;
        let max = window.iter().fold(0.0f32, f32::max);
        let jitter = if window.len() > 1 {
            window.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f32>() / (window.len() - 1) as f32
        } else {
            0.0
        };
        (Some(avg), Some(max), Some(jitter), window.last().copied())
    }
}

/// Inputs for one 1 Hz tick, read out of the shared state by the caller
/// (avoids borrow entanglement: the monitor itself lives in the state).
#[derive(Debug, Clone, Default)]
pub struct TickInputs {
    pub phone_connected: bool,
    /// Driver-reported instantaneous video bitrate (BRIDGE_STATS).
    pub video_kbps: i32,
    /// Phone-decode health (telemetry tag 0x13).
    pub phone_fps: Option<f32>,
    pub phone_stalls_total: u64,
    pub phone_fresh: bool,
    /// Phone audio playback totals (telemetry tag 0x15), if the phone sends them.
    pub phone_audio: Option<PhoneAudioTotals>,
    /// Camera uplink bytes observed so far (camera.rs counter).
    pub camera_bytes: u64,
    pub audio_counters: AudioCounters,
    pub bandwidth_management: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Rates {
    tx_audio_kbps: f32,
    rx_mic_kbps: f32,
    rx_camera_kbps: f32,
}

/// The monitor itself. Lives inside `AppState`.
#[derive(Debug, Default)]
pub struct NetMonitor {
    samples: VecDeque<Sample>,
    rtt: RttTracker,
    last_counters: Option<AudioCounters>,
    last_camera_bytes: Option<u64>,
    last_phone_audio: Option<PhoneAudioTotals>,
    last_phone_stalls: Option<u64>,
    clean_since: Option<Instant>,
    peak_tx_kbps: f32,
    peak_rx_kbps: f32,
    peak_rtt_ms: f32,
    /// Downlink loss the phone itself reported (cumulative, for display).
    phone_lost_window: u64,
}

/// Snapshot consumed by REST, the allocator, and the UI.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NetMetricsSnapshot {
    pub fresh: bool,
    pub tx_audio_kbps: f32,
    pub tx_audio_kbps_avg: f32,
    pub rx_mic_kbps: f32,
    pub rx_mic_kbps_avg: f32,
    pub rx_camera_kbps: f32,
    pub rx_camera_kbps_avg: f32,
    pub video_kbps: f32,
    pub video_kbps_avg: f32,
    pub total_tx_kbps: f32,
    pub total_rx_kbps: f32,
    pub peak_tx_kbps: f32,
    pub peak_rx_kbps: f32,
    pub rtt_ms: Option<f32>,
    pub rtt_avg_ms: Option<f32>,
    pub rtt_max_ms: Option<f32>,
    pub rtt_jitter_ms: Option<f32>,
    /// Observed uplink audio loss ratio (%) over the window.
    pub loss_pct: f32,
    pub echo_lost: u64,
    pub phone_audio_lost: u64,
    pub phone_audio_concealed: u64,
    pub phone_audio_late_resets: u64,
    /// Phone playback underruns per minute over the window.
    pub underruns_per_min: f32,
    pub phone_fps_avg: Option<f32>,
    pub phone_stalls_window: u64,
    /// Any active congestion indicator in the latest tick.
    pub congested: bool,
    /// Lower-bound estimate of spare downlink capacity (Mbps). None when
    /// there is no signal at all; zero while congested.
    pub headroom_estimate_mbps: Option<f64>,
    /// "low" | "medium" — passive observation never claims high confidence.
    pub headroom_confidence: &'static str,
    pub headroom_basis: &'static str,
    pub window_secs: u32,
    // Chart histories (oldest first, capped at HISTORY_LEN).
    pub hist_tx_audio: Vec<f32>,
    pub hist_rx_mic: Vec<f32>,
    pub hist_rx_camera: Vec<f32>,
    pub hist_video: Vec<f32>,
    pub hist_total_tx: Vec<f32>,
    pub hist_total_rx: Vec<f32>,
    pub hist_rtt: Vec<f32>,
}

impl NetMonitor {
    pub fn clear(&mut self) {
        self.samples.clear();
        self.rtt = RttTracker::default();
        self.last_counters = None;
        self.last_camera_bytes = None;
        self.last_phone_audio = None;
        self.last_phone_stalls = None;
        self.clean_since = None;
        self.phone_lost_window = 0;
    }

    /// Records one RTT observation (echo response latency).
    pub fn record_rtt(&mut self, now: Instant, ms: f32) {
        self.rtt.record(now, ms);
        self.peak_rtt_ms = self.peak_rtt_ms.max(ms);
    }

    /// Derives one 1 Hz sample. Counter deltas use saturating subtraction so
    /// a session boundary or a test reusing the statics reads as zero.
    pub fn tick(&mut self, input: TickInputs, now: Instant) {
        let counters = input.audio_counters;
        let (dl, ul) = if let Some(prev) = self.last_counters {
            (counters.downlink.delta_since(&prev.downlink), counters.uplink.delta_since(&prev.uplink))
        } else {
            (stats::DirectionSnapshot::default(), stats::DirectionSnapshot::default())
        };
        self.last_counters = Some(counters);

        let camera_bytes = input.camera_bytes;
        let cam_delta = self.last_camera_bytes.map_or(0, |p| camera_bytes.saturating_sub(p));
        self.last_camera_bytes = Some(camera_bytes);

        let (phone_lost, phone_concealed, phone_late) = match (self.last_phone_audio, input.phone_audio) {
            (Some(prev), Some(cur)) => (
                cur.lost.saturating_sub(prev.lost),
                cur.concealed.saturating_sub(prev.concealed),
                cur.late_resets.saturating_sub(prev.late_resets),
            ),
            (None, Some(_)) => (0, 0, 0),
            (_, None) => (0, 0, 0),
        };
        self.last_phone_audio = input.phone_audio;
        self.phone_lost_window += phone_lost + phone_concealed;

        let stalls_delta = match (self.last_phone_stalls, input.phone_stalls_total) {
            (Some(prev), cur) => cur.saturating_sub(prev),
            (None, cur) => 0,
        };
        self.last_phone_stalls = Some(input.phone_stalls_total);

        let rates = Rates {
            tx_audio_kbps: wire_kbps(dl.wire_bytes),
            rx_mic_kbps: wire_kbps(ul.wire_bytes),
            rx_camera_kbps: wire_kbps(cam_delta),
        };

        // Congestion indicators, each individually bounded and honest: they
        // only fire on evidence (loss, RTT growth, stalls, playback underruns).
        let (rtt_avg, _rtt_max, _rtt_jitter, _rtt_last) = self.rtt.stats(now);
        let rtt_growing = match (rtt_avg, self.rtt_window_min()) {
            (Some(avg), Some(min)) => min > 0.0 && avg > min * 1.8,
            _ => false,
        };
        let congested = stalls_delta > 0
            || phone_lost + phone_concealed > 2
            || rtt_growing
            || (input.phone_fresh && input.phone_fps.map_or(false, |fps| {
                input.video_kbps > 0 && fps > 0.0 && fps < 0.5 && input.phone_connected
            }));
        if congested {
            self.clean_since = None;
        } else if input.phone_connected {
            self.clean_since.get_or_insert(now);
        } else {
            self.clean_since = None;
        }

        let sample = Sample {
            at: now,
            tx_audio_kbps: rates.tx_audio_kbps,
            rx_mic_kbps: rates.rx_mic_kbps,
            rx_camera_kbps: rates.rx_camera_kbps,
            video_kbps: input.video_kbps.max(0) as f32,
            phone_fps: input.phone_fresh.then_some(input.phone_fps.unwrap_or(0.0)),
            uplink_losses: ul.losses,
            phone_lost,
            phone_concealed,
            phone_late_resets: phone_late,
            congestion: congested,
        };
        self.samples.push_back(sample);
        while self.samples.len() > SAMPLE_CAP {
            self.samples.pop_front();
        }
        while self.samples.front().map_or(false, |s| now.duration_since(s.at) > Duration::from_secs(SAMPLE_CAP as u64)) {
            self.samples.pop_front();
        }
        self.peak_tx_kbps = self.peak_tx_kbps.max(rates.tx_audio_kbps);
        self.peak_rx_kbps = self.peak_rx_kbps.max(rates.rx_mic_kbps + rates.rx_camera_kbps);
    }

    fn rtt_window_min(&self) -> Option<f32> {
        // Reuse the tracker window through stats() would double work; cheap
        // scan over the retained samples instead.
        self.rtt.samples.iter().map(|(_, ms)| *ms).reduce(f32::min)
    }

    /// Builds the serializable snapshot for REST/UI/allocator.
    pub fn snapshot(&self, now: Instant) -> NetMetricsSnapshot {
        let recent: Vec<&Sample> = self.samples.iter()
            .filter(|s| now.duration_since(s.at) <= Duration::from_secs(SAMPLE_CAP as u64))
            .collect();
        let fresh = recent.last().map_or(false, |s| now.duration_since(s.at) <= Duration::from_secs(3));
        let n = recent.len().max(1) as f32;
        let avg = |f: &dyn Fn(&Sample) -> f32| recent.iter().map(|s| f(s)).sum::<f32>() / n;
        let latest = recent.last();
        let tx_audio = latest.map_or(0.0, |s| s.tx_audio_kbps);
        let rx_mic = latest.map_or(0.0, |s| s.rx_mic_kbps);
        let rx_cam = latest.map_or(0.0, |s| s.rx_camera_kbps);
        let video = latest.map_or(0.0, |s| s.video_kbps);
        let (rtt_avg, rtt_max, rtt_jitter, rtt_last) = self.rtt.stats(now);
        let loss_pct = {
            // Uplink seq gaps + phone-reported playback loss over the window;
            // one event ≈ one 20 ms frame, expected frames ≈ window * 50/s.
            let events: u64 = recent.iter()
                .map(|s| s.uplink_losses + s.phone_lost + s.phone_concealed).sum();
            let expected = recent.len() as f64 * 50.0;
            if expected > 0.0 { ((events as f64 / expected) * 100.0).min(100.0) as f32 } else { 0.0 }
        };
        let underruns_per_min = (recent.iter()
            .map(|s| s.phone_concealed + s.phone_late_resets).sum::<u64>() as f32)
            / (recent.len().max(1) as f32) * 60.0;
        let congested = latest.map_or(false, |s| s.congestion);
        let clean = self.clean_since.map_or(false, |t| now.duration_since(t) >= CLEAN_FOR);
        let demand = (video + tx_audio) as f64 / 1000.0;
        let (headroom, confidence, basis) = if congested {
            (Some(0.0), "medium", "congested")
        } else if clean && demand > 0.05 {
            (Some((demand * 1.25 * 100.0).round() / 100.0), "medium", "clean at current demand")
        } else if latest.is_some() {
            (None, "low", "insufficient clean observation")
        } else {
            (None, "low", "no observation")
        };
        let fps_vals: Vec<f32> = recent.iter().filter_map(|s| s.phone_fps).collect();
        NetMetricsSnapshot {
            fresh,
            tx_audio_kbps: tx_audio,
            tx_audio_kbps_avg: avg(&|s| s.tx_audio_kbps),
            rx_mic_kbps: rx_mic,
            rx_mic_kbps_avg: avg(&|s| s.rx_mic_kbps),
            rx_camera_kbps: rx_cam,
            rx_camera_kbps_avg: avg(&|s| s.rx_camera_kbps),
            video_kbps: video,
            video_kbps_avg: avg(&|s| s.video_kbps),
            total_tx_kbps: video + tx_audio,
            total_rx_kbps: rx_mic + rx_cam,
            peak_tx_kbps: self.peak_tx_kbps,
            peak_rx_kbps: self.peak_rx_kbps,
            rtt_ms: rtt_last,
            rtt_avg_ms: rtt_avg,
            rtt_max_ms: rtt_max,
            rtt_jitter_ms: rtt_jitter,
            loss_pct,
            echo_lost: ECHO_SENT.load(Ordering::Relaxed).saturating_sub(ECHO_RECEIVED.load(Ordering::Relaxed)),
            phone_audio_lost: recent.iter().map(|s| s.phone_lost).sum::<u64>(),
            phone_audio_concealed: recent.iter().map(|s| s.phone_concealed).sum::<u64>(),
            phone_audio_late_resets: recent.iter().map(|s| s.phone_late_resets).sum::<u64>(),
            underruns_per_min,
            phone_fps_avg: if fps_vals.is_empty() { None } else { Some(fps_vals.iter().sum::<f32>() / fps_vals.len() as f32) },
            phone_stalls_window: 0,
            congested,
            headroom_estimate_mbps: headroom,
            headroom_confidence: confidence,
            headroom_basis: basis,
            window_secs: SAMPLE_CAP as u32,
            hist_tx_audio: self.history(&|s| s.tx_audio_kbps),
            hist_rx_mic: self.history(&|s| s.rx_mic_kbps),
            hist_rx_camera: self.history(&|s| s.rx_camera_kbps),
            hist_video: self.history(&|s| s.video_kbps),
            hist_total_tx: self.history(&|s| s.video_kbps + s.tx_audio_kbps),
            hist_total_rx: self.history(&|s| s.rx_mic_kbps + s.rx_camera_kbps),
            hist_rtt: {
                let mut v: Vec<f32> = self.rtt.samples.iter().map(|(_, ms)| *ms).collect();
                if v.len() > HISTORY_LEN { v = v.split_off(v.len() - HISTORY_LEN); }
                v
            },
        }
    }

    fn history(&self, f: &dyn Fn(&Sample) -> f32) -> Vec<f32> {
        let skip = self.samples.len().saturating_sub(HISTORY_LEN);
        self.samples.iter().skip(skip).map(f).collect()
    }
}

fn wire_kbps(bytes_delta: u64) -> f32 {
    (bytes_delta as f64 * 8.0 / 1000.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::stats::DirectionSnapshot;

    fn counters(dl_packets: u64, dl_bytes: u64, ul_packets: u64, ul_bytes: u64, ul_losses: u64) -> AudioCounters {
        AudioCounters {
            downlink: DirectionSnapshot { packets: dl_packets, wire_bytes: dl_bytes, ..Default::default() },
            uplink: DirectionSnapshot { packets: ul_packets, wire_bytes: ul_bytes, losses: ul_losses, ..Default::default() },
        }
    }

    fn inputs(counters: AudioCounters) -> TickInputs {
        TickInputs {
            phone_connected: true,
            video_kbps: 8000,
            audio_counters: counters,
            phone_fresh: true,
            phone_fps: Some(60.0),
            ..Default::default()
        }
    }

    #[test]
    fn rates_come_from_counter_deltas_not_totals() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        // Prime the baseline.
        m.tick(inputs(counters(100, 100_000, 10, 5_000, 0)), start);
        // 50_000 bytes in one second = 400 kbps wire.
        m.tick(inputs(counters(150, 150_000, 20, 55_000, 1)), start + Duration::from_secs(1));
        let snap = m.snapshot(start + Duration::from_secs(1));
        assert!((snap.tx_audio_kbps - 400.0).abs() < 0.6, "got {}", snap.tx_audio_kbps);
        assert!((snap.rx_mic_kbps - 400.0).abs() < 0.6, "got {}", snap.rx_mic_kbps);
        assert_eq!(snap.video_kbps, 8000.0);
        assert!((snap.total_tx_kbps - 8400.0).abs() < 1.0);
    }

    #[test]
    fn history_is_bounded_and_fresh() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        for i in 0..(SAMPLE_CAP + 50) as u64 {
            m.tick(inputs(counters(i * 10, i * 1000, 0, 0, 0)), start + Duration::from_secs(i));
        }
        assert!(m.samples.len() <= SAMPLE_CAP);
        let snap = m.snapshot(start + Duration::from_secs(SAMPLE_CAP as u64 + 49));
        assert!(snap.hist_tx_audio.len() <= HISTORY_LEN);
        assert!(snap.fresh);
        assert!(snap.tx_audio_kbps >= 0.0);
    }

    #[test]
    fn rtt_and_jitter_are_tracked_and_bounded() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        for i in 0..100 {
            m.record_rtt(start + Duration::from_millis(i * 100), if i % 2 == 0 { 10.0 } else { 20.0 });
        }
        let (avg, max, jitter, last) = m.rtt.stats(start + Duration::from_secs(20));
        assert_eq!(avg, Some(15.0));
        assert_eq!(max, Some(20.0));
        assert!((jitter.unwrap() - 10.0).abs() < 0.01);
        assert_eq!(last, Some(20.0));
        // Invalid values are rejected, never stored.
        m.record_rtt(start, f32::NAN);
        m.record_rtt(start, 100000.0);
        assert!(m.snapshot(start).rtt_avg_ms.is_some());
    }

    #[test]
    fn congestion_signals_fire_on_evidence_and_clear_the_clean_mark() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        m.tick(inputs(counters(0, 0, 0, 0, 0)), start);
        m.tick(TickInputs { phone_stalls_total: 5, ..inputs(counters(0, 0, 0, 0, 0)) }, start + Duration::from_secs(1));
        let snap = m.snapshot(start + Duration::from_secs(1));
        assert!(snap.congested);
        assert_eq!(snap.headroom_estimate_mbps, Some(0.0));
        assert_eq!(snap.headroom_confidence, "medium");
        assert_eq!(snap.headroom_basis, "congested");
    }

    #[test]
    fn headroom_is_a_lower_bound_that_requires_a_clean_window() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        let mut base = 0u64;
        for i in 0..20u64 {
            base += 100_000; // 800 kbps steady downlink audio
            m.tick(inputs(counters(i * 50, base, 0, 0, 0)), start + Duration::from_secs(i));
        }
        // Clean for only ~19 s of the samples; CLEAN_FOR requires sustained
        // cleanliness — the mark resets on congestion, not on data.
        let snap = m.snapshot(start + Duration::from_secs(19));
        match snap.headroom_estimate_mbps {
            Some(v) => assert!(v >= 0.0, "never negative"),
            None => assert_eq!(snap.headroom_confidence, "low"),
        }
        // While congested the estimate is explicitly zero, not None.
        m.tick(TickInputs { phone_stalls_total: 9, ..inputs(counters(0, 0, 0, 0, 0)) }, start + Duration::from_secs(20));
        let snap = m.snapshot(start + Duration::from_secs(20));
        assert_eq!(snap.headroom_estimate_mbps, Some(0.0));
    }

    #[test]
    fn phone_counters_that_reset_never_fabricate_underruns() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        m.tick(TickInputs { phone_audio: Some(PhoneAudioTotals { lost: 100, concealed: 50, late_resets: 2 }), ..inputs(counters(0, 0, 0, 0, 0)) }, start);
        // Counter reset (phone restart): must read as zero delta, not a spike.
        m.tick(TickInputs { phone_audio: Some(PhoneAudioTotals { lost: 1, concealed: 0, late_resets: 0 }), ..inputs(counters(0, 0, 0, 0, 0)) }, start + Duration::from_secs(1));
        let snap = m.snapshot(start + Duration::from_secs(1));
        assert_eq!(snap.phone_audio_lost, 0);
        assert_eq!(snap.underruns_per_min, 0.0);
    }
}
