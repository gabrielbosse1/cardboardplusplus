//! Continuous network-health monitor: a background authority that watches
//! every stream the bridge carries and maintains bounded rolling statistics.
//! Data starts flowing the moment the bridge starts, with no user action.
//!
//! Measurement honesty (the monitor never invents capacity):
//! - Bitrates here are *observed delivered throughput* of the streams this
//!   bridge actually carries, not link speed and not configured bandwidth.
//!   Rates divide counter deltas by the real interval between ticks, so a
//!   late tick does not inflate them.
//! - Missing data stays missing: the first tick after a (re)start, a counter
//!   that moved backwards, an interval outside 0.2–10 s, or a stream with no
//!   source yields `None`, never a fabricated zero. Charts show gaps.
//! - RTT comes from small (9-byte) echo probes the phone answers, paced at
//!   2 s; jitter is the mean absolute delta of consecutive RTT samples
//!   (RFC 3550-style smoothing is not applied). RTT history is binned on the
//!   same 1 s axis as the other series, so a probe gap is a chart gap.
//! - Loss is counted per direction against the packets that were actually
//!   sent/expected in the window: uplink = sequence gaps over received +
//!   missing microphone packets; downlink = packets the phone reports lost
//!   over packets the bridge sent. No traffic = unknown, not 0 %.
//! - "Headroom" is only ever reported as a lower bound: when the downlink
//!   has been clean at the current demand for a while, capacity is at least
//!   that demand; while congestion signals are present the estimate is zero.
//!   The confidence never claims "high" because passive observation cannot
//!   measure an idle link's maximum capacity.
use crate::audio::stats::AudioCounters;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Retention window in seconds (one sample per tick, nominally 1 Hz).
const WINDOW_SECS: u64 = 300;
/// Hard cap on retained samples whatever the tick rate.
const SAMPLE_CAP: usize = 600;
/// Chart histories: this many 1-second bins ending now.
pub const HISTORY_LEN: usize = 120;
/// RTT statistics window.
const RTT_WINDOW: Duration = Duration::from_secs(60);
/// How long the downlink must stay congestion-free before the headroom
/// lower bound is raised above zero.
const CLEAN_FOR: Duration = Duration::from_secs(15);
/// Tick intervals outside this range carry no usable rate.
const MIN_INTERVAL_S: f64 = 0.2;
const MAX_INTERVAL_S: f64 = 10.0;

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

/// One tick's observation. `None` = no data for that quantity.
#[derive(Debug, Clone)]
struct Sample {
    at: Instant,
    /// Seconds since the previous tick when that interval was usable.
    interval_s: Option<f64>,
    tx_audio_kbps: Option<f32>,
    rx_mic_kbps: Option<f32>,
    rx_camera_kbps: Option<f32>,
    video_kbps: Option<f32>,
    budget_kbps: Option<f32>,
    phone_fps: Option<f32>,
    rtt_ms: Option<f32>,
    jitter_ms: Option<f32>,
    dl_packets: u64,
    ul_packets: u64,
    ul_losses: u64,
    ul_dropped: u64,
    restarts: u64,
    /// Phone receiver reports for this tick (None = no report delta).
    phone_lost: Option<u64>,
    phone_concealed: Option<u64>,
    phone_late_resets: Option<u64>,
    /// Concealed + late-reset events (both reported) = playback underruns.
    phone_underruns: Option<u64>,
    phone_stalls: Option<u64>,
    congestion: bool,
}

/// RTT tracker: bounded samples + jitter.
#[derive(Debug, Default)]
struct RttTracker {
    samples: VecDeque<(Instant, f32)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct RttStats {
    avg: Option<f32>,
    min: Option<f32>,
    max: Option<f32>,
    jitter: Option<f32>,
    last: Option<f32>,
}

impl RttTracker {
    const CAP: usize = 120;
    fn record(&mut self, now: Instant, ms: f32) -> bool {
        if !ms.is_finite() || !(0.0..=5000.0).contains(&ms) {
            return false;
        }
        self.samples.push_back((now, ms));
        while self.samples.len() > Self::CAP {
            self.samples.pop_front();
        }
        while self.samples.front().map_or(false, |(at, _)| now.saturating_duration_since(*at) > RTT_WINDOW * 2) {
            self.samples.pop_front();
        }
        true
    }
    fn stats(&self, now: Instant) -> RttStats {
        let window: Vec<f32> = self
            .samples
            .iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= RTT_WINDOW)
            .map(|(_, ms)| *ms)
            .collect();
        if window.is_empty() {
            return RttStats::default();
        }
        let avg = window.iter().sum::<f32>() / window.len() as f32;
        let jitter = if window.len() > 1 {
            Some(window.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f32>() / (window.len() - 1) as f32)
        } else {
            None
        };
        RttStats {
            avg: Some(avg),
            min: window.iter().copied().reduce(f32::min),
            max: window.iter().copied().reduce(f32::max),
            jitter,
            last: window.last().copied(),
        }
    }
}

/// Inputs for one tick, read out of the shared state by the caller (avoids
/// borrow entanglement: the monitor itself lives in the state).
#[derive(Debug, Clone, Default)]
pub struct TickInputs {
    pub phone_connected: bool,
    /// Driver-reported encoder output bitrate (BRIDGE_STATS); None while
    /// the driver reports nothing.
    pub video_kbps: Option<i32>,
    /// Video bitrate the bandwidth manager currently allows (None when the
    /// manager is off or not driving a stream).
    pub video_budget_kbps: Option<i32>,
    /// Phone-decode health (telemetry tag 0x13).
    pub phone_fps: Option<f32>,
    pub phone_stalls_total: Option<u64>,
    pub phone_fresh: bool,
    /// Phone audio playback totals (telemetry tag 0x15), if the phone sends them.
    pub phone_audio: Option<PhoneAudioTotals>,
    /// Camera uplink bytes observed so far (camera.rs counter).
    pub camera_bytes: u64,
    pub audio_counters: AudioCounters,
    pub bandwidth_management: bool,
}

/// The monitor itself. Lives inside `AppState`.
#[derive(Debug, Default)]
pub struct NetMonitor {
    samples: VecDeque<Sample>,
    rtt: RttTracker,
    /// RTT probes answered since the previous tick (binned into it).
    pending_rtt: Option<f32>,
    last_tick: Option<Instant>,
    last_counters: Option<AudioCounters>,
    last_camera_bytes: Option<u64>,
    last_phone_audio: Option<PhoneAudioTotals>,
    last_phone_stalls: Option<u64>,
    clean_since: Option<Instant>,
}

/// Snapshot consumed by REST, the allocator, and the UI. `Option` fields
/// are `null` in JSON when there is no data.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NetMetricsSnapshot {
    pub fresh: bool,
    pub tx_audio_kbps: Option<f32>,
    pub tx_audio_kbps_avg: Option<f32>,
    pub rx_mic_kbps: Option<f32>,
    pub rx_mic_kbps_avg: Option<f32>,
    pub rx_camera_kbps: Option<f32>,
    pub rx_camera_kbps_avg: Option<f32>,
    pub video_kbps: Option<f32>,
    pub video_kbps_avg: Option<f32>,
    pub video_budget_kbps: Option<f32>,
    pub total_tx_kbps: Option<f32>,
    pub total_rx_kbps: Option<f32>,
    /// Highest per-tick totals within the retention window.
    pub peak_tx_kbps: Option<f32>,
    pub peak_rx_kbps: Option<f32>,
    pub rtt_ms: Option<f32>,
    pub rtt_avg_ms: Option<f32>,
    pub rtt_min_ms: Option<f32>,
    pub rtt_max_ms: Option<f32>,
    pub rtt_jitter_ms: Option<f32>,
    /// Allocator input: worst known loss ratio (%), 0 without evidence.
    pub loss_pct: f32,
    /// Microphone uplink loss (%) over the window; None without traffic.
    pub uplink_loss_pct: Option<f32>,
    /// Downlink audio loss (%) the phone reported over packets sent.
    pub downlink_loss_pct: Option<f32>,
    pub echo_lost: u64,
    pub phone_audio_lost: u64,
    pub phone_audio_concealed: u64,
    pub phone_audio_late_resets: u64,
    /// Allocator input: phone playback underruns per minute, 0 without
    /// reports.
    pub underruns_per_min: f32,
    /// Underruns per minute when the phone reported any, else None.
    pub underruns_per_min_known: Option<f32>,
    pub phone_fps_avg: Option<f32>,
    pub phone_stalls_window: u64,
    /// Capture/stream reopens (both audio directions) in the window.
    pub audio_restarts_window: u64,
    /// Microphone frames dropped by the virtual-mic sink in the window.
    pub mic_frames_dropped_window: u64,
    /// Any active congestion indicator in the latest tick.
    pub congested: bool,
    /// Lower-bound estimate of spare downlink capacity (Mbps). None when
    /// there is no signal at all; zero while congested.
    pub headroom_estimate_mbps: Option<f64>,
    /// "low" | "medium" — passive observation never claims high confidence.
    pub headroom_confidence: &'static str,
    pub headroom_basis: &'static str,
    /// Seconds of data the window statistics cover.
    pub window_secs: u32,
    /// Chart histories: `HISTORY_LEN` one-second bins, oldest first, the
    /// last bin ending now; `None` = no data in that second.
    pub hist_tx_audio: Vec<Option<f32>>,
    pub hist_rx_mic: Vec<Option<f32>>,
    pub hist_rx_camera: Vec<Option<f32>>,
    pub hist_video: Vec<Option<f32>>,
    pub hist_budget: Vec<Option<f32>>,
    pub hist_total_tx: Vec<Option<f32>>,
    pub hist_total_rx: Vec<Option<f32>>,
    pub hist_rtt: Vec<Option<f32>>,
    pub hist_jitter: Vec<Option<f32>>,
    pub hist_loss_events: Vec<Option<f32>>,
    pub hist_underruns: Vec<Option<f32>>,
    pub hist_fps: Vec<Option<f32>>,
    pub hist_stalls: Vec<Option<f32>>,
}

fn add(a: Option<f32>, b: Option<f32>) -> Option<f32> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
    }
}

fn delta(prev: Option<u64>, cur: Option<u64>) -> Option<u64> {
    match (prev, cur) {
        // A counter that moved backwards is a reset (phone/app restart):
        // no data for this tick rather than a spike or a fake zero.
        (Some(p), Some(c)) if c >= p => Some(c - p),
        _ => None,
    }
}

fn finite_nonneg(v: f64) -> Option<f32> {
    (v.is_finite() && v >= 0.0).then_some(v as f32)
}

impl NetMonitor {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Records one RTT observation (echo response latency).
    pub fn record_rtt(&mut self, now: Instant, ms: f32) {
        if self.rtt.record(now, ms) {
            self.pending_rtt = Some(ms);
        }
    }

    /// Derives one sample from counter deltas over the real interval.
    pub fn tick(&mut self, input: TickInputs, now: Instant) {
        let interval_s = self
            .last_tick
            .map(|t| now.saturating_duration_since(t).as_secs_f64())
            .filter(|dt| (MIN_INTERVAL_S..=MAX_INTERVAL_S).contains(dt));
        self.last_tick = Some(now);

        let counters = input.audio_counters;
        let prev = self.last_counters.replace(counters);
        let rate = |bytes: Option<u64>| -> Option<f32> {
            let dt = interval_s?;
            finite_nonneg(bytes? as f64 * 8.0 / 1000.0 / dt)
        };
        let dl_bytes = delta(prev.map(|p| p.downlink.wire_bytes), Some(counters.downlink.wire_bytes));
        let ul_bytes = delta(prev.map(|p| p.uplink.wire_bytes), Some(counters.uplink.wire_bytes));
        let cam_bytes = delta(self.last_camera_bytes.replace(input.camera_bytes), Some(input.camera_bytes));
        let (dl, ul) = match prev {
            Some(p) => (counters.downlink.delta_since(&p.downlink), counters.uplink.delta_since(&p.uplink)),
            None => Default::default(),
        };

        let phone_now = input.phone_audio;
        let phone_prev = std::mem::replace(&mut self.last_phone_audio, phone_now);
        let phone_lost = delta(phone_prev.map(|p| p.lost), phone_now.map(|c| c.lost));
        let phone_concealed = delta(phone_prev.map(|p| p.concealed), phone_now.map(|c| c.concealed));
        let phone_late = delta(phone_prev.map(|p| p.late_resets), phone_now.map(|c| c.late_resets));
        let phone_underruns = match (phone_concealed, phone_late) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
        let stalls = delta(std::mem::replace(&mut self.last_phone_stalls, input.phone_stalls_total), input.phone_stalls_total);

        let rtt_now = self.rtt.stats(now);
        let rtt_growing = match (rtt_now.avg, rtt_now.min) {
            (Some(avg), Some(min)) => min > 0.0 && avg > min * 1.8,
            _ => false,
        };
        let video_kbps = input.video_kbps.map(|v| v.max(0) as f32);
        let congested = stalls.unwrap_or(0) > 0
            || phone_lost.unwrap_or(0) + phone_concealed.unwrap_or(0) > 2
            || rtt_growing
            || (input.phone_fresh
                && input.phone_connected
                && video_kbps.unwrap_or(0.0) > 0.0
                && input.phone_fps.map_or(false, |fps| fps > 0.0 && fps < 0.5));
        if congested || !input.phone_connected {
            self.clean_since = None;
        } else {
            self.clean_since.get_or_insert(now);
        }

        let sample = Sample {
            at: now,
            interval_s,
            tx_audio_kbps: rate(dl_bytes),
            rx_mic_kbps: rate(ul_bytes),
            rx_camera_kbps: rate(cam_bytes),
            video_kbps,
            budget_kbps: input.video_budget_kbps.filter(|v| *v > 0).map(|v| v as f32),
            phone_fps: if input.phone_fresh { input.phone_fps.filter(|f| f.is_finite() && *f >= 0.0) } else { None },
            rtt_ms: self.pending_rtt.take(),
            jitter_ms: rtt_now.jitter,
            dl_packets: dl.packets,
            ul_packets: ul.packets,
            ul_losses: ul.losses,
            ul_dropped: ul.frames_dropped,
            restarts: dl.restarts + ul.restarts,
            phone_lost,
            phone_concealed,
            phone_late_resets: phone_late,
            phone_underruns,
            phone_stalls: stalls,
            congestion: congested,
        };
        self.samples.push_back(sample);
        while self.samples.len() > SAMPLE_CAP {
            self.samples.pop_front();
        }
        while self.samples.front().map_or(false, |s| now.saturating_duration_since(s.at) > Duration::from_secs(WINDOW_SECS)) {
            self.samples.pop_front();
        }
    }

    /// Builds the serializable snapshot for REST/UI/allocator.
    pub fn snapshot(&self, now: Instant) -> NetMetricsSnapshot {
        let recent: Vec<&Sample> = self
            .samples
            .iter()
            .filter(|s| now.saturating_duration_since(s.at) <= Duration::from_secs(WINDOW_SECS))
            .collect();
        let fresh = recent.last().map_or(false, |s| now.saturating_duration_since(s.at) <= Duration::from_secs(3));
        let latest = recent.last().copied();
        let avg = |f: &dyn Fn(&Sample) -> Option<f32>| -> Option<f32> {
            let vals: Vec<f32> = recent.iter().filter_map(|s| f(s)).collect();
            (!vals.is_empty()).then(|| vals.iter().sum::<f32>() / vals.len() as f32)
        };
        let peak = |f: &dyn Fn(&Sample) -> Option<f32>| recent.iter().filter_map(|s| f(s)).reduce(f32::max);
        let tx_total = |s: &Sample| add(s.video_kbps, s.tx_audio_kbps);
        let rx_total = |s: &Sample| add(s.rx_mic_kbps, s.rx_camera_kbps);
        let rtt = self.rtt.stats(now);

        let ul_losses: u64 = recent.iter().map(|s| s.ul_losses).sum();
        let ul_expected: u64 = recent.iter().map(|s| s.ul_packets + s.ul_losses).sum();
        let uplink_loss_pct = (ul_expected > 0).then(|| (ul_losses as f64 / ul_expected as f64 * 100.0) as f32);
        let reported: Vec<&&Sample> = recent.iter().filter(|s| s.phone_lost.is_some()).collect();
        let dl_sent: u64 = reported.iter().map(|s| s.dl_packets).sum();
        let dl_lost: u64 = reported.iter().map(|s| s.phone_lost.unwrap_or(0)).sum();
        let downlink_loss_pct = (dl_sent > 0).then(|| ((dl_lost as f64 / dl_sent as f64) * 100.0).min(100.0) as f32);
        let loss_pct = uplink_loss_pct.into_iter().chain(downlink_loss_pct).reduce(f32::max).unwrap_or(0.0);

        let underrun_samples: Vec<&&Sample> = recent.iter().filter(|s| s.phone_underruns.is_some()).collect();
        let underrun_secs: f64 = underrun_samples.iter().filter_map(|s| s.interval_s).sum();
        let underruns_per_min_known = (underrun_secs > 0.0).then(|| {
            let n: u64 = underrun_samples.iter().filter(|s| s.interval_s.is_some()).map(|s| s.phone_underruns.unwrap_or(0)).sum();
            (n as f64 / (underrun_secs / 60.0)) as f32
        });

        let congested = latest.map_or(false, |s| s.congestion);
        let clean = self.clean_since.map_or(false, |t| now.saturating_duration_since(t) >= CLEAN_FOR);
        let demand = latest.and_then(tx_total).unwrap_or(0.0) as f64 / 1000.0;
        let (headroom, confidence, basis) = if congested {
            (Some(0.0), "medium", "congested")
        } else if clean && demand > 0.05 {
            (Some((demand * 1.25 * 100.0).round() / 100.0), "medium", "clean at current demand")
        } else if latest.is_some() {
            (None, "low", "insufficient clean observation")
        } else {
            (None, "low", "no observation")
        };
        let window_secs = (recent.iter().filter_map(|s| s.interval_s).sum::<f64>().round() as u64).min(WINDOW_SECS) as u32;
        let sum_opt = |f: &dyn Fn(&Sample) -> Option<u64>| recent.iter().filter_map(|s| f(s)).sum::<u64>();
        NetMetricsSnapshot {
            fresh,
            tx_audio_kbps: latest.and_then(|s| s.tx_audio_kbps),
            tx_audio_kbps_avg: avg(&|s| s.tx_audio_kbps),
            rx_mic_kbps: latest.and_then(|s| s.rx_mic_kbps),
            rx_mic_kbps_avg: avg(&|s| s.rx_mic_kbps),
            rx_camera_kbps: latest.and_then(|s| s.rx_camera_kbps),
            rx_camera_kbps_avg: avg(&|s| s.rx_camera_kbps),
            video_kbps: latest.and_then(|s| s.video_kbps),
            video_kbps_avg: avg(&|s| s.video_kbps),
            video_budget_kbps: latest.and_then(|s| s.budget_kbps),
            total_tx_kbps: latest.and_then(tx_total),
            total_rx_kbps: latest.and_then(rx_total),
            peak_tx_kbps: peak(&tx_total),
            peak_rx_kbps: peak(&rx_total),
            rtt_ms: rtt.last,
            rtt_avg_ms: rtt.avg,
            rtt_min_ms: rtt.min,
            rtt_max_ms: rtt.max,
            rtt_jitter_ms: rtt.jitter,
            loss_pct,
            uplink_loss_pct,
            downlink_loss_pct,
            echo_lost: ECHO_SENT.load(Ordering::Relaxed).saturating_sub(ECHO_RECEIVED.load(Ordering::Relaxed)),
            phone_audio_lost: dl_lost,
            phone_audio_concealed: sum_opt(&|s| s.phone_concealed),
            phone_audio_late_resets: sum_opt(&|s| s.phone_late_resets),
            underruns_per_min: underruns_per_min_known.unwrap_or(0.0),
            underruns_per_min_known,
            phone_fps_avg: avg(&|s| s.phone_fps),
            phone_stalls_window: sum_opt(&|s| s.phone_stalls),
            audio_restarts_window: recent.iter().map(|s| s.restarts).sum(),
            mic_frames_dropped_window: recent.iter().map(|s| s.ul_dropped).sum(),
            congested,
            headroom_estimate_mbps: headroom,
            headroom_confidence: confidence,
            headroom_basis: basis,
            window_secs,
            hist_tx_audio: self.history(now, &|s| s.tx_audio_kbps),
            hist_rx_mic: self.history(now, &|s| s.rx_mic_kbps),
            hist_rx_camera: self.history(now, &|s| s.rx_camera_kbps),
            hist_video: self.history(now, &|s| s.video_kbps),
            hist_budget: self.history(now, &|s| s.budget_kbps),
            hist_total_tx: self.history(now, &tx_total),
            hist_total_rx: self.history(now, &rx_total),
            hist_rtt: self.history(now, &|s| s.rtt_ms),
            hist_jitter: self.history(now, &|s| s.jitter_ms),
            hist_loss_events: self.history(now, &|s| {
                let ul = (s.ul_packets + s.ul_losses > 0).then_some(s.ul_losses);
                match (ul, s.phone_lost) {
                    (None, None) => None,
                    (a, b) => Some((a.unwrap_or(0) + b.unwrap_or(0)) as f32),
                }
            }),
            hist_underruns: self.history(now, &|s| s.phone_underruns.map(|v| v as f32)),
            hist_fps: self.history(now, &|s| s.phone_fps),
            hist_stalls: self.history(now, &|s| s.phone_stalls.map(|v| v as f32)),
        }
    }

    /// `HISTORY_LEN` one-second bins ending at `now`; a later sample in
    /// the same bin replaces an earlier one; empty bins are `None`.
    fn history(&self, now: Instant, f: &dyn Fn(&Sample) -> Option<f32>) -> Vec<Option<f32>> {
        let mut bins = vec![None; HISTORY_LEN];
        for s in &self.samples {
            let age = now.saturating_duration_since(s.at).as_secs() as usize;
            if age < HISTORY_LEN {
                if let Some(v) = f(s).filter(|v| v.is_finite() && *v >= 0.0) {
                    bins[HISTORY_LEN - 1 - age] = Some(v);
                }
            }
        }
        bins
    }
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
            video_kbps: Some(8000),
            audio_counters: counters,
            phone_fresh: true,
            phone_fps: Some(60.0),
            phone_stalls_total: Some(0),
            ..Default::default()
        }
    }

    fn secs(start: Instant, s: f64) -> Instant {
        start + Duration::from_secs_f64(s)
    }

    #[test]
    fn rates_come_from_counter_deltas_over_the_real_interval() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        m.tick(inputs(counters(100, 100_000, 10, 5_000, 0)), start);
        // 50_000 bytes in one second = 400 kbps (bits, not bytes).
        m.tick(inputs(counters(150, 150_000, 20, 55_000, 0)), secs(start, 1.0));
        let snap = m.snapshot(secs(start, 1.0));
        assert!((snap.tx_audio_kbps.unwrap() - 400.0).abs() < 0.01);
        assert!((snap.rx_mic_kbps.unwrap() - 400.0).abs() < 0.01);
        assert_eq!(snap.video_kbps, Some(8000.0));
        assert!((snap.total_tx_kbps.unwrap() - 8400.0).abs() < 0.01);
        // A late tick (2 s) carrying the same bytes is half the rate.
        m.tick(inputs(counters(200, 200_000, 20, 55_000, 0)), secs(start, 3.0));
        let snap = m.snapshot(secs(start, 3.0));
        assert!((snap.tx_audio_kbps.unwrap() - 200.0).abs() < 0.01, "{:?}", snap.tx_audio_kbps);
        assert_eq!(snap.rx_mic_kbps, Some(0.0), "zero traffic is a measured zero");
    }

    #[test]
    fn first_tick_counter_resets_and_odd_intervals_are_missing_not_zero() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        m.tick(inputs(counters(10, 10_000, 0, 0, 0)), start);
        assert_eq!(m.snapshot(start).tx_audio_kbps, None, "no baseline yet");
        m.tick(inputs(counters(5, 1_000, 0, 0, 0)), secs(start, 1.0));
        assert_eq!(m.snapshot(secs(start, 1.0)).tx_audio_kbps, None, "counter moved backwards");
        m.tick(inputs(counters(10, 6_000, 0, 0, 0)), secs(start, 31.0));
        assert_eq!(m.snapshot(secs(start, 31.0)).tx_audio_kbps, None, "30 s gap carries no rate");
        m.tick(inputs(counters(15, 11_000, 0, 0, 0)), secs(start, 32.0));
        assert!((m.snapshot(secs(start, 32.0)).tx_audio_kbps.unwrap() - 40.0).abs() < 0.01);
        let video_unknown = TickInputs { video_kbps: None, ..inputs(counters(15, 11_000, 0, 0, 0)) };
        m.tick(video_unknown, secs(start, 33.0));
        let snap = m.snapshot(secs(start, 33.0));
        assert_eq!(snap.video_kbps, None);
        assert_eq!(snap.total_tx_kbps, Some(0.0), "audio measured 0, video unknown");
    }

    #[test]
    fn histories_are_time_binned_with_gaps() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        for i in 0..10u64 {
            m.tick(inputs(counters(i, i * 1000, 0, 0, 0)), secs(start, i as f64));
        }
        // Monitor paused for 20 s, then resumes.
        for i in 30..35u64 {
            m.tick(inputs(counters(i, i * 1000, 0, 0, 0)), secs(start, i as f64));
        }
        let now = secs(start, 34.0);
        let h = m.snapshot(now).hist_tx_audio;
        assert_eq!(h.len(), HISTORY_LEN);
        let last = HISTORY_LEN - 1;
        assert!(h[last].is_some());
        assert!(h[last - 10].is_none(), "paused seconds are gaps");
        assert!(h[last - 25].is_some(), "pre-pause data stays at its time");
        assert!(h[0].is_none(), "nothing before the session");
    }

    #[test]
    fn rtt_is_binned_per_tick_and_windowed() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        for i in 0..10u64 {
            if i % 2 == 0 {
                m.record_rtt(secs(start, i as f64), 10.0 + i as f32);
            }
            m.tick(inputs(counters(0, 0, 0, 0, 0)), secs(start, i as f64));
        }
        let snap = m.snapshot(secs(start, 9.0));
        let h = &snap.hist_rtt;
        let probes = h.iter().filter(|v| v.is_some()).count();
        assert_eq!(probes, 5, "one bin per answered probe, gaps between: {h:?}");
        assert_eq!(snap.rtt_min_ms, Some(10.0));
        assert_eq!(snap.rtt_max_ms, Some(18.0));
        assert_eq!(snap.rtt_jitter_ms, Some(2.0));
        // Probes older than the RTT window no longer count.
        let later = m.snapshot(secs(start, 200.0));
        assert_eq!(later.rtt_avg_ms, None);
    }

    #[test]
    fn rtt_tracker_rejects_invalid_values() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        m.record_rtt(start, f32::NAN);
        m.record_rtt(start, f32::INFINITY);
        m.record_rtt(start, -3.0);
        m.record_rtt(start, 100_000.0);
        assert_eq!(m.snapshot(start).rtt_avg_ms, None);
    }

    #[test]
    fn loss_is_counted_against_real_traffic_per_direction() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        m.tick(inputs(counters(0, 0, 0, 0, 0)), start);
        assert_eq!(m.snapshot(start).uplink_loss_pct, None, "no mic traffic = unknown");
        // 98 received + 2 gaps over 2 s.
        m.tick(inputs(counters(0, 0, 49, 4_900, 1)), secs(start, 1.0));
        m.tick(inputs(counters(0, 0, 98, 9_800, 2)), secs(start, 2.0));
        let snap = m.snapshot(secs(start, 2.0));
        assert!((snap.uplink_loss_pct.unwrap() - 2.0).abs() < 0.001);
        assert_eq!(snap.downlink_loss_pct, None, "phone sent no reports");
        assert!((snap.loss_pct - 2.0).abs() < 0.001);
        // Downlink: 100 packets sent, phone reports 5 lost.
        let with_phone = |dl: u64, lost: u64| TickInputs {
            phone_audio: Some(PhoneAudioTotals { lost, concealed: 0, late_resets: 0 }),
            ..inputs(counters(dl, dl * 100, 98, 9_800, 2))
        };
        m.tick(with_phone(0, 0), secs(start, 3.0));
        m.tick(with_phone(100, 5), secs(start, 4.0));
        assert!((m.snapshot(secs(start, 4.0)).downlink_loss_pct.unwrap() - 5.0).abs() < 0.001);
    }

    #[test]
    fn underruns_per_minute_use_the_covered_time() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        let at = |c: u64| TickInputs { phone_audio: Some(PhoneAudioTotals { lost: 0, concealed: c, late_resets: 0 }), ..inputs(counters(0, 0, 0, 0, 0)) };
        // Ticks every 2 s for 30 s, 1 underrun each tick = 30 per minute.
        for i in 0..16u64 {
            m.tick(at(i), secs(start, i as f64 * 2.0));
        }
        let snap = m.snapshot(secs(start, 30.0));
        assert!((snap.underruns_per_min_known.unwrap() - 30.0).abs() < 0.01, "{:?}", snap.underruns_per_min_known);
        let none = NetMonitor::default().snapshot(start);
        assert_eq!(none.underruns_per_min_known, None);
        assert_eq!(none.underruns_per_min, 0.0);
    }

    #[test]
    fn phone_counters_that_reset_never_fabricate_underruns() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        m.tick(TickInputs { phone_audio: Some(PhoneAudioTotals { lost: 100, concealed: 50, late_resets: 2 }), ..inputs(counters(0, 0, 0, 0, 0)) }, start);
        m.tick(TickInputs { phone_audio: Some(PhoneAudioTotals { lost: 1, concealed: 0, late_resets: 0 }), ..inputs(counters(0, 0, 0, 0, 0)) }, secs(start, 1.0));
        let snap = m.snapshot(secs(start, 1.0));
        assert_eq!(snap.phone_audio_lost, 0);
        assert_eq!(snap.underruns_per_min, 0.0);
    }

    #[test]
    fn stalls_are_summed_over_the_window() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        for (i, total) in [0u64, 2, 2, 5, 6].iter().enumerate() {
            m.tick(TickInputs { phone_stalls_total: Some(*total), ..inputs(counters(0, 0, 0, 0, 0)) }, secs(start, i as f64));
        }
        let snap = m.snapshot(secs(start, 4.0));
        assert_eq!(snap.phone_stalls_window, 6);
        assert!(snap.congested, "a stall in the latest tick is congestion evidence");
    }

    #[test]
    fn congestion_and_headroom_lower_bound() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        let mut base = 0u64;
        for i in 0..20u64 {
            base += 100_000;
            m.tick(inputs(counters(i * 50, base, 0, 0, 0)), secs(start, i as f64));
        }
        let snap = m.snapshot(secs(start, 19.0));
        let v = snap.headroom_estimate_mbps.expect("clean for 18 s");
        assert!(v >= 8.8 * 1.0, "lower bound is at least the demand: {v}");
        m.tick(TickInputs { phone_stalls_total: Some(9), ..inputs(counters(20 * 50, base, 0, 0, 0)) }, secs(start, 20.0));
        let snap = m.snapshot(secs(start, 20.0));
        assert!(snap.congested);
        assert_eq!(snap.headroom_estimate_mbps, Some(0.0));
        assert_eq!(snap.headroom_basis, "congested");
    }

    #[test]
    fn window_expiry_peaks_and_long_sessions_stay_bounded() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        // A 1 MB burst early in the session.
        m.tick(inputs(counters(0, 0, 0, 0, 0)), start);
        m.tick(inputs(counters(1, 1_000_000, 0, 0, 0)), secs(start, 1.0));
        assert!(m.snapshot(secs(start, 1.0)).peak_tx_kbps.unwrap() > 8000.0 + 7999.0);
        let mut bytes = 1_000_000u64;
        for i in 2..10_000u64 {
            bytes += 1_000;
            m.tick(inputs(counters(i, bytes, i, i * 100, 0)), secs(start, i as f64));
        }
        assert!(m.samples.len() <= SAMPLE_CAP);
        assert!(m.rtt.samples.len() <= RttTracker::CAP);
        let snap = m.snapshot(secs(start, 9_999.0));
        assert!((snap.peak_tx_kbps.unwrap() - 8008.0).abs() < 0.01, "the old burst expired: {:?}", snap.peak_tx_kbps);
        assert!(snap.window_secs as u64 <= WINDOW_SECS);
    }

    #[test]
    fn nothing_is_ever_nan_infinite_or_negative() {
        let mut m = NetMonitor::default();
        let start = Instant::now();
        let mut seed = 12345u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 33
        };
        let mut t = 0.0f64;
        for _ in 0..2_000 {
            t += [0.0, 0.01, 0.5, 1.0, 1.0, 1.0, 3.0, 15.0][(next() % 8) as usize];
            let c = counters(next() % 1000, next() % 10_000_000, next() % 1000, next() % 1_000_000, next() % 50);
            let input = TickInputs {
                video_kbps: Some((next() % 40_000) as i32 - 100),
                phone_fps: Some([f32::NAN, -1.0, 0.0, 30.0, f32::INFINITY][(next() % 5) as usize]),
                phone_stalls_total: Some(next() % 100),
                phone_audio: Some(PhoneAudioTotals { lost: next() % 100, concealed: next() % 100, late_resets: next() % 10 }),
                ..inputs(c)
            };
            if next() % 3 == 0 {
                m.record_rtt(secs(start, t), (next() % 300) as f32);
            }
            m.tick(input, secs(start, t));
            let s = m.snapshot(secs(start, t));
            let check = |name: &str, v: Option<f32>| {
                if let Some(v) = v {
                    assert!(v.is_finite() && v >= 0.0, "{name} = {v}");
                }
            };
            for (n, v) in [
                ("tx", s.tx_audio_kbps), ("rx", s.rx_mic_kbps), ("cam", s.rx_camera_kbps), ("video", s.video_kbps),
                ("ttx", s.total_tx_kbps), ("trx", s.total_rx_kbps), ("ptx", s.peak_tx_kbps), ("rtt", s.rtt_ms),
                ("jit", s.rtt_jitter_ms), ("ul", s.uplink_loss_pct), ("dl", s.downlink_loss_pct), ("fps", s.phone_fps_avg),
                ("upm", s.underruns_per_min_known),
            ] {
                check(n, v);
            }
            assert!(s.loss_pct.is_finite() && (0.0..=100.0).contains(&s.loss_pct));
            for h in [&s.hist_tx_audio, &s.hist_total_tx, &s.hist_rtt, &s.hist_fps, &s.hist_loss_events, &s.hist_underruns] {
                assert_eq!(h.len(), HISTORY_LEN);
                for v in h.iter().flatten() {
                    assert!(v.is_finite() && *v >= 0.0);
                }
            }
        }
    }
}
