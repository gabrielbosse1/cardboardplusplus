//! Host audio subsystem: PC-playback capture, the bundled Opus codec, packet
//! transport in both directions, and the phone-microphone feed into the
//! operating system's recording stack. None of this touches the SteamVR
//! driver or the video path.
//!
//! Platform support is explicit, not generic:
//! - Capture (PC -> phone): Windows via WASAPI loopback through cpal; Linux
//!   via the PulseAudio monitor of the default sink, which is also the path
//!   PipeWire exposes through its PulseAudio replacement (pipewire-pulse).
//!   Bare-ALSA-only systems are not supported.
//! - Virtual microphone (phone -> PC): one backend per platform behind the
//!   `virtual_mic::VirtualMicBackend` contract -- `module-pipe-source` on
//!   Linux (PulseAudio or pipewire-pulse, no kernel driver) and, on Windows,
//!   WASAPI playback into VB-Audio's VB-CABLE ("CABLE Input"), which the user
//!   installs from https://vb-cable.com/; applications record "CABLE Output".
//!   Cardboard++ ships no audio kernel driver on any platform.
pub mod downlink;
#[cfg(target_os = "linux")]
pub mod linux_virtual_mic;
pub mod opus;
pub mod pkg;
pub mod render_pcm;
pub mod setup_platform;
pub mod stats;
pub mod uplink;
pub mod vbcable;
pub mod vbcable_download;
pub mod vbcable_setup;
pub mod virtual_mic;
#[cfg(target_os = "windows")]
pub mod windows_vbcable;

/// Per-direction packet overhead on the wire: 50 datagrams/s (one 20 ms
/// Opus frame each) carrying the 24-byte audio header plus 28 bytes of
/// UDP/IPv4 headers. Used by the bandwidth allocator's reservations.
pub const PACKET_OVERHEAD_BPS: u64 = 50 * (24 + 28) * 8;

/// User-selectable downlink quality. The phone microphone always runs a
/// fixed 24 kbps mono speech mode; this preset only shapes PC -> phone audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    /// Sensible automatic default: 64 kbps stereo audio mode.
    #[default]
    Auto,
    /// 32 kbps stereo; safe on congested Wi-Fi.
    Low,
    /// 96 kbps stereo.
    Medium,
    /// 128 kbps stereo.
    High,
}

impl Quality {
    /// Parses the persisted settings string; unknown values fall back to Auto
    /// so a hand-edited settings file can never produce an out-of-range rate.
    pub fn from_str(value: &str) -> Self {
        match value {
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Opus target bitrate in bits per second for the stereo downlink encoder.
    pub fn downlink_bitrate(self) -> u32 {
        match self {
            Self::Auto => 64_000,
            Self::Low => 32_000,
            Self::Medium => 96_000,
            Self::High => 128_000,
        }
    }

    /// Approximate wire cost in bits per second including the 24-byte packet
    /// header at a 20 ms frame cadence (100 packets/s * 200 bits).
    pub fn downlink_wire_bps(self) -> u64 {
        u64::from(self.downlink_bitrate()) + PACKET_OVERHEAD_BPS
    }

    /// Fixed phone-microphone wire cost: 24 kbps mono speech mode plus header.
    pub const MIC_WIRE_BPS: u64 = 24_000 + PACKET_OVERHEAD_BPS;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_preset_maps_to_opus_bitrates() {
        assert_eq!(Quality::Auto.downlink_bitrate(), 64_000);
        assert_eq!(Quality::Low.downlink_bitrate(), 32_000);
        assert_eq!(Quality::Medium.downlink_bitrate(), 96_000);
        assert_eq!(Quality::High.downlink_bitrate(), 128_000);
        assert_eq!(Quality::from_str("garbage"), Quality::Auto);
        assert_eq!(Quality::from_str("medium").as_str(), "medium");
    }

    #[test]
    fn wire_cost_covers_header_overhead() {
        for q in [Quality::Auto, Quality::Low, Quality::Medium, Quality::High] {
            assert!(q.downlink_wire_bps() > u64::from(q.downlink_bitrate()));
        }
        assert!(Quality::MIC_WIRE_BPS > 24_000);
    }
}
