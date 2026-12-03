//! The contract between the phone-microphone receiver and the operating
//! system's virtual recording device.
//!
//! The bridge owns everything above this interface: the UDP receiver, the
//! phone gate, Opus decoding, reordering and concealment. A backend only
//! accepts finished PCM frames and publishes them as a recording device that
//! ordinary applications can select. Exactly one backend exists per platform:
//!
//! | platform | backend | integration interface |
//! |----------|---------|-----------------------|
//! | Windows  | `windows_vbcable::VbCable` | WASAPI shared-mode playback into VB-CABLE's "CABLE Input" (VB-Audio, installed by the user); apps record "CABLE Output" |
//! | Linux    | `linux_virtual_mic::LinuxVirtualMic` | `module-pipe-source` FIFO (PulseAudio or pipewire-pulse) |
//!
//! Frames handed to a backend are always 20 ms of signed 16-bit
//! little-endian PCM at 48 kHz (the Opus decoder's rate); a backend that
//! declares another rate is refused, and mono decoder output is widened to
//! the backend's channel count. A backend whose OS device runs in another
//! format (a WASAPI mix format) converts internally, behind this contract.
//!
//! Platform-specific dependencies stay inside the backends: when a required
//! external component is missing, `open` fails with a [`MissingDependency`]
//! payload that the UI turns into an install hint, without knowing which
//! product it is.
use std::io;

/// Interleaved s16le PCM layout a backend accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl PcmFormat {
    /// What the phone sends after decoding: 48 kHz mono.
    pub const PHONE_MIC: PcmFormat = PcmFormat { sample_rate: 48_000, channels: 1 };

    /// Bytes in one 20 ms frame.
    pub fn frame_bytes(self) -> usize {
        (self.sample_rate / 50) as usize * self.channels as usize * 2
    }
}

/// Result of a nonblocking write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The device holds the frame (it may have replaced older audio).
    Accepted,
    /// The device was full and the frame was discarded. Never retried: a
    /// slow recorder must not delay the network thread or build latency.
    Dropped,
}

/// What the platform reports before the bridge tries to use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// The integration interface exists and can be opened by this process;
    /// carries the name applications see (or the audio server).
    Ready(String),
    /// The external component (VB-CABLE) or the audio server is missing.
    NotInstalled(String),
    /// Present but unusable right now (device disabled in the OS settings,
    /// audio service not running).
    Unavailable(String),
    /// No backend on this platform.
    Unsupported,
}

/// An external component the platform backend needs and cannot install
/// itself (Windows: VB-CABLE). Carried as the payload of the `io::Error`
/// that `open` returns, so callers can show the product, vendor and official
/// download page instead of a bare error string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingDependency {
    pub product: &'static str,
    pub vendor: &'static str,
    pub url: &'static str,
    pub detail: String,
}

impl std::fmt::Display for MissingDependency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for MissingDependency {}

impl MissingDependency {
    pub fn into_io_error(self) -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, self)
    }
}

/// The install hint inside an `open` error, if that is what failed.
pub fn missing_dependency(err: &io::Error) -> Option<&MissingDependency> {
    err.get_ref()?.downcast_ref::<MissingDependency>()
}

/// One live virtual microphone. Dropping it releases the device: Windows
/// stops and releases its playback stream on the cable (queued audio is
/// discarded), Linux unloads only this instance's source. Other audio
/// streams and the user's default devices are never touched.
pub trait VirtualMicBackend: Send {
    /// Short backend identifier for logs and the REST status.
    fn backend(&self) -> &'static str;
    /// Name the recording device carries in the OS device list.
    fn endpoint_name(&self) -> String;
    /// Layout of the frames `write_frame` expects.
    fn format(&self) -> PcmFormat;
    /// Writes exactly one 20 ms frame in `format()` without blocking.
    fn write_frame(&mut self, pcm: &[u8]) -> io::Result<WriteOutcome>;
    /// Discards audio queued in the device (stream restart, disable), so a
    /// recorder never hears speech from before the restart.
    fn discard_queued(&mut self) -> io::Result<()>;
    /// Cheap liveness probe. An error means the device disappeared (cable
    /// removed or disabled, audio server restarted) and the backend must be
    /// reopened.
    fn check_alive(&mut self) -> io::Result<()>;
}

/// Rejects a frame that does not match the backend's 20 ms framing.
pub fn validate_frame(format: PcmFormat, pcm: &[u8]) -> io::Result<()> {
    if pcm.len() != format.frame_bytes() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected {} bytes (20 ms of {} Hz x{} s16le), got {}",
                format.frame_bytes(), format.sample_rate, format.channels, pcm.len()),
        ));
    }
    Ok(())
}

/// Checks that decoded phone audio can be delivered to `format` without
/// resampling. Called once when a backend opens.
pub fn negotiate(format: PcmFormat) -> io::Result<()> {
    if format.sample_rate != PcmFormat::PHONE_MIC.sample_rate {
        return Err(io::Error::new(io::ErrorKind::Unsupported,
            format!("virtual microphone runs at {} Hz; the phone microphone delivers 48000 Hz", format.sample_rate)));
    }
    if !(1..=2).contains(&format.channels) {
        return Err(io::Error::new(io::ErrorKind::Unsupported,
            format!("virtual microphone wants {} channels; only mono or stereo are supported", format.channels)));
    }
    Ok(())
}

/// Converts one decoded mono frame (f32, 960 samples) into s16le PCM in
/// `format`, writing into `out` (reused across frames to avoid allocation).
pub fn encode_frame(decoded: &[f32], format: PcmFormat, out: &mut Vec<u8>) -> io::Result<()> {
    negotiate(format)?;
    let samples = (format.sample_rate / 50) as usize;
    if decoded.len() != samples {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            format!("decoded frame has {} samples, expected {samples}", decoded.len())));
    }
    out.clear();
    out.reserve(format.frame_bytes());
    for v in decoded {
        let sample = (v.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        let bytes = sample.to_le_bytes();
        for _ in 0..format.channels { out.extend_from_slice(&bytes); }
    }
    Ok(())
}

/// Probes the platform backend without keeping it open.
pub fn detect() -> Availability {
    #[cfg(target_os = "linux")]
    { crate::audio::linux_virtual_mic::detect() }
    #[cfg(target_os = "windows")]
    { crate::audio::windows_vbcable::detect() }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    { Availability::Unsupported }
}

/// Opens the platform backend and verifies its format can carry phone audio.
pub fn open() -> io::Result<Box<dyn VirtualMicBackend>> {
    let backend = open_platform()?;
    negotiate(backend.format())?;
    Ok(backend)
}

#[cfg(target_os = "linux")]
fn open_platform() -> io::Result<Box<dyn VirtualMicBackend>> {
    Ok(Box::new(crate::audio::linux_virtual_mic::LinuxVirtualMic::create()?))
}

#[cfg(target_os = "windows")]
fn open_platform() -> io::Result<Box<dyn VirtualMicBackend>> {
    Ok(Box::new(crate::audio::windows_vbcable::VbCable::open()?))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn open_platform() -> io::Result<Box<dyn VirtualMicBackend>> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no virtual microphone on this platform"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_frames_are_960_mono_samples() {
        assert_eq!(PcmFormat::PHONE_MIC.frame_bytes(), 1920);
        assert_eq!(PcmFormat { sample_rate: 48_000, channels: 2 }.frame_bytes(), 3840);
    }

    #[test]
    fn validation_rejects_wrong_sizes() {
        let f = PcmFormat::PHONE_MIC;
        assert!(validate_frame(f, &[0; 1920]).is_ok());
        for bad in [0usize, 1, 2, 1918, 1921, 3840, 16_384] {
            assert!(validate_frame(f, &vec![0; bad]).is_err(), "{bad} bytes accepted");
        }
    }

    #[test]
    fn negotiation_refuses_rates_that_would_need_resampling() {
        assert!(negotiate(PcmFormat::PHONE_MIC).is_ok());
        assert!(negotiate(PcmFormat { sample_rate: 48_000, channels: 2 }).is_ok());
        assert!(negotiate(PcmFormat { sample_rate: 44_100, channels: 1 }).is_err());
        assert!(negotiate(PcmFormat { sample_rate: 48_000, channels: 0 }).is_err());
        assert!(negotiate(PcmFormat { sample_rate: 48_000, channels: 6 }).is_err());
    }

    #[test]
    fn missing_dependency_survives_the_io_error() {
        let err = MissingDependency {
            product: "VB-CABLE",
            vendor: "VB-Audio Software",
            url: crate::audio::vbcable_download::OFFICIAL_PAGE,
            detail: "not installed".into(),
        }
        .into_io_error();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(err.to_string(), "not installed");
        assert_eq!(missing_dependency(&err).map(|m| m.url), Some(crate::audio::vbcable_download::OFFICIAL_PAGE));
        assert!(missing_dependency(&io::Error::new(io::ErrorKind::NotFound, "plain")).is_none());
        assert!(missing_dependency(&io::Error::from(io::ErrorKind::NotFound)).is_none());
    }

    #[test]
    fn encoding_clamps_and_widens_channels() {
        let mut decoded = vec![0.0f32; 960];
        decoded[0] = 2.0;
        decoded[1] = -2.0;
        decoded[2] = 0.5;
        let mut out = Vec::new();
        encode_frame(&decoded, PcmFormat::PHONE_MIC, &mut out).unwrap();
        assert_eq!(out.len(), 1920);
        assert_eq!(i16::from_le_bytes([out[0], out[1]]), i16::MAX);
        assert_eq!(i16::from_le_bytes([out[2], out[3]]), -i16::MAX);
        assert_eq!(i16::from_le_bytes([out[4], out[5]]), 16384);
        encode_frame(&decoded, PcmFormat { sample_rate: 48_000, channels: 2 }, &mut out).unwrap();
        assert_eq!(out.len(), 3840);
        assert_eq!(&out[0..2], &out[2..4]);
        assert!(encode_frame(&decoded[..480], PcmFormat::PHONE_MIC, &mut out).is_err());
    }
}
