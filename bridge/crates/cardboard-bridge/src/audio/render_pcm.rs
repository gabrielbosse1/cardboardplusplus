//! Playback-side PCM handling for a virtual microphone that is fed through an
//! ordinary playback endpoint (Windows: WASAPI shared mode into VB-CABLE's
//! "CABLE Input").
//!
//! The uplink produces 20 ms frames of 48 kHz mono s16le. A shared-mode
//! endpoint consumes whatever its mix format is (rate, channel count, sample
//! type are chosen by the user or the driver, not by us), at the device's own
//! pace. This module holds the platform-neutral pieces in between, so they
//! are unit-tested on every host:
//!
//! - [`parse_wave_format`]: reads a `WAVEFORMATEX` / `WAVEFORMATEXTENSIBLE`
//!   byte image into a [`MixFormat`] (refusing layouts we cannot write);
//! - [`JitterBuffer`]: the bounded queue between the network thread and the
//!   device-paced render thread (priming, underrun -> silence, overflow trim);
//! - [`Resampler`]: streaming 4-point (Catmull-Rom) interpolation from 48 kHz
//!   to the endpoint rate; exact pass-through at 48 kHz;
//! - [`Renderer`]: pulls from the buffer, resamples, maps mono onto the
//!   endpoint's channels and packs the endpoint's sample type.
use std::collections::VecDeque;

/// Rate of the decoded phone microphone.
pub const SOURCE_RATE: u32 = 48_000;

/// Sample containers a shared-mode mix format can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleKind {
    /// 32-bit IEEE float (what modern Windows engines mix in).
    F32,
    /// 16-bit signed integer.
    I16,
    /// 24-bit signed integer packed in 3 bytes.
    I24,
    /// 32-bit container holding 24 or 32 valid bits, left-justified.
    I32,
}

impl SampleKind {
    pub fn bytes(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I16 => 2,
            Self::I24 => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::F32 => "f32",
            Self::I16 => "s16",
            Self::I24 => "s24",
            Self::I32 => "s32",
        }
    }
}

/// An endpoint's shared-mode mix format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MixFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub kind: SampleKind,
    /// `dwChannelMask` (0 when the format did not carry one).
    pub channel_mask: u32,
}

impl MixFormat {
    pub fn block_align(&self) -> usize {
        self.kind.bytes() * self.channels as usize
    }

    pub fn describe(&self) -> String {
        format!("{} Hz, {} ch, {}", self.sample_rate, self.channels, self.kind.label())
    }
}

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// Trailing 12 bytes shared by the KSDATAFORMAT_SUBTYPE_* GUIDs
/// (`0000xxxx-0000-0010-8000-00aa00389b71` in memory order).
const KS_SUBTYPE_TAIL: [u8; 12] = [0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71];

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Parses the in-memory image of a `WAVEFORMATEX` (18 bytes plus `cbSize`
/// extra bytes; 40 bytes in total for `WAVEFORMATEXTENSIBLE`).
pub fn parse_wave_format(bytes: &[u8]) -> Result<MixFormat, String> {
    if bytes.len() < 16 {
        return Err(format!("wave format is {} bytes, need at least 16", bytes.len()));
    }
    let tag = u16_at(bytes, 0);
    let channels = u16_at(bytes, 2);
    let sample_rate = u32_at(bytes, 4);
    let block_align = u16_at(bytes, 12);
    let bits = u16_at(bytes, 14);
    let (subtype, valid_bits, channel_mask) = if tag == WAVE_FORMAT_EXTENSIBLE {
        if bytes.len() < 40 || u16_at(bytes, 16) < 22 {
            return Err("WAVE_FORMAT_EXTENSIBLE without its 22-byte extension".into());
        }
        // SubFormat GUID at offset 24: Data1 carries the format tag.
        if bytes[25..28] != [0, 0, 0] || bytes[28..40] != KS_SUBTYPE_TAIL {
            return Err("unsupported WAVE_FORMAT_EXTENSIBLE sub-format".into());
        }
        let valid = u16_at(bytes, 18);
        (u16::from(bytes[24]), if valid == 0 { bits } else { valid }, u32_at(bytes, 20))
    } else {
        (tag, bits, 0)
    };
    if sample_rate == 0 || channels == 0 || channels > 32 {
        return Err(format!("implausible mix format: {sample_rate} Hz, {channels} channels"));
    }
    let kind = match (subtype, bits) {
        (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleKind::F32,
        (WAVE_FORMAT_PCM, 16) => SampleKind::I16,
        (WAVE_FORMAT_PCM, 24) => SampleKind::I24,
        (WAVE_FORMAT_PCM, 32) if valid_bits == 24 || valid_bits == 32 => SampleKind::I32,
        _ => return Err(format!("unsupported sample layout (format tag {subtype}, {bits} bits, {valid_bits} valid)")),
    };
    if block_align as usize != kind.bytes() * channels as usize {
        return Err(format!("block align {block_align} does not match {channels} x {} bytes", kind.bytes()));
    }
    Ok(MixFormat { sample_rate, channels, kind, channel_mask })
}

/// Per-channel gain for a mono voice signal. Mono and stereo endpoints get
/// the voice on every channel; wider layouts get it on front left/right only
/// (the positions of those speakers in the interleave follow the mask's bit
/// order), so a recorder that downmixes does not hear it six times louder.
pub fn mono_channel_gains(format: &MixFormat) -> Vec<f32> {
    let n = format.channels as usize;
    if n <= 2 {
        return vec![1.0; n];
    }
    // FL and FR are the two lowest speaker bits, so whenever the mask has
    // both they occupy the first two interleave slots; without a usable mask
    // the first two channels are the conventional front pair as well.
    let mut gains = vec![0.0; n];
    gains[0] = 1.0;
    gains[1] = 1.0;
    gains
}

/// Bounded FIFO between the network thread (pushes 20 ms frames whenever
/// they arrive) and the render thread (pops at the device rate).
///
/// - Output starts only once `prime` samples are queued, which absorbs
///   network jitter; after running dry it re-primes (the gap is silence,
///   never stale audio replayed later).
/// - The queue never exceeds `capacity`: when a push would overflow it, the
///   oldest audio is dropped down to `prime` so latency snaps back instead
///   of staying high (sender clock faster than the device clock, or a
///   stalled endpoint).
#[derive(Debug)]
pub struct JitterBuffer {
    queue: VecDeque<i16>,
    capacity: usize,
    prime: usize,
    primed: bool,
    pub underruns: u64,
    pub overflows: u64,
}

impl JitterBuffer {
    pub fn new(prime: usize, capacity: usize) -> Self {
        assert!(prime > 0 && capacity > prime, "jitter buffer needs 0 < prime < capacity");
        Self { queue: VecDeque::with_capacity(capacity), capacity, prime, primed: false, underruns: 0, overflows: 0 }
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn is_primed(&self) -> bool {
        self.primed
    }

    /// Queues samples. Returns true when older audio had to be dropped.
    pub fn push(&mut self, samples: &[i16]) -> bool {
        let mut trimmed = false;
        if self.queue.len() + samples.len() > self.capacity {
            let keep = self.prime.saturating_sub(samples.len().min(self.prime));
            let drop = self.queue.len().saturating_sub(keep);
            self.queue.drain(..drop);
            self.overflows += 1;
            trimmed = true;
        }
        let room = self.capacity - self.queue.len();
        let take = samples.len().min(room);
        self.queue.extend(&samples[samples.len() - take..]);
        trimmed
    }

    /// Next sample for the device, or `None` (render silence) while priming
    /// or after running dry.
    pub fn pop(&mut self) -> Option<i16> {
        if !self.primed {
            if self.queue.len() < self.prime {
                return None;
            }
            self.primed = true;
        }
        match self.queue.pop_front() {
            Some(s) => Some(s),
            None => {
                self.primed = false;
                self.underruns += 1;
                None
            }
        }
    }

    /// Drops everything queued (stream restart, disable).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.primed = false;
    }
}

/// Streaming 48 kHz -> `out_rate` converter (4-point Catmull-Rom). Exact
/// pass-through (two samples of delay) when the rates match. Upsampling is
/// alias-free by construction; for the downsampling cases a shared-mode
/// endpoint realistically uses (44.1 kHz, or 32 kHz and above) the phone's
/// 24 kbps speech-mode Opus carries no content above the target Nyquist.
#[derive(Debug, Clone)]
pub struct Resampler {
    step: f64,
    frac: f64,
    hist: [f32; 4],
}

impl Resampler {
    pub fn new(out_rate: u32) -> Self {
        Self { step: f64::from(SOURCE_RATE) / f64::from(out_rate.max(1)), frac: 1.0, hist: [0.0; 4] }
    }

    /// Produces one output sample, pulling source samples from `src` as
    /// needed.
    pub fn next(&mut self, mut src: impl FnMut() -> f32) -> f32 {
        while self.frac >= 1.0 {
            self.hist.rotate_left(1);
            self.hist[3] = src();
            self.frac -= 1.0;
        }
        let t = self.frac as f32;
        let [y0, y1, y2, y3] = self.hist;
        let out = y1 + 0.5 * t * (y2 - y0 + t * (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3 + t * (3.0 * (y1 - y2) + y3 - y0)));
        self.frac += self.step;
        out
    }

    pub fn reset(&mut self) {
        self.frac = 1.0;
        self.hist = [0.0; 4];
    }
}

/// Packs one sample in `kind` (little endian) onto `out`.
pub fn pack_sample(v: f32, kind: SampleKind, out: &mut Vec<u8>) {
    let v = v.clamp(-1.0, 1.0);
    match kind {
        SampleKind::F32 => out.extend_from_slice(&v.to_le_bytes()),
        // 32768 is the scale the network samples are widened with, so 16-bit
        // audio at the source rate passes through unchanged.
        SampleKind::I16 => out.extend_from_slice(&((v * 32768.0).round().min(32767.0) as i16).to_le_bytes()),
        SampleKind::I24 => {
            let s = (v * 8_388_607.0).round() as i32;
            out.extend_from_slice(&s.to_le_bytes()[..3]);
        }
        SampleKind::I32 => out.extend_from_slice(&((f64::from(v) * 2_147_483_647.0).round() as i32).to_le_bytes()),
    }
}

/// Converts buffered phone audio into device frames in a mix format.
#[derive(Debug, Clone)]
pub struct Renderer {
    format: MixFormat,
    gains: Vec<f32>,
    resampler: Resampler,
}

impl Renderer {
    pub fn new(format: MixFormat) -> Self {
        Self { gains: mono_channel_gains(&format), resampler: Resampler::new(format.sample_rate), format }
    }

    pub fn format(&self) -> &MixFormat {
        &self.format
    }

    /// Appends `frames` device frames to `out` (cleared first). Returns how
    /// many of the source samples consumed were real audio rather than
    /// priming/underrun silence.
    pub fn render(&mut self, frames: usize, buffer: &mut JitterBuffer, out: &mut Vec<u8>) -> usize {
        out.clear();
        out.reserve(frames * self.format.block_align());
        let mut real = 0usize;
        for _ in 0..frames {
            let v = self.resampler.next(|| match buffer.pop() {
                Some(s) => {
                    real += 1;
                    f32::from(s) / 32768.0
                }
                None => 0.0,
            });
            for &g in &self.gains {
                pack_sample(v * g, self.format.kind, out);
            }
        }
        real
    }

    /// Forgets interpolation history (after a discard).
    pub fn reset(&mut self) {
        self.resampler.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wfx(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let align = channels * bits / 8;
        let mut b = Vec::new();
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
        b.extend_from_slice(&align.to_le_bytes());
        b.extend_from_slice(&bits.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b
    }

    fn wfext(channels: u16, rate: u32, bits: u16, valid: u16, mask: u32, sub: u8) -> Vec<u8> {
        let mut b = wfx(WAVE_FORMAT_EXTENSIBLE, channels, rate, bits);
        b[16..18].copy_from_slice(&22u16.to_le_bytes());
        b.extend_from_slice(&valid.to_le_bytes());
        b.extend_from_slice(&mask.to_le_bytes());
        b.extend_from_slice(&[sub, 0, 0, 0]);
        b.extend_from_slice(&KS_SUBTYPE_TAIL);
        b
    }

    #[test]
    fn parses_the_formats_shared_mode_endpoints_report() {
        let f = parse_wave_format(&wfext(2, 48_000, 32, 32, 0x3, 3)).unwrap();
        assert_eq!(f, MixFormat { sample_rate: 48_000, channels: 2, kind: SampleKind::F32, channel_mask: 3 });
        assert_eq!(f.block_align(), 8);
        assert_eq!(f.describe(), "48000 Hz, 2 ch, f32");
        assert_eq!(parse_wave_format(&wfext(1, 44_100, 32, 32, 0x4, 3)).unwrap().sample_rate, 44_100);
        assert_eq!(parse_wave_format(&wfext(2, 96_000, 16, 16, 0x3, 1)).unwrap().kind, SampleKind::I16);
        assert_eq!(parse_wave_format(&wfext(2, 48_000, 24, 24, 0x3, 1)).unwrap().kind, SampleKind::I24);
        assert_eq!(parse_wave_format(&wfext(8, 48_000, 32, 24, 0x63F, 1)).unwrap().kind, SampleKind::I32);
        assert_eq!(parse_wave_format(&wfx(WAVE_FORMAT_IEEE_FLOAT, 2, 48_000, 32)).unwrap().kind, SampleKind::F32);
        assert_eq!(parse_wave_format(&wfx(WAVE_FORMAT_PCM, 1, 16_000, 16)).unwrap().channels, 1);
    }

    #[test]
    fn refuses_layouts_it_cannot_write() {
        assert!(parse_wave_format(&[0; 10]).is_err());
        assert!(parse_wave_format(&wfx(WAVE_FORMAT_PCM, 2, 48_000, 8)).is_err(), "8-bit");
        assert!(parse_wave_format(&wfx(0x55, 2, 48_000, 16)).is_err(), "MP3 tag");
        assert!(parse_wave_format(&wfext(2, 48_000, 32, 20, 3, 1)).is_err(), "20 valid bits");
        assert!(parse_wave_format(&wfext(2, 48_000, 32, 32, 3, 2)).is_err(), "ADPCM subtype");
        let mut short = wfext(2, 48_000, 32, 32, 3, 3);
        short.truncate(30);
        assert!(parse_wave_format(&short).is_err());
        let mut bad_guid = wfext(2, 48_000, 32, 32, 3, 3);
        bad_guid[39] ^= 0xFF;
        assert!(parse_wave_format(&bad_guid).is_err());
        let mut bad_align = wfx(WAVE_FORMAT_PCM, 2, 48_000, 16);
        bad_align[12] = 3;
        assert!(parse_wave_format(&bad_align).is_err());
        assert!(parse_wave_format(&wfx(WAVE_FORMAT_PCM, 0, 48_000, 16)).is_err());
    }

    #[test]
    fn mono_voice_lands_on_front_pair_only() {
        let fmt = |channels, channel_mask| MixFormat { sample_rate: 48_000, channels, kind: SampleKind::F32, channel_mask };
        assert_eq!(mono_channel_gains(&fmt(1, 0x4)), vec![1.0]);
        assert_eq!(mono_channel_gains(&fmt(2, 0x3)), vec![1.0, 1.0]);
        assert_eq!(mono_channel_gains(&fmt(6, 0x3F)), vec![1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(mono_channel_gains(&fmt(8, 0x63F)), vec![1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(mono_channel_gains(&fmt(4, 0)), vec![1.0, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn jitter_buffer_primes_underruns_to_silence_and_reprimes() {
        let mut j = JitterBuffer::new(4, 16);
        j.push(&[1, 2, 3]);
        assert_eq!(j.pop(), None, "not primed yet");
        j.push(&[4]);
        assert_eq!((j.pop(), j.pop(), j.pop(), j.pop()), (Some(1), Some(2), Some(3), Some(4)));
        assert_eq!(j.pop(), None, "dry");
        assert_eq!(j.underruns, 1);
        assert!(!j.is_primed());
        j.push(&[5, 6]);
        assert_eq!(j.pop(), None, "re-priming after the underrun");
        j.push(&[7, 8]);
        assert_eq!(j.pop(), Some(5));
        j.clear();
        assert_eq!(j.pop(), None);
        assert!(j.is_empty());
    }

    #[test]
    fn jitter_buffer_overflow_drops_oldest_and_bounds_latency() {
        let mut j = JitterBuffer::new(4, 10);
        assert!(!j.push(&[0, 1, 2, 3, 4, 5, 6, 7]));
        assert!(j.push(&[8, 9, 10]), "11 > capacity 10");
        assert_eq!(j.overflows, 1);
        assert!(j.len() <= 10);
        // The newest audio survives, the oldest goes.
        let mut drained = Vec::new();
        while let Some(s) = j.pop() { drained.push(s); }
        assert_eq!(drained.last(), Some(&10));
        assert!(!drained.contains(&0));
        assert!(drained.len() <= 4, "latency snapped back to the prime level: {drained:?}");
        // A single push larger than the whole capacity keeps its tail.
        let mut j = JitterBuffer::new(2, 5);
        j.push(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(j.len(), 5);
        assert_eq!(j.pop(), Some(4));
    }

    #[test]
    fn resampler_passes_48k_through_exactly() {
        let src: Vec<f32> = (0..64).map(|i| ((i * 37 % 19) as f32 - 9.0) / 10.0).collect();
        let mut it = src.iter().copied();
        let mut r = Resampler::new(48_000);
        let out: Vec<f32> = (0..66).map(|_| r.next(|| it.next().unwrap_or(0.0))).collect();
        assert_eq!(&out[2..66], &src[..], "two samples of delay, otherwise bit-exact");
    }

    fn goertzel(x: &[f32], rate: f32, freq: f32) -> f32 {
        let w = 2.0 * std::f32::consts::PI * freq / rate;
        let c = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        for &v in x {
            let s0 = v + c * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        (s1 * s1 + s2 * s2 - c * s1 * s2).sqrt() * 2.0 / x.len() as f32
    }

    #[test]
    fn resampler_preserves_pitch_and_level_at_other_rates() {
        for out_rate in [44_100u32, 96_000, 32_000, 192_000] {
            let mut n = 0u64;
            let mut r = Resampler::new(out_rate);
            let frames = out_rate as usize; // one second
            let out: Vec<f32> = (0..frames)
                .map(|_| r.next(|| {
                    let v = (2.0 * std::f64::consts::PI * 1000.0 * n as f64 / 48_000.0).sin() as f32 * 0.5;
                    n += 1;
                    v
                }))
                .collect();
            let tail = &out[out_rate as usize / 10..];
            let at = goertzel(tail, out_rate as f32, 1000.0);
            let off = goertzel(tail, out_rate as f32, 1300.0);
            assert!((at - 0.5).abs() < 0.01, "{out_rate} Hz: 1 kHz amplitude {at}");
            assert!(off < 0.005, "{out_rate} Hz: leakage at 1.3 kHz {off}");
            let consumed = n as f64;
            let expected = frames as f64 * 48_000.0 / out_rate as f64;
            assert!((consumed - expected).abs() < 4.0, "{out_rate} Hz consumed {consumed} for {expected}");
        }
    }

    #[test]
    fn packs_every_sample_type() {
        let mut out = Vec::new();
        pack_sample(1.5, SampleKind::I16, &mut out);
        pack_sample(-1.0, SampleKind::I16, &mut out);
        assert_eq!(out, [0xFF, 0x7F, 0x00, 0x80]);
        out.clear();
        pack_sample(0.5, SampleKind::I24, &mut out);
        assert_eq!(out, [0x00, 0x00, 0x40]);
        out.clear();
        pack_sample(-1.0, SampleKind::I32, &mut out);
        assert_eq!(i32::from_le_bytes(out[..4].try_into().unwrap()), -i32::MAX);
        out.clear();
        pack_sample(0.25, SampleKind::F32, &mut out);
        assert_eq!(f32::from_le_bytes(out[..4].try_into().unwrap()), 0.25);
    }

    #[test]
    fn renderer_widens_mono_and_renders_silence_while_priming() {
        let fmt = MixFormat { sample_rate: 48_000, channels: 2, kind: SampleKind::I16, channel_mask: 3 };
        let mut r = Renderer::new(fmt);
        let mut j = JitterBuffer::new(960, 9_600);
        let mut out = Vec::new();
        assert_eq!(r.render(480, &mut j, &mut out), 0);
        assert_eq!(out.len(), 480 * 4);
        assert!(out.iter().all(|&b| b == 0), "priming renders silence");
        let frame: Vec<i16> = (0..960).map(|i| (i as i16 - 480) * 60).collect();
        j.push(&frame);
        let real = r.render(960, &mut j, &mut out);
        assert_eq!(real, 960);
        let samples: Vec<i16> = out.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        for pair in samples.chunks_exact(2) { assert_eq!(pair[0], pair[1], "both channels carry the voice"); }
        // Two samples of interpolation delay, then the frame verbatim.
        let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
        assert_eq!(&left[2..], &frame[..958]);
        // Dry again: silence plus one counted underrun.
        r.render(100, &mut j, &mut out);
        assert_eq!(j.underruns, 1);
    }

    #[test]
    fn renderer_handles_resampled_surround_float() {
        let fmt = MixFormat { sample_rate: 44_100, channels: 6, kind: SampleKind::F32, channel_mask: 0x3F };
        let mut r = Renderer::new(fmt);
        let mut j = JitterBuffer::new(960, 48_000);
        let tone: Vec<i16> = (0..48_000).map(|i| ((i as f32 * 0.05).sin() * 16_000.0) as i16).collect();
        j.push(&tone);
        let mut out = Vec::new();
        let real = r.render(44_100 / 2, &mut j, &mut out);
        assert!((real as i64 - 24_000).abs() <= 4, "consumed {real} source samples for 0.5 s");
        let v: Vec<f32> = out.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        assert_eq!(v.len(), 44_100 / 2 * 6);
        for fr in v.chunks_exact(6) {
            assert_eq!(fr[0], fr[1]);
            assert!(fr[2..].iter().all(|&s| s == 0.0));
        }
        assert!(v.iter().step_by(6).any(|&s| s > 0.4));
    }
}
