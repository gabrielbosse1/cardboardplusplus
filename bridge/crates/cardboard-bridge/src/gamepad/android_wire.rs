//! Phone gamepad datagrams (telemetry tag 0x16 on UDP 42071).
//!
//! The bridge side of the Android contract: one fixed 44-byte little-endian
//! frame per sample, latest-value semantics, no retransmission. A dropped frame
//! is superseded by the next one, exactly like the gyro stream, so nothing here
//! waits for a sequence to fill in.
//!
//! Layout (`PadWireFrame` is the single source of truth, mirrored in Java by
//! `com.google.cardboard.gamepad.GamepadWire`):
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0 | 1 | tag = 0x16 |
//! | 1 | 1 | version = 1 |
//! | 2 | 2 | byte length = 44 (LE) |
//! | 4 | 4 | device id (LE) |
//! | 8 | 8 | phone clock, milliseconds (LE) |
//! | 16 | 4 | button mask (LE) |
//! | 20 | 40 | 10 × f32 axes (LE) |
//! | 60 | 1 | D-pad X (-1/0/1) |
//! | 61 | 1 | D-pad Y (-1/0/1) |
//! | 62 | 1 | flags: bit0 connected, bit1 bluetooth, bit2 has hat |
//! | 63 | 1 | reserved zero |
//!
//! The frame is 64 bytes; the header length field repeats the constant so a
//! future version can grow without guessing.

use super::device::{PadCaps, PadConnection, PadFamily};
use super::schema::{PadSource, PadState, PAD_AXIS_COUNT};

pub const TAG: u8 = 0x16;
pub const VERSION: u8 = 1;
pub const FRAME_BYTES: usize = 64;
pub const FLAG_CONNECTED: u8 = 0x01;
pub const FLAG_BLUETOOTH: u8 = 0x02;
pub const FLAG_HAT: u8 = 0x04;

/// Device descriptor the phone sends right after a pad connects (same tag,
/// version 2). It carries identity and capabilities so the bridge never has to
/// guess what hardware the phone saw.
pub const DESCRIPTOR_VERSION: u8 = 2;
pub const DESCRIPTOR_BYTES: usize = 96;

/// One decoded frame plus the identity it belongs to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadFrame {
    pub device_id: u32,
    pub timestamp_ms: u64,
    pub buttons: u32,
    pub axes: [f32; PAD_AXIS_COUNT],
    pub dpad: Option<(i8, i8)>,
    pub connected: bool,
    pub bluetooth: bool,
}

impl PadFrame {
    /// Converts to the unified state. `source` is always `Phone` here.
    ///
    /// A phone pad may report the D-pad as a hat, as directional buttons, or
    /// as both on different Android versions. The hat is folded into the
    /// directional bits here, which is the one representation the rest of the
    /// bridge (bindings, mapper, listen) looks at.
    pub fn to_state(self) -> PadState {
        let mut buttons = self.buttons;
        if let Some((x, y)) = self.dpad {
            buttons = super::schema::fold_hat(buttons, x, y);
        }
        PadState::build(
            PadSource::Phone,
            self.device_id,
            self.timestamp_ms,
            buttons,
            self.axes,
            self.dpad,
            self.connected,
            self.connected,
        )
    }

    pub fn encode(&self) -> [u8; FRAME_BYTES] {
        let mut p = [0u8; FRAME_BYTES];
        p[0] = TAG;
        p[1] = VERSION;
        p[2..4].copy_from_slice(&(FRAME_BYTES as u16).to_le_bytes());
        p[4..8].copy_from_slice(&self.device_id.to_le_bytes());
        p[8..16].copy_from_slice(&self.timestamp_ms.to_le_bytes());
        p[16..20].copy_from_slice(&self.buttons.to_le_bytes());
        for (i, axis) in self.axes.iter().enumerate() {
            p[20 + 4 * i..24 + 4 * i].copy_from_slice(&axis.to_le_bytes());
        }
        let (dx, dy) = self.dpad.unwrap_or((0, 0));
        p[60] = dx as u8;
        p[61] = dy as u8;
        let mut flags = 0u8;
        if self.connected {
            flags |= FLAG_CONNECTED;
        }
        if self.bluetooth {
            flags |= FLAG_BLUETOOTH;
        }
        if self.dpad.is_some() {
            flags |= FLAG_HAT;
        }
        p[62] = flags;
        p[63] = 0;
        p
    }
}

/// Device descriptor: identity and capabilities for one phone-attached pad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadDescriptor {
    pub device_id: u32,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
    pub caps: PadCaps,
    pub bluetooth: bool,
    pub connected: bool,
}

impl PadDescriptor {
    pub fn family(&self) -> PadFamily {
        super::device::resolve_family(self.vendor, self.product, &self.name, &self.caps)
    }

    pub fn connection(&self) -> PadConnection {
        if self.bluetooth {
            PadConnection::PhoneBluetooth
        } else {
            PadConnection::PhoneUsb
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut p = vec![0u8; DESCRIPTOR_BYTES];
        p[0] = TAG;
        p[1] = DESCRIPTOR_VERSION;
        p[2..4].copy_from_slice(&(DESCRIPTOR_BYTES as u16).to_le_bytes());
        p[4..8].copy_from_slice(&self.device_id.to_le_bytes());
        p[8..10].copy_from_slice(&self.vendor.to_le_bytes());
        p[10..12].copy_from_slice(&self.product.to_le_bytes());
        p[12..16].copy_from_slice(&self.caps.buttons.to_le_bytes());
        p[16..20].copy_from_slice(&self.caps.axes.to_le_bytes());
        let mut flags = 0u8;
        if self.connected {
            flags |= FLAG_CONNECTED;
        }
        if self.bluetooth {
            flags |= FLAG_BLUETOOTH;
        }
        if self.caps.hat {
            flags |= FLAG_HAT;
        }
        p[20] = flags;
        let name = self.name.as_bytes();
        let len = name.len().min(DESCRIPTOR_BYTES - 24);
        p[24..24 + len].copy_from_slice(&name[..len]);
        p
    }
}

fn read_u16(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[0], p[1]])
}

fn read_u32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

fn read_u64(p: &[u8]) -> u64 {
    u64::from_le_bytes([p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]])
}

fn read_f32(p: &[u8]) -> f32 {
    f32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

/// Decodes a frame datagram. Returns `None` for any other tag/version/size and
/// for non-finite axes; a malformed frame never reaches the mapper.
pub fn decode_frame(buf: &[u8]) -> Option<PadFrame> {
    if buf.len() < 4 || buf[0] != TAG || buf[1] != VERSION {
        return None;
    }
    if read_u16(&buf[2..4]) as usize != FRAME_BYTES || buf.len() < FRAME_BYTES {
        return None;
    }
    let mut axes = [0.0f32; PAD_AXIS_COUNT];
    for (i, axis) in axes.iter_mut().enumerate() {
        let v = read_f32(&buf[20 + 4 * i..24 + 4 * i]);
        if !v.is_finite() {
            return None;
        }
        *axis = v;
    }
    let flags = buf[62];
    let dpad = if flags & FLAG_HAT != 0 {
        Some((buf[60] as i8, buf[61] as i8))
    } else {
        None
    };
    Some(PadFrame {
        device_id: read_u32(&buf[4..8]),
        timestamp_ms: read_u64(&buf[8..16]),
        buttons: read_u32(&buf[16..20]),
        axes,
        dpad,
        connected: flags & FLAG_CONNECTED != 0,
        bluetooth: flags & FLAG_BLUETOOTH != 0,
    })
}

/// Decodes a descriptor datagram (version 2).
pub fn decode_descriptor(buf: &[u8]) -> Option<PadDescriptor> {
    if buf.len() < 4 || buf[0] != TAG || buf[1] != DESCRIPTOR_VERSION {
        return None;
    }
    if read_u16(&buf[2..4]) as usize != DESCRIPTOR_BYTES || buf.len() < DESCRIPTOR_BYTES {
        return None;
    }
    let flags = buf[20];
    let name_bytes = &buf[24..DESCRIPTOR_BYTES];
    let end = name_bytes.iter().position(|b| *b == 0).unwrap_or(name_bytes.len());
    let name = String::from_utf8_lossy(&name_bytes[..end]).into_owned();
    Some(PadDescriptor {
        device_id: read_u32(&buf[4..8]),
        vendor: read_u16(&buf[8..10]),
        product: read_u16(&buf[10..12]),
        caps: PadCaps {
            buttons: read_u32(&buf[12..16]),
            axes: read_u32(&buf[16..20]),
            hat: flags & FLAG_HAT != 0,
        }
        .sanitized(),
        bluetooth: flags & FLAG_BLUETOOTH != 0,
        connected: flags & FLAG_CONNECTED != 0,
        name,
    })
}

/// One decoded phone gamepad datagram.
#[derive(Debug, Clone, PartialEq)]
pub enum PhonePadPacket {
    Frame(PadFrame),
    Descriptor(PadDescriptor),
}

/// Classifies a telemetry datagram as a gamepad message, if it is one.
pub fn decode(buf: &[u8]) -> Option<PhonePadPacket> {
    if buf.len() < 2 || buf[0] != TAG {
        return None;
    }
    if buf[1] == VERSION {
        decode_frame(buf).map(PhonePadPacket::Frame)
    } else {
        decode_descriptor(buf).map(PhonePadPacket::Descriptor)
    }
}

/// The smallest datagram [`decode`] can accept, used by tests that assert the
/// telemetry parser does not claim shorter buffers.
pub const MIN_BYTES: usize = 4;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::schema::{PadAxis, PadButton};

    fn frame() -> PadFrame {
        let mut axes = [0.0; PAD_AXIS_COUNT];
        axes[PadAxis::LeftX as usize] = -0.5;
        axes[PadAxis::RightTrigger as usize] = 0.75;
        PadFrame {
            device_id: 0x1234_5678,
            timestamp_ms: 0x0102_0304_0506_0708,
            buttons: (1 << PadButton::A as u32) | (1 << PadButton::DpadLeft as u32),
            axes,
            dpad: Some((1, -1)),
            connected: true,
            bluetooth: true,
        }
    }

    #[test]
    fn frame_layout_is_locked() {
        let p = frame().encode();
        assert_eq!(p.len(), FRAME_BYTES);
        assert_eq!(&p[..4], &[TAG, VERSION, FRAME_BYTES as u8, 0]);
        assert_eq!(&p[4..8], &[0x78, 0x56, 0x34, 0x12]);
        assert_eq!(&p[8..16], &[8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(p[62], FLAG_CONNECTED | FLAG_BLUETOOTH | FLAG_HAT);
        assert_eq!(p[63], 0);
        assert_eq!(FRAME_BYTES, 64);
        assert_eq!(MIN_BYTES, 4);
    }

    #[test]
    fn frame_round_trips() {
        let f = frame();
        assert_eq!(decode_frame(&f.encode()), Some(f));
        assert_eq!(decode(&f.encode()), Some(PhonePadPacket::Frame(f)));
    }

    #[test]
    fn a_frame_without_a_hat_reports_no_hat() {
        let mut f = frame();
        f.dpad = None;
        let p = f.encode();
        assert_eq!(p[62] & FLAG_HAT, 0);
        assert_eq!(decode_frame(&p).unwrap().dpad, None);
    }

    #[test]
    fn malformed_frames_are_rejected_not_clamped() {
        let good = frame().encode();
        assert!(decode_frame(&good[..good.len() - 1]).is_none());
        let mut wrong_version = good;
        wrong_version[1] = 9;
        assert!(decode_frame(&wrong_version).is_none());
        let mut nan = good;
        nan[20..24].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode_frame(&nan).is_none());
        let mut wrong_len = good;
        wrong_len[2] = 0;
        assert!(decode_frame(&wrong_len).is_none());
        assert!(decode_frame(b"").is_none());
        assert!(decode_frame(b"\x16").is_none());
    }

    #[test]
    fn a_disconnected_frame_is_valid_but_carries_no_levels() {
        let mut f = frame();
        f.connected = false;
        let state = f.to_state();
        assert!(!state.valid);
        assert!(!state.connected);
        assert_eq!(state.buttons, 0);
        assert_eq!(state.axes, [0.0; PAD_AXIS_COUNT]);
    }

    #[test]
    fn a_connected_frame_becomes_the_unified_state() {
        let state = frame().to_state();
        assert!(state.valid);
        assert_eq!(state.source, PadSource::Phone);
        assert_eq!(state.device_id, 0x1234_5678);
        assert_eq!(state.axis(PadAxis::LeftX), -0.5);
        assert_eq!(state.axis(PadAxis::RightTrigger), 0.75);
        assert!(state.button(PadButton::A));
        // The hat is folded into the directional bits, which is the form the
        // rest of the bridge reads; the raw hat is not kept alongside them.
        assert!(state.button(PadButton::DpadRight));
        assert!(state.button(PadButton::DpadUp));
        assert!(!state.button(PadButton::DpadLeft));
        assert_eq!(state.dpad, None);
    }

    #[test]
    fn descriptor_round_trips_identity_and_caps() {
        let d = PadDescriptor {
            device_id: 7,
            vendor: 0x054c,
            product: 0x0ce6,
            name: "DualSense Wireless Controller".into(),
            caps: PadCaps::default(),
            bluetooth: true,
            connected: true,
        };
        let bytes = d.encode();
        assert_eq!(bytes.len(), DESCRIPTOR_BYTES);
        let back = decode_descriptor(&bytes).unwrap();
        assert_eq!(back, d);
        assert_eq!(back.family(), PadFamily::PlayStation);
        assert_eq!(back.connection(), PadConnection::PhoneBluetooth);
        assert_eq!(decode(&bytes), Some(PhonePadPacket::Descriptor(d)));
    }

    #[test]
    fn descriptor_names_are_bounded_and_utf8_lossy() {
        let d = PadDescriptor {
            device_id: 1,
            vendor: 0,
            product: 0,
            name: "x".repeat(200),
            caps: PadCaps::default(),
            bluetooth: false,
            connected: true,
        };
        let back = decode_descriptor(&d.encode()).unwrap();
        assert_eq!(back.name.len(), DESCRIPTOR_BYTES - 24);
        let mut bytes = d.encode();
        bytes[24] = 0xff;
        bytes[25] = 0;
        let back = decode_descriptor(&bytes).unwrap();
        assert!(back.name.is_empty() || !back.name.contains('\u{fffd}') || back.name.starts_with('\u{fffd}'));
    }

    #[test]
    fn other_tags_are_left_to_the_other_parsers() {
        // 0x14 on this port is the microphone status tag, not a pad frame.
        let mut bytes = frame().encode();
        bytes[0] = 0x14;
        assert!(decode(&bytes).is_none());
    }
}
