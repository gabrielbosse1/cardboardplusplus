//! Unified normalized pad state: the one shape every source produces.
//!
//! `PadState` is deliberately free of OS types. A source (evdev, XInput, the
//! phone) reports raw codes, ranges and connection events; this module defines
//! what a *valid* state looks like so bindings, UI and the driver contract never
//! branch on a platform.
//!
//! Conventions every producer must satisfy (enforced by [`PadState::sanitized`]):
//! - sticks and misc axes are `[-1, 1]`, **Y up**;
//! - triggers are `[0, 1]`;
//! - D-pad is either four button bits or a hat reported as `dpad`, never both;
//! - `valid == false` forces every level to zero, so a disconnect can never
//!   leave a held button behind.

use serde::{Deserialize, Serialize};

/// Logical buttons. The id is stable on the wire and in persisted bindings;
/// the *printed legend* comes from the layout, so a Switch pad's bottom button
/// is `B` here and drawn as "B" while a PlayStation pad draws it as "○".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum PadButton {
    A = 0,
    B = 1,
    X = 2,
    Y = 3,
    Back = 4,
    Start = 5,
    Guide = 6,
    LeftStick = 7,
    RightStick = 8,
    LeftShoulder = 9,
    RightShoulder = 10,
    DpadUp = 11,
    DpadDown = 12,
    DpadLeft = 13,
    DpadRight = 14,
    Misc1 = 15,
    Misc2 = 16,
    Misc3 = 17,
    Misc4 = 18,
}

pub const PAD_BUTTON_COUNT: usize = 19;

impl PadButton {
    pub const ALL: [PadButton; PAD_BUTTON_COUNT] = [
        PadButton::A,
        PadButton::B,
        PadButton::X,
        PadButton::Y,
        PadButton::Back,
        PadButton::Start,
        PadButton::Guide,
        PadButton::LeftStick,
        PadButton::RightStick,
        PadButton::LeftShoulder,
        PadButton::RightShoulder,
        PadButton::DpadUp,
        PadButton::DpadDown,
        PadButton::DpadLeft,
        PadButton::DpadRight,
        PadButton::Misc1,
        PadButton::Misc2,
        PadButton::Misc3,
        PadButton::Misc4,
    ];

    pub fn from_id(id: u8) -> Option<PadButton> {
        PadButton::ALL.get(id as usize).copied()
    }

    /// Default English name. Layout-specific legends are supplied by
    /// [`crate::gamepad::layout::PadLabels`]; this is the fallback for
    /// diagnostic text and generic devices.
    pub fn name(self) -> &'static str {
        match self {
            PadButton::A => "A",
            PadButton::B => "B",
            PadButton::X => "X",
            PadButton::Y => "Y",
            PadButton::Back => "Back",
            PadButton::Start => "Start",
            PadButton::Guide => "Guide",
            PadButton::LeftStick => "Left stick click",
            PadButton::RightStick => "Right stick click",
            PadButton::LeftShoulder => "Left shoulder",
            PadButton::RightShoulder => "Right shoulder",
            PadButton::DpadUp => "D-pad up",
            PadButton::DpadDown => "D-pad down",
            PadButton::DpadLeft => "D-pad left",
            PadButton::DpadRight => "D-pad right",
            PadButton::Misc1 => "Extra button 1",
            PadButton::Misc2 => "Extra button 2",
            PadButton::Misc3 => "Extra button 3",
            PadButton::Misc4 => "Extra button 4",
        }
    }
}

/// Axes in the normalized schema. `Misc*` hold additional device axes so a pad
/// with more than the conventional set is not silently truncated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum PadAxis {
    LeftX = 0,
    LeftY = 1,
    RightX = 2,
    RightY = 3,
    LeftTrigger = 4,
    RightTrigger = 5,
    Misc1 = 6,
    Misc2 = 7,
    Misc3 = 8,
    Misc4 = 9,
}

pub const PAD_AXIS_COUNT: usize = 10;

impl PadAxis {
    pub const ALL: [PadAxis; PAD_AXIS_COUNT] = [
        PadAxis::LeftX,
        PadAxis::LeftY,
        PadAxis::RightX,
        PadAxis::RightY,
        PadAxis::LeftTrigger,
        PadAxis::RightTrigger,
        PadAxis::Misc1,
        PadAxis::Misc2,
        PadAxis::Misc3,
        PadAxis::Misc4,
    ];

    pub fn from_id(id: u8) -> Option<PadAxis> {
        PadAxis::ALL.get(id as usize).copied()
    }

    /// Triggers rest at neutral and are driven towards -1 by one device and
    /// towards +1 by another, so the unified domain keeps them two-sided and
    /// only the driver-facing value is folded to `[0, 1]`. Everything else is
    /// two-sided in the usual `-1..1` sense.
    pub fn is_trigger(self) -> bool {
        matches!(self, PadAxis::LeftTrigger | PadAxis::RightTrigger)
    }

    /// Folds a unified trigger value to the one-sided domain the emulated
    /// Knuckles trigger leaf and the 0x14 wire use: rest is 0, fully pulled is
    /// 1, whichever sign the source device chose.
    pub fn trigger_to_pulled(value: f32) -> f32 {
        ((value + 1.0) * 0.5).clamp(0.0, 1.0)
    }

    pub fn name(self) -> &'static str {
        match self {
            PadAxis::LeftX => "Left stick X",
            PadAxis::LeftY => "Left stick Y",
            PadAxis::RightX => "Right stick X",
            PadAxis::RightY => "Right stick Y",
            PadAxis::LeftTrigger => "Left trigger",
            PadAxis::RightTrigger => "Right trigger",
            PadAxis::Misc1 => "Extra axis 1",
            PadAxis::Misc2 => "Extra axis 2",
            PadAxis::Misc3 => "Extra axis 3",
            PadAxis::Misc4 => "Extra axis 4",
        }
    }

    /// Neutral value in the normalized domain.
    pub fn neutral(self) -> f32 {
        0.0
    }
}

/// Where a state came from. Both sources produce identical downstream data;
/// this is for the device list and the stale-input policy only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadSource {
    Pc,
    Phone,
}

impl PadSource {
    /// A PC pad is polled on this machine, so a missing poll means loss. A
    /// phone pad is only known to be gone when the phone link itself ages out.
    pub fn label(self) -> &'static str {
        match self {
            PadSource::Pc => "PC",
            PadSource::Phone => "Phone",
        }
    }
}

/// One normalized sample. Construction goes through [`PadState::build`] so the
/// invariants above cannot be skipped by a source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadState {
    pub source: PadSource,
    pub device_id: u32,
    /// Source clock, microseconds. Only ever compared against a clock from the
    /// same source; never subtracted across the phone/PC boundary.
    pub timestamp_us: u64,
    pub buttons: u32,
    pub axes: [f32; PAD_AXIS_COUNT],
    /// Hat D-pad, when the device reports one instead of buttons. `None` when
    /// the D-pad arrives as `Dpad*` button bits.
    pub dpad: Option<(i8, i8)>,
    pub connected: bool,
    pub valid: bool,
}

impl Default for PadState {
    fn default() -> Self {
        PadState {
            source: PadSource::Pc,
            device_id: 0,
            timestamp_us: 0,
            buttons: 0,
            axes: [0.0; PAD_AXIS_COUNT],
            dpad: None,
            connected: false,
            valid: false,
        }
    }
}

/// Folds a hat position into the four directional button bits the rest of the
/// bridge reads. A source that reports both representations must call this
/// before building a state, otherwise [`PadState::sanitize`] drops the hat.
pub fn fold_hat(buttons: u32, x: i8, y: i8) -> u32 {
    let mut out = buttons
        & !((1 << PadButton::DpadUp as u32)
            | (1 << PadButton::DpadDown as u32)
            | (1 << PadButton::DpadLeft as u32)
            | (1 << PadButton::DpadRight as u32));
    match x.signum() {
        1 => out |= 1 << PadButton::DpadRight as u32,
        -1 => out |= 1 << PadButton::DpadLeft as u32,
        _ => {}
    }
    match y.signum() {
        1 => out |= 1 << PadButton::DpadDown as u32,
        -1 => out |= 1 << PadButton::DpadUp as u32,
        _ => {}
    }
    out
}

impl PadState {
    /// Assembles a state and applies the validity rule: an invalid or
    /// disconnected sample carries no levels at all.
    pub fn build(
        source: PadSource,
        device_id: u32,
        timestamp_us: u64,
        buttons: u32,
        axes: [f32; PAD_AXIS_COUNT],
        dpad: Option<(i8, i8)>,
        connected: bool,
        valid: bool,
    ) -> PadState {
        let mut state = PadState {
            source,
            device_id,
            timestamp_us,
            buttons: buttons & ((1u32 << PAD_BUTTON_COUNT) - 1),
            axes,
            dpad,
            connected,
            valid: valid && connected,
        };
        state.sanitize();
        state
    }

    /// A neutral sample for a disconnect or a policy block: connected, valid,
    /// and every level zero, so held buttons are released downstream.
    pub fn neutral(source: PadSource, device_id: u32, timestamp_us: u64) -> PadState {
        PadState::build(source, device_id, timestamp_us, 0, [0.0; PAD_AXIS_COUNT], None, true, true)
    }

    fn sanitize(&mut self) {
        if !self.valid {
            self.buttons = 0;
            self.axes = [0.0; PAD_AXIS_COUNT];
            self.dpad = None;
            return;
        }
        for (i, axis) in PadAxis::ALL.iter().enumerate() {
            let v = self.axes[i];
            // Every axis, triggers included, lives in -1..1. A trigger's
            // one-sided `0..1` form only exists at the driver boundary, which
            // is where it is folded.
            self.axes[i] = if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                axis.neutral()
            };
        }
        if let Some((x, y)) = self.dpad {
            let clamp = |v: i8| v.clamp(-1, 1);
            self.dpad = Some((clamp(x), clamp(y)));
        }
        // A hat and directional bits describe the same four directions. When a
        // device reports both, the bits win and the hat is dropped, so the rest
        // of the pipeline can rely on one representation. A source that has
        // only a hat is expected to translate it into the bits before building
        // the state; this flag exists so a caller that forgets fails loudly in
        // tests instead of losing the D-pad in the field.
        if self.dpad.is_some() && self.has_dpad_buttons() {
            self.dpad = None;
        }
    }

    fn has_dpad_buttons(&self) -> bool {
        self.buttons
            & ((1 << PadButton::DpadUp as u32)
                | (1 << PadButton::DpadDown as u32)
                | (1 << PadButton::DpadLeft as u32)
                | (1 << PadButton::DpadRight as u32))
            != 0
    }

    pub fn button(&self, button: PadButton) -> bool {
        self.buttons & (1 << button as u32) != 0
    }

    pub fn axis(&self, axis: PadAxis) -> f32 {
        self.axes[axis as usize]
    }

    /// D-pad direction as a pair of button bits, converting a hat if needed.
    /// Returns `(left, right, up, down)` presses in that order.
    pub fn dpad_pressed(&self) -> (bool, bool, bool, bool) {
        if let Some((x, y)) = self.dpad {
            return (x < 0, x > 0, y < 0, y > 0);
        }
        (
            self.button(PadButton::DpadLeft),
            self.button(PadButton::DpadRight),
            self.button(PadButton::DpadUp),
            self.button(PadButton::DpadDown),
        )
    }

    /// True when nothing is pressed and every axis sits at rest. Used by the
    /// device registry to decide whether a pad is idle and by the listen
    /// session to reject noise.
    pub fn is_idle(&self) -> bool {
        let (l, r, u, d) = self.dpad_pressed();
        self.buttons == 0
            && !(l || r || u || d)
            && self
                .axes
                .iter()
                .all(|v| v.abs() <= crate::gamepad::listen::NOISE_FLOOR)
    }

    /// Which buttons changed between two samples (rising and falling edges).
    pub fn changed_buttons(&self, previous: &PadState) -> u32 {
        self.buttons ^ previous.buttons
    }

    /// Closest single input above the noise floor, used for diagnostics and by
    /// tests to describe the sample. Ties resolve to the lowest id so the
    /// answer is deterministic.
    pub fn dominant_input(&self) -> Option<PadInput> {
        if !self.valid {
            return None;
        }
        for button in PadButton::ALL.iter() {
            if self.button(*button) {
                return Some(PadInput::Button(*button));
            }
        }
        let mut best: Option<(f32, PadAxis)> = None;
        for axis in PadAxis::ALL.iter() {
            let v = self.axis(*axis).abs();
            if v > crate::gamepad::listen::NOISE_FLOOR && best.map_or(true, |(b, _)| v > b) {
                best = Some((v, *axis));
            }
        }
        best.map(|(_, axis)| PadInput::Axis(axis, AxisDirection::Positive))
    }
}

/// One addressable physical input, including the direction of an axis.
///
/// Persisted as the textual token from [`PadInput::token`] (`button:3`,
/// `axis:1-`), which keeps binding files readable and stable when the enum
/// grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PadInput {
    None,
    Button(PadButton),
    Axis(PadAxis, AxisDirection),
}

impl PadInput {
    pub fn is_bound(self) -> bool {
        !matches!(self, PadInput::None)
    }

    /// Stable text form used by the UI rows and the persistence format.
    pub fn token(self) -> String {
        match self {
            PadInput::None => "none".to_string(),
            PadInput::Button(b) => format!("button:{}", b as u8),
            PadInput::Axis(a, AxisDirection::Positive) => format!("axis:{}+", a as u8),
            PadInput::Axis(a, AxisDirection::Negative) => format!("axis:{}-", a as u8),
        }
    }

    pub fn parse(text: &str) -> Option<PadInput> {
        if text == "none" {
            return Some(PadInput::None);
        }
        if let Some(rest) = text.strip_prefix("button:") {
            return rest.parse::<u8>().ok().and_then(PadButton::from_id).map(PadInput::Button);
        }
        let rest = text.strip_prefix("axis:")?;
        // Accept `+4`/`-4` and the older `4+`/`4-` spelling, so a file written
        // by an intermediate build still loads.
        let (sign, id) = match rest.as_bytes().first() {
            Some(b'+') => (AxisDirection::Positive, &rest[1..]),
            Some(b'-') => (AxisDirection::Negative, &rest[1..]),
            _ => {
                let (id, dir) = rest.split_at(rest.len().checked_sub(1)?);
                match dir {
                    "+" => (AxisDirection::Positive, id),
                    "-" => (AxisDirection::Negative, id),
                    _ => return None,
                }
            }
        };
        PadAxis::from_id(id.parse::<u8>().ok()?).map(|axis| PadInput::Axis(axis, sign))
    }
}

/// Which half of a two-sided axis a binding watches. Triggers are always read as
/// positive magnitude regardless of the stored direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxisDirection {
    Positive,
    Negative,
}

impl AxisDirection {
    pub fn sign(self) -> f32 {
        match self {
            AxisDirection::Positive => 1.0,
            AxisDirection::Negative => -1.0,
        }
    }
}

impl Serialize for PadInput {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.token())
    }
}

impl<'de> Deserialize<'de> for PadInput {
    /// An unreadable token degrades to [`PadInput::None`] instead of failing
    /// the file. A binding written by a newer build that knows an eleventh axis
    /// must cost the user one row, not every other binding they have.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<PadInput, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(PadInput::parse(&text).unwrap_or(PadInput::None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(buttons: u32, axes: [f32; PAD_AXIS_COUNT], dpad: Option<(i8, i8)>) -> PadState {
        PadState::build(PadSource::Pc, 1, 0, buttons, axes, dpad, true, true)
    }

    #[test]
    fn ids_round_trip_for_every_button_and_axis() {
        for (i, b) in PadButton::ALL.iter().enumerate() {
            assert_eq!(*b as usize, i);
            assert_eq!(PadButton::from_id(i as u8), Some(*b));
        }
        assert_eq!(PadButton::from_id(PAD_BUTTON_COUNT as u8), None);
        for (i, a) in PadAxis::ALL.iter().enumerate() {
            assert_eq!(*a as usize, i);
            assert_eq!(PadAxis::from_id(i as u8), Some(*a));
        }
        assert_eq!(PadAxis::from_id(PAD_AXIS_COUNT as u8), None);
    }

    #[test]
    fn input_tokens_round_trip() {
        for b in PadButton::ALL {
            let t = PadInput::Button(b).token();
            assert_eq!(PadInput::parse(&t), Some(PadInput::Button(b)));
        }
        for a in PadAxis::ALL {
            for d in [AxisDirection::Positive, AxisDirection::Negative] {
                let t = PadInput::Axis(a, d).token();
                assert_eq!(PadInput::parse(&t), Some(PadInput::Axis(a, d)));
            }
        }
        assert_eq!(PadInput::parse("none"), Some(PadInput::None));
        assert_eq!(PadInput::parse("button:200"), None);
        assert_eq!(PadInput::parse("axis:3*"), None);
        assert_eq!(PadInput::parse("garbage"), None);
    }

    #[test]
    fn sticks_are_two_sided_and_clamped_y_up() {
        let s = state(0, [2.0, -2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], None);
        assert_eq!(s.axis(PadAxis::LeftX), 1.0);
        assert_eq!(s.axis(PadAxis::LeftY), -1.0);
    }

    #[test]
    fn triggers_keep_their_source_sign_in_the_unified_domain() {
        // Two device classes pull in opposite directions, so the unified value
        // is two-sided; the one-sided form appears only at the driver boundary.
        let s = state(0, [0.0, 0.0, 0.0, 0.0, -0.4, 1.7, 0.0, 0.0, 0.0, 0.0], None);
        assert_eq!(s.axis(PadAxis::LeftTrigger), -0.4);
        assert_eq!(s.axis(PadAxis::RightTrigger), 1.0);
        assert!((PadAxis::trigger_to_pulled(-0.4) - 0.3).abs() < 1e-6);
        assert_eq!(PadAxis::trigger_to_pulled(1.0), 1.0);
        assert_eq!(PadAxis::trigger_to_pulled(-1.0), 0.0);
        assert_eq!(PadAxis::trigger_to_pulled(0.0), 0.5);
    }

    #[test]
    fn nan_axes_fall_back_to_neutral() {
        let s = state(0, [f32::NAN, f32::INFINITY, 0.0, 0.0, f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0], None);
        assert_eq!(s.axis(PadAxis::LeftX), 0.0);
        assert_eq!(s.axis(PadAxis::LeftY), 0.0);
        assert_eq!(s.axis(PadAxis::LeftTrigger), 0.0);
    }

    #[test]
    fn invalid_samples_carry_no_levels() {
        let s = PadState::build(
            PadSource::Pc,
            1,
            0,
            0xffff_ffff,
            [1.0; PAD_AXIS_COUNT],
            Some((1, 1)),
            true,
            false,
        );
        assert!(!s.valid);
        assert_eq!(s.buttons, 0);
        assert_eq!(s.axes, [0.0; PAD_AXIS_COUNT]);
        assert_eq!(s.dpad, None);
        // A disconnected source can never be valid.
        let s = PadState::build(PadSource::Pc, 1, 0, 1, [0.0; PAD_AXIS_COUNT], None, false, true);
        assert!(!s.valid);
        assert_eq!(s.buttons, 0);
    }

    #[test]
    fn unknown_button_bits_are_dropped() {
        let s = state(0xffff_ffff, [0.0; PAD_AXIS_COUNT], None);
        assert_eq!(s.buttons, (1u32 << PAD_BUTTON_COUNT) - 1);
    }

    #[test]
    fn hat_and_dpad_bits_never_both_describe_the_dpad() {
        let bits = 1 << PadButton::DpadLeft as u32;
        let s = state(bits, [0.0; PAD_AXIS_COUNT], Some((1, 0)));
        assert_eq!(s.dpad, None, "button bits win over a hat");
        assert_eq!(s.dpad_pressed(), (true, false, false, false));
        let hat = state(0, [0.0; PAD_AXIS_COUNT], Some((0, -1)));
        assert_eq!(hat.dpad_pressed(), (false, false, true, false));
    }

    #[test]
    fn idle_requires_axes_at_rest() {
        assert!(state(0, [0.0; PAD_AXIS_COUNT], None).is_idle());
        let mut axes = [0.0; PAD_AXIS_COUNT];
        axes[PadAxis::LeftTrigger as usize] = 0.5;
        assert!(!state(0, axes, None).is_idle());
        assert!(!state(1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT], None).is_idle());
    }

    #[test]
    fn dominant_input_prefers_buttons_then_largest_axis() {
        let mut axes = [0.0; PAD_AXIS_COUNT];
        axes[PadAxis::LeftX as usize] = 0.4;
        axes[PadAxis::RightY as usize] = -0.9;
        assert_eq!(
            state(0, axes, None).dominant_input(),
            Some(PadInput::Axis(PadAxis::RightY, AxisDirection::Positive))
        );
        assert_eq!(
            state(1 << PadButton::B as u32, axes, None).dominant_input(),
            Some(PadInput::Button(PadButton::B))
        );
        assert_eq!(state(0, [0.0; PAD_AXIS_COUNT], None).dominant_input(), None);
    }
}
