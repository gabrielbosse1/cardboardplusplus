//! Shared bandwidth allocator: one authority that balances the interactive
//! audio reservation against the video bitrate it recommends to the driver.
//! This replaces the old manual ten-second link test: the continuous
//! network monitor feeds it, and its only lever is the existing video
//! bitrate ladder pushed through the driver settings channel.
//!
//! Design notes:
//! - Audio (PC -> phone, phone mic) and camera are small, fixed-rate
//!   reservations the allocator protects; video absorbs the variation,
//!   degrading gracefully instead of stalling audio.
//! - Congestion is detected from receiver evidence only (phone stalls,
//!   playback underruns, observed loss, RTT growth) — never from FPS alone.
//! - Changes are rate-limited (hysteresis + cooldown) so the bitrate never
//!   oscillates; recovery after degradation is deliberately slower than
//!   degradation (ASD-style "down fast, up slow").
//! - Asymmetric links are respected: downlink (video+audio) and uplink
//!   (camera+mic) are tracked separately.
use crate::net_monitor::NetMetricsSnapshot;
use std::time::{Duration, Instant};

/// Video bitrate ladder (Mbps), shared with the manual push in the UI.
pub const VIDEO_TIERS_MBPS: [i32; 4] = [4, 8, 12, 20];
/// Minimum interval between any two bitrate changes.
const CHANGE_COOLDOWN: Duration = Duration::from_secs(8);
/// A downgrade requires this long of clean link before an upgrade is allowed.
const RECOVERY_HOLD: Duration = Duration::from_secs(15);
/// Loss above this percentage degrades video.
const LOSS_DEGRADE_PCT: f32 = 3.0;
/// Underruns per minute above this degrade video.
const UNDERRUN_DEGRADE: f32 = 6.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Hold,
    /// Push this video bitrate (Mbps) through the settings channel, with the
    /// reason for the ring log (an inline notification, not a popup).
    SetVideo(i32, &'static str),
}

#[derive(Debug, Default)]
pub struct BandwidthAllocator {
    last_change: Option<Instant>,
    last_degrade: Option<Instant>,
    /// Most recent recommendation, for idempotence.
    pending: Option<i32>,
    /// The user's chosen bitrate: recovery never climbs above it, so the
    /// allocator can only ever reduce what the user configured.
    ceiling: Option<i32>,
}

impl BandwidthAllocator {
    pub fn new() -> Self { Self::default() }

    /// Sets the user-configured bitrate cap (Mbps) for recovery.
    pub fn set_ceiling(&mut self, mbps: i32) {
        self.ceiling = (mbps > 0).then_some(mbps);
    }

    /// Computes the allocation decision from the latest metrics snapshot.
    /// `applied_mbps` is the bitrate the driver is currently running.
    pub fn tick(&mut self, metrics: &NetMetricsSnapshot, applied_mbps: i32, now: Instant) -> Decision {
        if !metrics.fresh {
            return Decision::Hold;
        }
        // Interactive audio is protected by degrading video early, never by
        // pausing or lowering audio.
        if metrics.congested {
            return self.degrade(applied_mbps, now, "congestion detected");
        }
        if metrics.loss_pct > LOSS_DEGRADE_PCT {
            return self.degrade(applied_mbps, now, "observed loss");
        }
        if metrics.underruns_per_min > UNDERRUN_DEGRADE {
            return self.degrade(applied_mbps, now, "phone audio underruns");
        }
        // No congestion evidence: consider a gradual recovery.
        let held_long_enough = self.last_degrade.map_or(true, |t| now.duration_since(t) >= RECOVERY_HOLD);
        if !held_long_enough {
            return Decision::Hold;
        }
        // Only climb when the headroom estimate gives us a reason: the lower
        // bound of spare downlink capacity must exceed the audio
        // reservation, so more video never eats into the audio budget.
        let reserve_mbps = audio_reservation_kbps(metrics) as f64 / 1000.0;
        let headroom_ok = metrics.headroom_estimate_mbps.map_or(false, |h| h > reserve_mbps);
        let clean_enough = metrics.loss_pct < 1.0 && metrics.underruns_per_min == 0.0;
        if !headroom_ok || !clean_enough {
            return Decision::Hold;
        }
        if let Some(at) = self.last_change {
            if now.duration_since(at) < CHANGE_COOLDOWN {
                return Decision::Hold;
            }
        }
        let target = match (next_tier_up(applied_mbps), self.ceiling) {
            (_, Some(c)) if applied_mbps >= c => None,
            (Some(t), Some(c)) => Some(t.min(c)),
            (None, Some(c)) => Some(c),
            (t, None) => t,
        };
        match target {
            Some(t) => {
                self.last_change = Some(now);
                self.pending = Some(t);
                Decision::SetVideo(t, "clean link — gradual recovery")
            }
            None => Decision::Hold,
        }
    }

    fn degrade(&mut self, applied_mbps: i32, now: Instant, reason: &'static str) -> Decision {
        if let Some(at) = self.last_change {
            if now.duration_since(at) < CHANGE_COOLDOWN {
                return Decision::Hold;
            }
        }
        match next_tier_down(applied_mbps) {
            Some(t) => {
                self.last_change = Some(now);
                self.last_degrade = Some(now);
                self.pending = Some(t);
                Decision::SetVideo(t, reason)
            }
            None => {
                // Bottom tier: nothing left to give up; hold and keep the
                // reservation intact (audio continues, video stays minimal).
                Decision::Hold
            }
        }
    }
}

/// Highest tier strictly below `current`. None at the bottom.
fn next_tier_down(current: i32) -> Option<i32> {
    VIDEO_TIERS_MBPS.iter().rev().copied().find(|t| *t < current)
}

/// Lowest tier strictly above `current`. None at the top.
fn next_tier_up(current: i32) -> Option<i32> {
    VIDEO_TIERS_MBPS.iter().copied().find(|t| *t > current)
}

/// Wire reservation the downlink audio currently occupies (video is the
/// variable load; audio must keep flowing even at the bottom tier).
pub fn audio_reservation_kbps(metrics: &NetMetricsSnapshot) -> u64 {
    (metrics.tx_audio_kbps.max(0.0) as u64).max(crate::audio::Quality::default().downlink_wire_bps() / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics(congested: bool, loss_pct: f32, underruns: f32, headroom: Option<f64>) -> NetMetricsSnapshot {
        NetMetricsSnapshot {
            fresh: true,
            congested,
            loss_pct,
            underruns_per_min: underruns,
            headroom_estimate_mbps: headroom,
            ..Default::default()
        }
    }

    #[test]
    fn congestion_steps_video_down_one_tier() {
        let mut a = BandwidthAllocator::new();
        let now = Instant::now();
        assert_eq!(
            a.tick(&metrics(true, 0.0, 0.0, Some(0.0)), 12, now),
            Decision::SetVideo(8, "congestion detected")
        );
    }

    #[test]
    fn loss_and_underruns_degrade_too() {
        let mut a = BandwidthAllocator::new();
        let now = Instant::now();
        assert_eq!(
            a.tick(&metrics(false, 5.0, 0.0, None), 20, now),
            Decision::SetVideo(12, "observed loss")
        );
        let mut a = BandwidthAllocator::new();
        assert_eq!(
            a.tick(&metrics(false, 0.0, 20.0, None), 8, now),
            Decision::SetVideo(4, "phone audio underruns")
        );
    }

    #[test]
    fn bottom_tier_holds_instead_of_oscillating() {
        let mut a = BandwidthAllocator::new();
        let now = Instant::now();
        assert_eq!(a.tick(&metrics(true, 0.0, 0.0, Some(0.0)), 4, now), Decision::Hold);
    }

    #[test]
    fn changes_are_rate_limited() {
        let mut a = BandwidthAllocator::new();
        let now = Instant::now();
        assert_eq!(a.tick(&metrics(true, 0.0, 0.0, Some(0.0)), 12, now), Decision::SetVideo(8, "congestion detected"));
        // Still inside the cooldown: hold even though congestion persists.
        assert_eq!(a.tick(&metrics(true, 0.0, 0.0, Some(0.0)), 8, now + Duration::from_secs(3)), Decision::Hold);
        assert_eq!(a.tick(&metrics(true, 0.0, 0.0, Some(0.0)), 8, now + Duration::from_secs(9)), Decision::SetVideo(4, "congestion detected"));
    }

    #[test]
    fn recovery_is_slower_than_degradation() {
        let mut a = BandwidthAllocator::new();
        let t0 = Instant::now();
        assert_eq!(a.tick(&metrics(true, 0.0, 0.0, Some(0.0)), 12, t0), Decision::SetVideo(8, "congestion detected"));
        // Clean immediately after a downgrade: no upgrade yet.
        let clean = metrics(false, 0.0, 0.0, Some(25.0));
        assert_eq!(a.tick(&clean, 8, t0 + Duration::from_secs(9)), Decision::Hold, "recovery hold");
        assert_eq!(a.tick(&clean, 8, t0 + Duration::from_secs(10)), Decision::Hold, "cooldown from the last change");
        assert_eq!(a.tick(&clean, 8, t0 + Duration::from_secs(24)), Decision::SetVideo(12, "clean link — gradual recovery"));
    }

    #[test]
    fn upgrades_require_a_headroom_signal_and_clean_link() {
        let mut a = BandwidthAllocator::new();
        let now = Instant::now();
        // No headroom estimate: hold even though nothing is wrong.
        assert_eq!(a.tick(&metrics(false, 0.0, 0.0, None), 8, now), Decision::Hold);
        // Loss present: hold.
        assert_eq!(a.tick(&metrics(false, 1.5, 0.0, Some(30.0)), 8, now), Decision::Hold);
        // Clean with headroom: one tier up.
        assert_eq!(a.tick(&metrics(false, 0.0, 0.0, Some(30.0)), 8, now), Decision::SetVideo(12, "clean link — gradual recovery"));
        // Top tier: hold.
        let mut a = BandwidthAllocator::new();
        assert_eq!(a.tick(&metrics(false, 0.0, 0.0, Some(30.0)), 20, now), Decision::Hold);
    }

    #[test]
    fn stale_metrics_hold_and_never_push() {
        let mut a = BandwidthAllocator::new();
        let mut m = metrics(true, 0.0, 0.0, Some(0.0));
        m.fresh = false;
        assert_eq!(a.tick(&m, 12, Instant::now()), Decision::Hold);
    }

    #[test]
    fn tier_ladder_edges() {
        assert_eq!(next_tier_down(4), None);
        assert_eq!(next_tier_down(20), Some(12));
        assert_eq!(next_tier_up(20), None);
        assert_eq!(next_tier_up(4), Some(8));
    }

    #[test]
    fn recovery_keeps_the_audio_reservation() {
        let mut a = BandwidthAllocator::new();
        let now = Instant::now();
        // 50 kbps of spare capacity cannot fit the ~85 kbps audio reservation.
        assert_eq!(a.tick(&metrics(false, 0.0, 0.0, Some(0.05)), 8, now), Decision::Hold);
        assert_eq!(
            a.tick(&metrics(false, 0.0, 0.0, Some(2.0)), 8, now),
            Decision::SetVideo(12, "clean link — gradual recovery")
        );
    }
    #[test]
    fn recovery_never_exceeds_the_user_ceiling() {
        let now = Instant::now();
        let clean = metrics(false, 0.0, 0.0, Some(30.0));
        let mut a = BandwidthAllocator::new();
        a.set_ceiling(10);
        assert_eq!(a.tick(&clean, 8, now), Decision::SetVideo(10, "clean link — gradual recovery"));
        let mut a = BandwidthAllocator::new();
        a.set_ceiling(10);
        assert_eq!(a.tick(&clean, 10, now), Decision::Hold, "already at the user's cap");
        let mut a = BandwidthAllocator::new();
        a.set_ceiling(30);
        assert_eq!(a.tick(&clean, 20, now), Decision::SetVideo(30, "clean link — gradual recovery"),
            "above the ladder top, recovery returns to the user's own value");
    }
}
