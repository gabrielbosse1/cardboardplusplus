//! Safe, fixed-frame interface to the bundled libopus codec.
//!
//! Instances are owned by their audio worker, not shared across callbacks.
//! One frame is 20 ms at 48 kHz; stereo playback and mono speech are separate
//! streams. Packet-loss concealment advances the decoder by one missing frame.
use std::ffi::c_void;
use std::ptr::{self, NonNull};

pub const SAMPLE_RATE: u32 = 48_000;
pub const SAMPLES_PER_FRAME: usize = 960;
pub const MAX_PACKET_BYTES: usize = 1275;
const OPUS_APPLICATION_AUDIO: i32 = 2049;
const OPUS_APPLICATION_VOIP: i32 = 2048;
const OPUS_SET_BITRATE_REQUEST: i32 = 4002;
const OPUS_GET_BITRATE_REQUEST: i32 = 4003;
const OPUS_SET_COMPLEXITY_REQUEST: i32 = 4010;

extern "C" {
    fn opus_encoder_create(rate: i32, channels: i32, application: i32, error: *mut i32) -> *mut c_void;
    fn opus_encoder_destroy(encoder: *mut c_void);
    fn opus_encoder_ctl(encoder: *mut c_void, request: i32, ...) -> i32;
    fn opus_encode_float(encoder: *mut c_void, pcm: *const f32, samples_per_channel: i32,
        output: *mut u8, max_bytes: i32) -> i32;
    fn opus_decoder_create(rate: i32, channels: i32, error: *mut i32) -> *mut c_void;
    fn opus_decoder_destroy(decoder: *mut c_void);
    fn opus_decode_float(decoder: *mut c_void, packet: *const u8, bytes: i32,
        output: *mut f32, samples_per_channel: i32, decode_fec: i32) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channels { Mono, Stereo }
impl Channels {
    fn count(self) -> usize { match self { Self::Mono => 1, Self::Stereo => 2 } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodecError(pub i32);

fn check(code: i32) -> Result<i32, CodecError> {
    if code < 0 { Err(CodecError(code)) } else { Ok(code) }
}

pub struct Encoder { ptr: NonNull<c_void>, channels: Channels }
impl Encoder {
    /// Bitrate is in bits per second. Audio and speech use the appropriate
    /// Opus application mode; rejecting unreasonable values avoids C overflows.
    pub fn new(channels: Channels, bitrate: u32) -> Result<Self, CodecError> {
        if !(6_000..=256_000).contains(&bitrate) { return Err(CodecError(-1)); }
        let mut err = 0;
        let mode = match channels { Channels::Mono => OPUS_APPLICATION_VOIP, Channels::Stereo => OPUS_APPLICATION_AUDIO };
        let ptr = unsafe { opus_encoder_create(SAMPLE_RATE as i32, channels.count() as i32, mode, &mut err) };
        check(err)?;
        let ptr = NonNull::new(ptr).ok_or(CodecError(-7))?;
        let encoder = Self { ptr, channels };
        unsafe {
            check(opus_encoder_ctl(encoder.ptr.as_ptr(), OPUS_SET_BITRATE_REQUEST, bitrate as i32))?;
            check(opus_encoder_ctl(encoder.ptr.as_ptr(), OPUS_SET_COMPLEXITY_REQUEST, 5_i32))?;
        }
        Ok(encoder)
    }

    /// Changes the target bitrate of the running encoder (same bounds as
    /// `new`); takes effect from the next frame, without a stream restart.
    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<(), CodecError> {
        if !(6_000..=256_000).contains(&bitrate) { return Err(CodecError(-1)); }
        unsafe { check(opus_encoder_ctl(self.ptr.as_ptr(), OPUS_SET_BITRATE_REQUEST, bitrate as i32))?; }
        Ok(())
    }

    /// The bitrate libopus reports it is targeting.
    pub fn bitrate(&self) -> Result<u32, CodecError> {
        let mut value: i32 = 0;
        unsafe { check(opus_encoder_ctl(self.ptr.as_ptr(), OPUS_GET_BITRATE_REQUEST, &mut value as *mut i32))?; }
        Ok(value.max(0) as u32)
    }

    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>, CodecError> {
        if samples.len() != SAMPLES_PER_FRAME * self.channels.count()
            || samples.iter().any(|v| !v.is_finite()) { return Err(CodecError(-1)); }
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let written = unsafe { opus_encode_float(self.ptr.as_ptr(), samples.as_ptr(),
            SAMPLES_PER_FRAME as i32, packet.as_mut_ptr(), packet.len() as i32) };
        packet.truncate(check(written)? as usize);
        Ok(packet)
    }
}
impl Drop for Encoder { fn drop(&mut self) { unsafe { opus_encoder_destroy(self.ptr.as_ptr()) } } }

pub struct Decoder { ptr: NonNull<c_void>, channels: Channels }
impl Decoder {
    pub fn new(channels: Channels) -> Result<Self, CodecError> {
        let mut err = 0;
        let ptr = unsafe { opus_decoder_create(SAMPLE_RATE as i32, channels.count() as i32, &mut err) };
        check(err)?;
        Ok(Self { ptr: NonNull::new(ptr).ok_or(CodecError(-7))?, channels })
    }

    /// `None` invokes Opus packet-loss concealment. Empty or oversized packets
    /// are rejected, so malformed datagrams cannot masquerade as loss.
    pub fn decode(&mut self, packet: Option<&[u8]>) -> Result<Vec<f32>, CodecError> {
        if packet.map_or(false, |p| p.is_empty() || p.len() > MAX_PACKET_BYTES) { return Err(CodecError(-1)); }
        let (data, len) = packet.map(|p| (p.as_ptr(), p.len() as i32)).unwrap_or((ptr::null(), 0));
        let mut pcm = vec![0.0; SAMPLES_PER_FRAME * self.channels.count()];
        let samples = unsafe { opus_decode_float(self.ptr.as_ptr(), data, len, pcm.as_mut_ptr(), SAMPLES_PER_FRAME as i32, 0) };
        pcm.truncate(check(samples)? as usize * self.channels.count());
        Ok(pcm)
    }
}
impl Drop for Decoder { fn drop(&mut self) { unsafe { opus_decoder_destroy(self.ptr.as_ptr()) } } }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_opus_roundtrip_for_mono_and_stereo_and_plc() {
        for channels in [Channels::Mono, Channels::Stereo] {
            let mut encoder = Encoder::new(channels, 64_000).unwrap();
            let mut decoder = Decoder::new(channels).unwrap();
            let mut nonzero = false;
            for frame in 0..5 {
                let input: Vec<f32> = (0..SAMPLES_PER_FRAME).flat_map(|i| {
                    let sample = (((frame * SAMPLES_PER_FRAME + i) as f32) * 0.0576).sin() * 0.3;
                    std::iter::repeat(sample).take(channels.count())
                }).collect();
                let packet = encoder.encode(&input).unwrap();
                assert!(!packet.is_empty() && packet.len() <= MAX_PACKET_BYTES);
                let pcm = decoder.decode(Some(&packet)).unwrap();
                assert_eq!(pcm.len(), SAMPLES_PER_FRAME * channels.count());
                nonzero |= pcm.iter().any(|x| x.abs() > 0.01);
            }
            assert!(nonzero);
            assert_eq!(decoder.decode(None).unwrap().len(), SAMPLES_PER_FRAME * channels.count());
            assert!(decoder.decode(Some(&[])).is_err());
            assert!(decoder.decode(Some(&vec![0; MAX_PACKET_BYTES + 1])).is_err());
        }
    }
    #[test]
    fn bitrate_changes_apply_to_the_running_encoder() {
        let mut encoder = Encoder::new(Channels::Stereo, 128_000).unwrap();
        assert_eq!(encoder.bitrate().unwrap(), 128_000);
        let noise = |seed: usize| -> Vec<f32> {
            (0..SAMPLES_PER_FRAME * 2).map(|i| ((((i + seed) * 7919) % 1000) as f32 / 1000.0 - 0.5) * 0.8).collect()
        };
        let bytes = |enc: &mut Encoder| -> usize { (0..25).map(|f| enc.encode(&noise(f * 31)).unwrap().len()).sum() };
        let high = bytes(&mut encoder);
        encoder.set_bitrate(32_000).unwrap();
        assert_eq!(encoder.bitrate().unwrap(), 32_000);
        let low = bytes(&mut encoder);
        assert!(low * 2 < high, "32 kbps must produce far smaller packets than 128 kbps ({low} vs {high})");
        assert!(encoder.set_bitrate(1_000).is_err());
        assert!(encoder.set_bitrate(1_000_000).is_err());
        assert_eq!(encoder.bitrate().unwrap(), 32_000, "a rejected change keeps the previous bitrate");
    }
    #[test]
    fn invalid_input_is_rejected_and_reinitialization_is_safe() {
        for _ in 0..100 {
            assert!(Encoder::new(Channels::Mono, 0).is_err());
            let mut encoder = Encoder::new(Channels::Mono, 24_000).unwrap();
            assert!(encoder.encode(&[]).is_err());
            assert!(encoder.encode(&vec![f32::NAN; SAMPLES_PER_FRAME]).is_err());
            let packet = encoder.encode(&vec![0.0; SAMPLES_PER_FRAME]).unwrap();
            let mut decoder = Decoder::new(Channels::Mono).unwrap();
            assert!(decoder.decode(Some(&packet)).is_ok());
        }
    }
}
