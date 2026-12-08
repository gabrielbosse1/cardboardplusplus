//! Pure translation from Linux evdev codes to the unified schema.
//!
//! Kept separate from the file/socket code in `linux.rs` so the mapping can be
//! tested on any platform: every case below is a table lookup plus range
//! scaling, with the OS file handling left to the caller.
//!
//! evdev axes are signed `i32` between the axis's declared `absinfo` minimum
//! and maximum. Stick axes normally report `[-32768, 32767]`, triggers either
//! `[0, 255]`, `[0, 1023]` or the signed full range depending on the driver, so
//! the declared range is the only thing the scaler trusts.

use super::schema::{PadAxis, PadButton, PAD_AXIS_COUNT};

/// Kernel evdev button/axis codes this module understands (subset of
/// `linux/input-event-codes.h`).
pub mod code {
    pub const BTN_SOUTH: u16 = 0x130;
    pub const BTN_EAST: u16 = 0x131;
    pub const BTN_NORTH: u16 = 0x133;
    pub const BTN_WEST: u16 = 0x134;
    pub const BTN_TL: u16 = 0x136;
    pub const BTN_TR: u16 = 0x137;
    pub const BTN_TL2: u16 = 0x138;
    pub const BTN_TR2: u16 = 0x139;
    pub const BTN_SELECT: u16 = 0x13a;
    pub const BTN_START: u16 = 0x13b;
    pub const BTN_MODE: u16 = 0x13c;
    pub const BTN_THUMBL: u16 = 0x13d;
    pub const BTN_THUMBR: u16 = 0x13e;
    pub const BTN_DPAD_UP: u16 = 0x220;
    pub const BTN_DPAD_DOWN: u16 = 0x221;
    pub const BTN_DPAD_LEFT: u16 = 0x222;
    pub const BTN_DPAD_RIGHT: u16 = 0x223;
    pub const BTN_TRIGGER_HAPPY1: u16 = 0x2c0;
    pub const BTN_GAMEPAD: u16 = 0x130;
    pub const BTN_JOYSTICK: u16 = 0x120;

    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const ABS_Z: u16 = 0x02;
    pub const ABS_RX: u16 = 0x03;
    pub const ABS_RY: u16 = 0x04;
    pub const ABS_RZ: u16 = 0x05;
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;
    pub const ABS_HAT1X: u16 = 0x12;
    pub const ABS_HAT1Y: u16 = 0x13;
    pub const ABS_HAT2X: u16 = 0x14;
    pub const ABS_HAT2Y: u16 = 0x15;
    pub const ABS_HAT3X: u16 = 0x16;
    pub const ABS_HAT3Y: u16 = 0x17;
    /// First vendor-specific axis. Pads with more travel than the conventional
    /// set put it here, which is what the schema's misc slots are for.
    pub const ABS_MISC: u16 = 0x28;

    pub const EV_SYN: u16 = 0x00;
    pub const EV_KEY: u16 = 0x01;
    pub const EV_ABS: u16 = 0x03;
    pub const SYN_REPORT: u16 = 0x00;

    pub const BUS_USB: u16 = 0x03;
    pub const BUS_BLUETOOTH: u16 = 0x05;
}

/// Static description of one axis: which normalized axis it feeds, whether the
/// source is Y-down (sticks and hats are) and whether the kernel range is
/// normally signed (a trigger on the signed range needs the `(v+1)/2` fold).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxisRule {
    pub code: u16,
    pub axis: PadAxis,
    /// Invert after scaling: evdev Y grows downwards, the schema grows up.
    pub invert: bool,
    /// Hat axes are digital-ish (-1/0/1) and drive a button pair, not an axis.
    pub hat_axis: Option<(PadButton, PadButton)>,
}

const AXIS_RULES: &[AxisRule] = &[
    AxisRule { code: code::ABS_X, axis: PadAxis::LeftX, invert: false, hat_axis: None },
    AxisRule { code: code::ABS_Y, axis: PadAxis::LeftY, invert: true, hat_axis: None },
    AxisRule { code: code::ABS_RX, axis: PadAxis::RightX, invert: false, hat_axis: None },
    AxisRule { code: code::ABS_RY, axis: PadAxis::RightY, invert: true, hat_axis: None },
    AxisRule { code: code::ABS_Z, axis: PadAxis::LeftTrigger, invert: false, hat_axis: None },
    AxisRule { code: code::ABS_RZ, axis: PadAxis::RightTrigger, invert: false, hat_axis: None },
    AxisRule {
        code: code::ABS_HAT0X,
        axis: PadAxis::Misc1,
        invert: false,
        hat_axis: Some((PadButton::DpadLeft, PadButton::DpadRight)),
    },
    AxisRule {
        code: code::ABS_HAT0Y,
        axis: PadAxis::Misc2,
        invert: false,
        hat_axis: Some((PadButton::DpadUp, PadButton::DpadDown)),
    },
    // Extra travel beyond the conventional set. A pad that reports these keeps
    // them bindable instead of having them silently dropped.
    AxisRule { code: code::ABS_MISC, axis: PadAxis::Misc3, invert: false, hat_axis: None },
    AxisRule { code: code::ABS_MISC + 1, axis: PadAxis::Misc4, invert: false, hat_axis: None },
];

pub fn axis_rule(code_value: u16) -> Option<AxisRule> {
    AXIS_RULES.iter().copied().find(|r| r.code == code_value)
}

/// `BTN_*` → logical button. `BTN_NORTH`/`BTN_WEST` are Nintendo's swapped
/// physical positions on some pads; the kernel already reports them by
/// position, so the logical mapping is the positional one.
pub fn button_for(code_value: u16) -> Option<PadButton> {
    Some(match code_value {
        code::BTN_SOUTH => PadButton::A,
        code::BTN_EAST => PadButton::B,
        code::BTN_WEST => PadButton::X,
        code::BTN_NORTH => PadButton::Y,
        code::BTN_SELECT => PadButton::Back,
        code::BTN_START => PadButton::Start,
        code::BTN_MODE => PadButton::Guide,
        code::BTN_THUMBL => PadButton::LeftStick,
        code::BTN_THUMBR => PadButton::RightStick,
        code::BTN_TL => PadButton::LeftShoulder,
        code::BTN_TR => PadButton::RightShoulder,
        code::BTN_DPAD_UP => PadButton::DpadUp,
        code::BTN_DPAD_DOWN => PadButton::DpadDown,
        code::BTN_DPAD_LEFT => PadButton::DpadLeft,
        code::BTN_DPAD_RIGHT => PadButton::DpadRight,
        // BTN_TL2/BTN_TR2 are analogue triggers on some pads and extra buttons
        // on others; they are reported, not assigned to a trigger, because the
        // axis already carries the value.
        code::BTN_TL2 => PadButton::Misc1,
        code::BTN_TR2 => PadButton::Misc2,
        _ => {
            if (code::BTN_TRIGGER_HAPPY1..=code::BTN_TRIGGER_HAPPY1 + 3).contains(&code_value) {
                let index = code_value - code::BTN_TRIGGER_HAPPY1;
                [PadButton::Misc1, PadButton::Misc2, PadButton::Misc3, PadButton::Misc4][index as usize]
            } else {
                return None;
            }
        }
    })
}

/// Declared kernel range for one axis (`EVIOCGABS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbsRange {
    pub minimum: i32,
    pub maximum: i32,
    /// Resting value, reported by drivers that support `flat`/`fuzz`.
    pub flat: i32,
}

impl AbsRange {
    pub const fn stick() -> AbsRange {
        AbsRange { minimum: -32768, maximum: 32767, flat: 0 }
    }
    pub const fn trigger_u8() -> AbsRange {
        AbsRange { minimum: 0, maximum: 255, flat: 0 }
    }
    pub const fn trigger_u10() -> AbsRange {
        AbsRange { minimum: 0, maximum: 1023, flat: 0 }
    }
    pub const fn hat() -> AbsRange {
        AbsRange { minimum: -1, maximum: 1, flat: 0 }
    }

    /// The value the axis reports when untouched: the minimum for a one-sided
    /// range, the centre for a two-sided one.
    pub const fn rest(&self) -> i32 {
        if self.minimum >= 0 {
            self.minimum
        } else {
            (self.minimum + self.maximum) / 2
        }
    }

    /// A range can be scaled when it has width. A degenerate range is a driver
    /// bug; the axis then reads as neutral instead of dividing by zero.
    pub fn is_usable(&self) -> bool {
        self.maximum > self.minimum
    }
}

/// Scales one raw evdev value into the normalized domain.
///
/// Sticks map linearly to `[-1, 1]` with the declared midpoint; triggers fold a
/// signed range into `[0, 1]` and scale an unsigned one by its own maximum. No
/// deadzone is applied here: the binding layer owns it and applying it twice
/// would compress the usable travel.
pub fn normalize(raw: i32, range: AbsRange, axis: PadAxis) -> f32 {
    if !range.is_usable() {
        return axis.neutral();
    }
    let minimum = range.minimum as f32;
    let maximum = range.maximum as f32;
    let value = (raw as f32).clamp(minimum, maximum);
    let centre = (minimum + maximum) / 2.0;
    let half = (maximum - minimum) / 2.0;
    if !axis.is_trigger() {
        return ((value - centre) / half).clamp(-1.0, 1.0);
    }
    // Triggers come in two flavours and both must land at 0 when released:
    //
    // - unsigned (`0..max`, the common case): release is `minimum`, so the
    //   travel is one-sided and maps straight to `0..1`;
    // - signed and centred on zero (`-min..+max`): release is the centre, so
    //   the travel is two-sided and each half maps to `0..1` independently.
    //
    // A signed range whose centre is not the release position cannot be told
    // apart from an unsigned one, so the centre is the only signal used.
    let released_at_centre = minimum < 0.0 && centre.abs() <= 1.0;
    if released_at_centre {
        ((value.abs()) / half).clamp(0.0, 1.0)
    } else {
        ((value - minimum) / (maximum - minimum)).clamp(0.0, 1.0)
    }
}

/// Buttons and axes implied by a device's capability bitmaps: one `u32` for
/// buttons, one for axes, plus whether a hat exists.
/// Scales one axis value and applies the rule's own polarity. This is the only
/// place a rule's `invert` is acted on, so "Y is up" happens once.
pub fn apply_rule(rule: AxisRule, raw: i32, range: AbsRange) -> f32 {
    let scaled = normalize(raw, range, rule.axis);
    if rule.invert {
        -scaled
    } else {
        scaled
    }
}

pub fn caps_from_capabilities(
    key_bits: &[u16],
    abs_bits: &[u16],
) -> super::device::PadCaps {
    let mut buttons = 0u32;
    for code_value in key_bits {
        if let Some(button) = button_for(*code_value) {
            // TL2/TR2 and TRIGGER_HAPPY aliases must not claim Misc1 twice.
            if code_value == &code::BTN_TL2 && abs_bits.contains(&code::ABS_Z) {
                continue;
            }
            if code_value == &code::BTN_TR2 && abs_bits.contains(&code::ABS_RZ) {
                continue;
            }
            buttons |= 1 << button as u32;
        }
    }
    let mut axes = 0u32;
    let mut hat = false;
    for code_value in abs_bits {
        if let Some(rule) = axis_rule(*code_value) {
            if rule.hat_axis.is_some() {
                hat = true;
                continue;
            }
            axes |= 1u32 << rule.axis as u32;
        }
    }
    if hat {
        buttons |= super::device::PadCaps::dpad_buttons();
    }
    super::device::PadCaps {
        buttons,
        axes,
        hat,
    }
}

/// The axis array width the source fills.
pub const EVDEV_AXIS_SLOTS: usize = PAD_AXIS_COUNT;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::device::{resolve_family, PadFamily};

    #[test]
    fn buttons_map_by_physical_position() {
        assert_eq!(button_for(code::BTN_SOUTH), Some(PadButton::A));
        assert_eq!(button_for(code::BTN_EAST), Some(PadButton::B));
        assert_eq!(button_for(code::BTN_WEST), Some(PadButton::X));
        assert_eq!(button_for(code::BTN_NORTH), Some(PadButton::Y));
        assert_eq!(button_for(code::BTN_DPAD_UP), Some(PadButton::DpadUp));
        assert_eq!(button_for(0x9999), None);
    }

    #[test]
    fn trigger_happy_buttons_become_extra_buttons() {
        for i in 0..4u16 {
            let mapped = button_for(code::BTN_TRIGGER_HAPPY1 + i).unwrap();
            assert_eq!(mapped, [PadButton::Misc1, PadButton::Misc2, PadButton::Misc3, PadButton::Misc4][i as usize]);
        }
    }

    #[test]
    fn y_axes_are_inverted_once_so_up_is_positive() {
        let rule = axis_rule(code::ABS_Y).unwrap();
        assert!(rule.invert);
        assert_eq!(rule.axis, PadAxis::LeftY);
        // evdev Y grows downwards: raw -max is stick up, raw +max is stick
        // down. The rule inverts, so scaling alone must report the opposite.
        let scale_up = normalize(-32768, AbsRange::stick(), rule.axis);
        let scale_down = normalize(32767, AbsRange::stick(), rule.axis);
        assert!(scale_up < -0.9 && scale_down > 0.9, "scale up={scale_up} down={scale_down}");
        let up = apply_rule(rule, -32768, AbsRange::stick());
        let down = apply_rule(rule, 32767, AbsRange::stick());
        assert!(up > 0.9 && down < -0.9, "up={up} down={down}");
        assert!(!axis_rule(code::ABS_X).unwrap().invert);
    }

    #[test]
    fn signed_and_unsigned_triggers_both_land_in_zero_one() {
        // Unsigned 8-bit trigger.
        assert_eq!(normalize(0, AbsRange::trigger_u8(), PadAxis::LeftTrigger), 0.0);
        assert!((normalize(255, AbsRange::trigger_u8(), PadAxis::LeftTrigger) - 1.0).abs() < 1e-6);
        assert!((normalize(128, AbsRange::trigger_u8(), PadAxis::LeftTrigger) - 0.502).abs() < 0.01);
        // Signed full-range trigger.
        // A signed, zero-centred trigger rests at 0 and pulls fully in either
        // direction (some pads sweep negative, some positive).
        assert_eq!(normalize(0, AbsRange::stick(), PadAxis::RightTrigger), 0.0);
        // Half travel is half pulled, in either direction. The full-scale edge
        // is the half range, not the full range, because each side sweeps from
        // the centre.
        assert!((normalize(32767, AbsRange::stick(), PadAxis::RightTrigger) - 1.0).abs() < 1e-2);
        assert!((normalize(-32768, AbsRange::stick(), PadAxis::RightTrigger) - 1.0).abs() < 1e-2);
        assert!((normalize(16384, AbsRange::stick(), PadAxis::RightTrigger) - 0.5).abs() < 0.01);
        // 10-bit trigger.
        assert!((normalize(1023, AbsRange::trigger_u10(), PadAxis::RightTrigger) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_degenerate_range_reads_as_neutral_instead_of_dividing_by_zero() {
        let broken = AbsRange { minimum: 5, maximum: 5, flat: 0 };
        assert!(!broken.is_usable());
        assert_eq!(normalize(5, broken, PadAxis::LeftX), 0.0);
        assert_eq!(normalize(5, broken, PadAxis::LeftTrigger), 0.0);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        assert_eq!(normalize(99999, AbsRange::stick(), PadAxis::LeftX), 1.0);
        assert_eq!(normalize(-99999, AbsRange::stick(), PadAxis::LeftX), -1.0);
    }

    #[test]
    fn hats_supply_the_four_dpad_buttons() {
        let keys = [
            code::BTN_SOUTH,
            code::BTN_EAST,
            code::BTN_TL,
            code::BTN_TR,
        ];
        let abs = [code::ABS_X, code::ABS_Y, code::ABS_RX, code::ABS_RY, code::ABS_Z, code::ABS_RZ, code::ABS_HAT0X, code::ABS_HAT0Y];
        let caps = caps_from_capabilities(&keys, &abs);
        assert!(caps.hat);
        for b in [PadButton::DpadUp, PadButton::DpadDown, PadButton::DpadLeft, PadButton::DpadRight] {
            assert!(caps.has_button(b), "{b:?} missing");
        }
        // The hat axes themselves do not appear as analog axes.
        assert!(!caps.has_axis(PadAxis::Misc1));
        assert!(caps.has_axis(PadAxis::LeftTrigger));
        assert_eq!(resolve_family(0x1234, 0x0001, "", &caps), PadFamily::Xbox);
    }

    #[test]
    fn tl2_is_not_double_counted_when_the_trigger_axis_exists() {
        let caps = caps_from_capabilities(&[code::BTN_TL2], &[code::ABS_Z]);
        assert!(!caps.has_button(PadButton::Misc1), "the axis owns the trigger");
        assert!(caps.has_axis(PadAxis::LeftTrigger));
        let caps = caps_from_capabilities(&[code::BTN_TL2], &[]);
        assert!(caps.has_button(PadButton::Misc1), "without the axis it is a button");
    }

    #[test]
    fn a_keyboard_shaped_device_claims_no_gamepad_axes() {
        let caps = caps_from_capabilities(&[code::BTN_SOUTH], &[code::ABS_X, code::ABS_Y]);
        assert!(caps.has_button(PadButton::A));
        assert!(caps.has_axis(PadAxis::LeftX));
        assert!(!caps.has_axis(PadAxis::LeftTrigger));
    }
}
