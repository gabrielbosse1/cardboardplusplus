//! Important-event alerts for real popup windows. Routine status text stays
//! in the log/inline notifications; only these events are allowed to open a
//! separate OS window through the Slint UI. The queue deduplicates by event
//! kind over a cooldown so a flapping subsystem cannot storm the user with
//! popups, and it is bounded: the oldest pending alert is dropped (and
//! counted) when a storm still exceeds the cap.
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The fixed set of popup-worthy events. Keys map to localized titles in the
/// Slint popup (`ui/popup.slint`); `detail` carries the OS error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlertKind {
    /// The phone microphone is enabled but Android still needs the user's
    /// RECORD_AUDIO decision (the phone shows the system dialog).
    MicPermissionRequired,
    /// The phone denied the microphone permission.
    MicPermissionDenied,
    /// Denied with "don't ask again": the phone's app-settings page is needed.
    MicPermissionBlocked,
    /// PC capture failed for the default playback device.
    AudioDeviceUnavailable,
    /// Audio subsystem initialization failed (encoder, sockets, capture).
    AudioInitFailed,
    /// The PC->phone audio stream restarted unexpectedly.
    AudioStreamReset,
    /// The phone->PC video stream restarted unexpectedly.
    VideoStreamReset,
    /// The virtual microphone (Linux source / Windows VB-CABLE stream)
    /// failed to initialize or vanished.
    VirtualMicFailure,
    /// The phone microphone needs an external component the user has to
    /// install (Windows: VB-Audio's VB-CABLE). The popup links the official
    /// download page; the bridge re-detects it while the mic stays enabled.
    VirtualMicSetupRequired,
    /// The phone dropped off the network mid-session.
    ConnectionLost,
}

impl AlertKind {
    /// Stable key shared with the Slint popup's localized strings.
    pub fn key(self) -> &'static str {
        match self {
            Self::MicPermissionRequired => "mic_permission_required",
            Self::MicPermissionDenied => "mic_permission_denied",
            Self::MicPermissionBlocked => "mic_permission_blocked",
            Self::AudioDeviceUnavailable => "audio_device_unavailable",
            Self::AudioInitFailed => "audio_init_failed",
            Self::AudioStreamReset => "audio_stream_reset",
            Self::VideoStreamReset => "video_stream_reset",
            Self::VirtualMicFailure => "virtual_mic_failure",
            Self::VirtualMicSetupRequired => "virtual_mic_setup_required",
            Self::ConnectionLost => "connection_lost",
        }
    }

    /// "error" popups require explicit dismissal; "warning" popups auto-hide.
    pub fn severity(self) -> &'static str {
        match self {
            Self::MicPermissionRequired
            | Self::MicPermissionBlocked
            | Self::VirtualMicFailure
            | Self::VirtualMicSetupRequired => "error",
            _ => "warning",
        }
    }
}

/// One deduplicated alert instance.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AlertEvent {
    pub key: &'static str,
    pub severity: &'static str,
    pub detail: String,
}

/// Same-kind alerts within this cooldown are counted, not re-raised.
const COOLDOWN: Duration = Duration::from_secs(45);
/// Hard cap on simultaneously pending alerts.
const MAX_PENDING: usize = 8;

#[derive(Debug, Default)]
pub struct AlertQueue {
    pending: std::collections::VecDeque<AlertEvent>,
    last_raised: HashMap<&'static str, Instant>,
    /// How many alerts of each kind were suppressed by the cooldown since
    /// the last one surfaced, so the UI can show "and 3 more".
    pub suppressed: HashMap<&'static str, u32>,
    pub dropped_total: u64,
}

impl AlertQueue {
    /// Raises an alert unless the same kind fired within the cooldown.
    pub fn raise(&mut self, kind: AlertKind, detail: String) {
        let now = Instant::now();
        if let Some(at) = self.last_raised.get(&kind.key()) {
            if now.duration_since(*at) < COOLDOWN {
                *self.suppressed.entry(kind.key()).or_insert(0) += 1;
                return;
            }
        }
        self.last_raised.insert(kind.key(), now);
        if self.pending.len() >= MAX_PENDING {
            self.pending.pop_front();
            self.dropped_total += 1;
        }
        self.pending.push_back(AlertEvent { key: kind.key(), severity: kind.severity(), detail });
    }

    /// Pops the next pending alert for display.
    pub fn pop(&mut self) -> Option<AlertEvent> {
        let ev = self.pending.pop_front()?;
        self.suppressed.remove(ev.key);
        Some(ev)
    }

    /// How many alerts are waiting right now.
    pub fn pending_count(&self) -> usize { self.pending.len() }

    /// Drops pending alerts of one kind (used when the condition that raised
    /// them recovered) and re-arms the cooldown so a later, genuine
    /// recurrence is reported immediately instead of being swallowed by the
    /// cooldown of an already-obsolete alert.
    pub fn clear(&mut self, kind: AlertKind) -> usize {
        let before = self.pending.len();
        self.pending.retain(|e| e.key != kind.key());
        let removed = before - self.pending.len();
        if removed > 0 {
            self.suppressed.remove(kind.key());
            self.last_raised.remove(kind.key());
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_alerts_within_the_cooldown_are_counted_not_repeated() {
        let mut q = AlertQueue::default();
        q.raise(AlertKind::VirtualMicFailure, "boom".into());
        q.raise(AlertKind::VirtualMicFailure, "boom".into());
        q.raise(AlertKind::VirtualMicFailure, "boom".into());
        assert_eq!(q.pending_count(), 1);
        assert_eq!(q.suppressed.get(AlertKind::VirtualMicFailure.key()), Some(&2));
        let ev = q.pop().expect("one alert");
        assert_eq!(ev.key, "virtual_mic_failure");
        assert_eq!(ev.severity, "error");
        assert_eq!(ev.detail, "boom");
        // Popping clears the suppression counter for that kind.
        assert!(q.suppressed.get(AlertKind::VirtualMicFailure.key()).is_none());
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn different_kinds_are_independent() {
        let mut q = AlertQueue::default();
        q.raise(AlertKind::AudioDeviceUnavailable, "a".into());
        q.raise(AlertKind::MicPermissionDenied, "b".into());
        assert_eq!(q.pending_count(), 2);
        assert_eq!(q.pop().map(|e| e.key), Some("audio_device_unavailable"));
        assert_eq!(q.pop().map(|e| e.key), Some("mic_permission_denied"));
    }

    #[test]
    fn missing_component_alert_waits_for_the_user() {
        assert_eq!(AlertKind::VirtualMicSetupRequired.key(), "virtual_mic_setup_required");
        assert_eq!(AlertKind::VirtualMicSetupRequired.severity(), "error");
        let mut q = AlertQueue::default();
        q.raise(AlertKind::VirtualMicSetupRequired, "VB-CABLE is not installed".into());
        q.raise(AlertKind::VirtualMicSetupRequired, "VB-CABLE is not installed".into());
        assert_eq!(q.pending_count(), 1, "re-detection attempts do not stack popups");
    }

    #[test]
    fn clearing_a_kind_drops_pending_alerts_and_rearms_the_cooldown() {
        let mut q = AlertQueue::default();
        q.raise(AlertKind::AudioStreamReset, "a".into());
        q.raise(AlertKind::VideoStreamReset, "v".into());
        assert_eq!(q.clear(AlertKind::AudioStreamReset), 1);
        assert_eq!(q.pending_count(), 1);
        // Cooldown re-armed: a fresh raise is queued, not suppressed.
        q.raise(AlertKind::AudioStreamReset, "again".into());
        assert_eq!(q.pending_count(), 2);
        // Clearing an absent kind is a no-op.
        assert_eq!(q.clear(AlertKind::MicPermissionDenied), 0);
    }

    #[test]
    fn the_queue_is_bounded_and_storms_are_counted() {
        let mut q = AlertQueue::default();
        let kinds = [
            AlertKind::AudioDeviceUnavailable, AlertKind::AudioInitFailed,
            AlertKind::AudioStreamReset, AlertKind::VideoStreamReset,
            AlertKind::VirtualMicFailure, AlertKind::ConnectionLost,
            AlertKind::MicPermissionRequired, AlertKind::MicPermissionDenied,
            AlertKind::MicPermissionBlocked,
        ];
        for k in kinds { q.raise(k, "x".into()); }
        assert_eq!(q.pending_count(), MAX_PENDING);
        assert_eq!(q.dropped_total, 1, "the ninth alert drops the oldest");
        // First raised is still first popped (FIFO after the drop).
        assert_eq!(q.pop().map(|e| e.key), Some("audio_init_failed"));
    }
}
