//! Passive video decoder observations, not a bandwidth or latency estimate.
//!
//! Reports are already sent by Android every two seconds; recording them does
//! not add traffic, interfere with the driver, or change encoder settings.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::net::telemetry::NetStats;

const MAX_SAMPLES: usize = 30;
const WINDOW: Duration = Duration::from_secs(60);
const STALE_AFTER: Duration = Duration::from_secs(6);

#[derive(Debug, Clone)]
struct Sample {
    received: Instant,
    phone_timestamp_ms: u64,
    fps: f32,
    stalls: u32,
    new_stalls: u32,
}

#[derive(Debug, Default)]
pub struct NetworkHealth {
    samples: VecDeque<Sample>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NetworkHealthSnapshot {
    pub fresh: bool,
    pub fps_history: Vec<f32>,
    pub fps_min: Option<f32>,
    pub fps_max: Option<f32>,
    pub fps_latest: Option<f32>,
    pub stalls_in_window: u64,
}

impl NetworkHealth {
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn record(&mut self, stats: &NetStats, now: Instant) {
        // Non-finite or impossible values cannot be rendered safely or used in
        // a future controller; UDP telemetry is untrusted input.
        if !stats.decoded_fps.is_finite() || !(0.0..=1000.0).contains(&stats.decoded_fps) {
            return;
        }
        if let Some(last) = self.samples.back() {
            if now.saturating_duration_since(last.received) > STALE_AFTER {
                self.clear();
            } else if stats.timestamp_ms <= last.phone_timestamp_ms {
                // Discard delayed/duplicate UDP reports rather than rewinding
                // the graph. A stale connection starts a new epoch above.
                return;
            }
        }
        let new_stalls = self.samples.back()
            .map(|last| stats.stalls.checked_sub(last.stalls).unwrap_or(0))
            .unwrap_or(0);
        self.samples.push_back(Sample {
            received: now,
            phone_timestamp_ms: stats.timestamp_ms,
            fps: stats.decoded_fps,
            stalls: stats.stalls,
            new_stalls,
        });
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
        while self.samples.front().map_or(false, |s| now.saturating_duration_since(s.received) > WINDOW) {
            self.samples.pop_front();
        }
    }

    pub fn snapshot(&self, now: Instant) -> NetworkHealthSnapshot {
        let fresh = self.samples.back().map_or(false, |s| {
            now.saturating_duration_since(s.received) <= STALE_AFTER
        });
        if !fresh {
            return NetworkHealthSnapshot::default();
        }
        let recent: Vec<_> = self.samples.iter()
            .filter(|s| now.saturating_duration_since(s.received) <= WINDOW)
            .collect();
        NetworkHealthSnapshot {
            fresh,
            fps_history: recent.iter().map(|s| s.fps).collect(),
            fps_min: recent.iter().map(|s| s.fps).reduce(f32::min),
            fps_max: recent.iter().map(|s| s.fps).reduce(f32::max),
            fps_latest: recent.last().map(|s| s.fps),
            stalls_in_window: recent.iter().map(|s| u64::from(s.new_stalls)).sum(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(timestamp_ms: u64, fps: f32, stalls: u32) -> NetStats {
        NetStats { timestamp_ms, decoded_fps: fps, stalls, ..Default::default() }
    }

    #[test]
    fn bounded_history_tracks_extrema_and_stalls() {
        let start = Instant::now();
        let mut health = NetworkHealth::default();
        for i in 0..35 {
            health.record(&report(i * 2000, i as f32, i as u32), start + Duration::from_secs(i * 2));
        }
        let snap = health.snapshot(start + Duration::from_secs(68));
        assert!(snap.fresh);
        assert_eq!(snap.fps_history.len(), 30);
        assert_eq!(snap.fps_min, Some(5.0));
        assert_eq!(snap.fps_max, Some(34.0));
        assert_eq!(snap.fps_latest, Some(34.0));
        assert_eq!(snap.stalls_in_window, 30);
    }

    #[test]
    fn duplicate_reordered_and_invalid_samples_do_not_rewind_history() {
        let now = Instant::now();
        let mut health = NetworkHealth::default();
        health.record(&report(10, 60.0, 4), now);
        health.record(&report(9, 20.0, 5), now);
        health.record(&report(10, 20.0, 5), now);
        health.record(&report(11, f32::NAN, 5), now);
        health.record(&report(11, -1.0, 5), now);
        let snap = health.snapshot(now);
        assert_eq!(snap.fps_history, vec![60.0]);
        assert_eq!(snap.stalls_in_window, 0);
    }

    #[test]
    fn stale_data_disappears_and_reconnection_starts_new_epoch() {
        let now = Instant::now();
        let mut health = NetworkHealth::default();
        health.record(&report(200, 60.0, 9), now);
        assert!(!health.snapshot(now + Duration::from_secs(7)).fresh);
        health.record(&report(1, 40.0, 0), now + Duration::from_secs(7));
        let snap = health.snapshot(now + Duration::from_secs(7));
        assert_eq!(snap.fps_history, vec![40.0]);
        assert_eq!(snap.stalls_in_window, 0);
    }

    #[test]
    fn reset_stall_counter_does_not_create_false_spike() {
        let now = Instant::now();
        let mut health = NetworkHealth::default();
        health.record(&report(1, 60.0, 100), now);
        health.record(&report(2, 60.0, 0), now);
        health.record(&report(3, 60.0, 1), now);
        assert_eq!(health.snapshot(now).stalls_in_window, 1);
    }
}
