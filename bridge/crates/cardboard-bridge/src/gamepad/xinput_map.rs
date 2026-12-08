//! Pure translation from XInput state to the unified schema.
//!
//! XInput already reports a fixed layout: two sticks in `[-32768, 32767]` with
//! Y down, two triggers in `[0, 255]`, and sixteen button bits. Nothing here
//! is guessed from a device name, so every XInput pad produces identical
//! normalized data.

use super::schema::{PadAxis, PadButton, PAD_AXIS_COUNT};

/// `XINPUT_GAMEPAD_*` bits, in the order the API documents them.
pub mod bit {
    pub const DPAD_UP: u16 = 0x0001;
    pub const DPAD_DOWN: u16 = 0x0002;
    pub const DPAD_LEFT: u16 = 0x0004;
    pub const DPAD_RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LEFT_THUMB: u16 = 0x0040;
    pub const RIGHT_THUMB: u16 = 0x0080;
    pub const LEFT_SHOULDER: u16 = 0x0100;
    pub const RIGHT_SHOULDER: u16 = 0x0200;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
    /// The guide "button" is not part of `XINPUT_GAMEPAD`; XInput reports it
    /// only through the undocumented 0x0400 bit on some drivers, so it is
    /// exposed as an extra button rather than claimed as Guide.
    pub const GUIDE_HIDDEN: u16 = 0x0400;
}

/// Raw XInput packet, already unpacked from `XINPUT_STATE.dwGamepad`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawXInput {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

/// Which XInput button bits map to logical buttons.
pub fn button_for() -> [(u16, PadButton); 14] {
    [
        (bit::A, PadButton::A),
        (bit::B, PadButton::B),
        (bit::X, PadButton::X),
        (bit::Y, PadButton::Y),
        (bit::DPAD_UP, PadButton::DpadUp),
        (bit::DPAD_DOWN, PadButton::DpadDown),
        (bit::DPAD_LEFT, PadButton::DpadLeft),
        (bit::DPAD_RIGHT, PadButton::DpadRight),
        (bit::START, PadButton::Start),
        (bit::BACK, PadButton::Back),
        (bit::LEFT_THUMB, PadButton::LeftStick),
        (bit::RIGHT_THUMB, PadButton::RightStick),
        (bit::LEFT_SHOULDER, PadButton::LeftShoulder),
        (bit::RIGHT_SHOULDER, PadButton::RightShoulder),
    ]
}

/// Converts one packet into `(buttons, axes)` in the unified domain.
pub fn state(raw: RawXInput) -> (u32, [f32; PAD_AXIS_COUNT]) {
    let mut buttons = 0u32;
    for (mask, button) in button_for() {
        if raw.buttons & mask != 0 {
            buttons |= 1 << button as u32;
        }
    }
    if raw.buttons & bit::GUIDE_HIDDEN != 0 {
        buttons |= 1 << PadButton::Misc1 as u32;
    }
    let mut axes = [0.0; PAD_AXIS_COUNT];
    axes[PadAxis::LeftX as usize] = stick(raw.thumb_lx);
    // XInput Y is positive downwards; the schema is Y up.
    axes[PadAxis::LeftY as usize] = -stick(raw.thumb_ly);
    axes[PadAxis::RightX as usize] = stick(raw.thumb_rx);
    axes[PadAxis::RightY as usize] = -stick(raw.thumb_ry);
    axes[PadAxis::LeftTrigger as usize] = raw.left_trigger as f32 / 255.0;
    axes[PadAxis::RightTrigger as usize] = raw.right_trigger as f32 / 255.0;
    (buttons, axes)
}

/// `i16` stick travel to `[-1, 1]`, without a deadzone (the binding owns it).
pub fn stick(v: i16) -> f32 {
    if v >= 0 {
        (v as f32 / i16::MAX as f32).clamp(0.0, 1.0)
    } else {
        (v as f32 / 32768.0).clamp(-1.0, 0.0)
    }
}

/// Capabilities XInput guarantees: everything in `PadCaps::conventional`.
pub fn caps() -> super::device::PadCaps {
    super::device::PadCaps::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_of(raw: RawXInput) -> (u32, [f32; PAD_AXIS_COUNT]) {
        state(raw)
    }

    #[test]
    fn the_four_face_buttons_keep_their_positions() {
        let counts = [bit::A, bit::B, bit::X, bit::Y];
        let expected = [PadButton::A, PadButton::B, PadButton::X, PadButton::Y];
        for (mask, button) in counts.iter().zip(expected) {
            let (buttons, _) = state_of(RawXInput { buttons: *mask, ..Default::default() });
            assert_eq!(buttons, 1 << button as u32);
        }
    }

    #[test]
    fn dpad_bits_and_shoulders_and_menu_are_mapped() {
        let all = bit::DPAD_UP
            | bit::DPAD_DOWN
            | bit::DPAD_LEFT
            | bit::DPAD_RIGHT
            | bit::LEFT_SHOULDER
            | bit::RIGHT_SHOULDER
            | bit::START
            | bit::BACK
            | bit::LEFT_THUMB
            | bit::RIGHT_THUMB;
        let (buttons, axes) = state_of(RawXInput { buttons: all, ..Default::default() });
        for button in [
            PadButton::DpadUp,
            PadButton::DpadDown,
            PadButton::DpadLeft,
            PadButton::DpadRight,
            PadButton::LeftShoulder,
            PadButton::RightShoulder,
            PadButton::Start,
            PadButton::Back,
            PadButton::LeftStick,
            PadButton::RightStick,
        ] {
            assert!(buttons & (1 << button as u32) != 0, "{button:?}");
        }
        assert!(axes.iter().all(|v| *v == 0.0), "buttons do not move axes");
    }

    #[test]
    fn triggers_use_the_full_zero_one_range() {
        let (_, axes) = state_of(RawXInput { left_trigger: 255, right_trigger: 64, ..Default::default() });
        assert_eq!(axes[PadAxis::LeftTrigger as usize], 1.0);
        assert!((axes[PadAxis::RightTrigger as usize] - 0.251).abs() < 0.01);
    }

    #[test]
    fn the_y_axis_is_flipped_to_y_up() {
        let (_, axes) = state_of(RawXInput { thumb_ly: 32767, ..Default::default() });
        assert!(axes[PadAxis::LeftY as usize] < -0.99, "pushing down is negative");
        let (_, axes) = state_of(RawXInput { thumb_ly: -32768, ..Default::default() });
        assert!(axes[PadAxis::LeftY as usize] > 0.99, "pushing up is positive");
        let (_, axes) = state_of(RawXInput { thumb_lx: 32767, ..Default::default() });
        assert!((axes[PadAxis::LeftX as usize] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn the_asymmetric_i16_range_does_not_clip() {
        assert!((stick(i16::MAX) - 1.0).abs() < 1e-4);
        assert_eq!(stick(-32768), -1.0);
        assert_eq!(stick(0), 0.0);
    }

    #[test]
    fn the_guide_bit_becomes_an_extra_button_not_a_fake_guide() {
        let (buttons, _) = state_of(RawXInput { buttons: bit::GUIDE_HIDDEN, ..Default::default() });
        assert_eq!(buttons, 1 << PadButton::Misc1 as u32);
        assert_eq!(buttons & (1 << PadButton::Guide as u32), 0);
    }

    #[test]
    fn caps_are_the_conventional_set() {
        let caps = caps();
        for button in [PadButton::A, PadButton::B, PadButton::X, PadButton::Y, PadButton::DpadUp] {
            assert!(caps.has_button(button));
        }
        for axis in [PadAxis::LeftX, PadAxis::RightY, PadAxis::LeftTrigger] {
            assert!(caps.has_axis(axis));
        }
        // No extra axes are claimed.
        assert!(!caps.has_axis(PadAxis::Misc1));
    }
}
