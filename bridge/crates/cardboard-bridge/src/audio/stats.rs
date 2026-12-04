//! Live audio transport counters. The capture/decode loops append here and
//! the continuous network monitor derives rates from deltas, so the counters
//! are cumulative and never reset mid-session: a session boundary shows up
//! as a counter discontinuity the monitor already tolerates (streams carry
//! their own identity, see `downlink`/`uplink`).

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
pub struct DirectionCounters {
    /// Datagrams sent (downlink) or accepted (uplink).
    pub packets: AtomicU64,
    /// Compressed audio payload bytes only (no transport headers).
    pub payload_bytes: AtomicU64,
    /// Full datagram bytes including headers; the monitor uses this for wire bitrate.
    pub wire_bytes: AtomicU64,
    /// Datagrams dropped by a bounded queue or a stale-session guard.
    pub frames_dropped: AtomicU64,
    /// Sequence gaps detected against the sender's stream.
    pub losses: AtomicU64,
    /// Encode/decode/write failures.
    pub failures: AtomicU64,
    /// Capture or stream restarts (device change, new stream id, recovery).
    pub restarts: AtomicU64,
}

impl DirectionCounters {
    pub const fn new() -> Self {
        Self {
            packets: AtomicU64::new(0),
            payload_bytes: AtomicU64::new(0),
            wire_bytes: AtomicU64::new(0),
            frames_dropped: AtomicU64::new(0),
            losses: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            restarts: AtomicU64::new(0),
        }
    }

    pub fn snapshot(&self) -> DirectionSnapshot {
        DirectionSnapshot {
            packets: self.packets.load(Ordering::Relaxed),
            payload_bytes: self.payload_bytes.load(Ordering::Relaxed),
            wire_bytes: self.wire_bytes.load(Ordering::Relaxed),
            frames_dropped: self.frames_dropped.load(Ordering::Relaxed),
            losses: self.losses.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            restarts: self.restarts.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct DirectionSnapshot {
    pub packets: u64,
    pub payload_bytes: u64,
    pub wire_bytes: u64,
    pub frames_dropped: u64,
    pub losses: u64,
    pub failures: u64,
    pub restarts: u64,
}

impl DirectionSnapshot {
    /// Differences against an earlier snapshot; counters that moved backwards
    /// (a test binary reusing the statics, never a real session) read as zero.
    pub fn delta_since(&self, before: &DirectionSnapshot) -> DirectionSnapshot {
        DirectionSnapshot {
            packets: self.packets.saturating_sub(before.packets),
            payload_bytes: self.payload_bytes.saturating_sub(before.payload_bytes),
            wire_bytes: self.wire_bytes.saturating_sub(before.wire_bytes),
            frames_dropped: self.frames_dropped.saturating_sub(before.frames_dropped),
            losses: self.losses.saturating_sub(before.losses),
            failures: self.failures.saturating_sub(before.failures),
            restarts: self.restarts.saturating_sub(before.restarts),
        }
    }
}

pub static DOWNLINK: DirectionCounters = DirectionCounters::new();
pub static UPLINK: DirectionCounters = DirectionCounters::new();

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct AudioCounters {
    pub downlink: DirectionSnapshot,
    pub uplink: DirectionSnapshot,
}

pub fn snapshot() -> AudioCounters {
    AudioCounters { downlink: DOWNLINK.snapshot(), uplink: UPLINK.snapshot() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_reads_non_monotonic_counters_as_zero() {
        let later = DirectionSnapshot { packets: 5, wire_bytes: 100, ..Default::default() };
        let earlier = DirectionSnapshot { packets: 9, wire_bytes: 200, ..Default::default() };
        let d = later.delta_since(&earlier);
        assert_eq!(d.packets, 0);
        assert_eq!(d.wire_bytes, 0);
        let forward = earlier.delta_since(&later);
        assert_eq!(forward.packets, 4);
        assert_eq!(forward.wire_bytes, 100);
    }
}
