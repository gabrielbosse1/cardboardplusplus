//! Pad state → the existing 0x14 `ControllerInput` snapshot.
//!
//! The output is *the same struct the camera pipeline sends*, written into the
//! same fields the driver already creates components for. Row numbers follow
//! `input_eval::OUTPUTS`, so hand mode and gamepad mode address one table of
//! Knuckles leaves; there is no second translation table to drift.
//!
//! Invariants:
//! - every value is clamped to the wire domain before it leaves this module;
//! - a device change or an invalid sample forces every latch to release, so a
//!   button held by the previous device cannot survive the switch;
//! - the two signed X/Y leaves are read as a pair, so a stick is never stuck at
//!   zero because only one half of its travel is bindable;
//! - the trigger leaves fall back to the trigger axis when only the touch or
//!   click row is bound, so a value is never reported by half.

use std::collections::BTreeMap;

use crate::gestures::TARGETS;
use crate::input_eval::OUTPUTS;
use crate::net::controller_input::ControllerInput;

use super::bindings::{scale_axis, source_magnitude, DigitalLatch, PadBinding, PadMode, PAD_TARGETS};
use super::schema::{AxisDirection, PadAxis, PadButton, PadInput, PadSource, PadState, PAD_AXIS_COUNT};

/// Wire scalar indices (`CardboardWire.h` enum `ControllerScalar`).
pub mod scalar {
    pub const TRIGGER_VALUE: usize = 0;
    pub const GRIP_VALUE: usize = 1;
    pub const GRIP_FORCE: usize = 2;
    pub const TRACKPAD_X: usize = 3;
    pub const TRACKPAD_Y: usize = 4;
    pub const TRACKPAD_FORCE: usize = 5;
    pub const STICK_X: usize = 6;
    pub const STICK_Y: usize = 7;
}

/// Which hand's emulated controller a pad drives.
///
/// A conventional pad is one device controlling one emulated controller. The
/// default is the right hand, which is what a single-device binding set and the
/// usual way of holding a pad assume; the user can pick left or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadHand {
    Left,
    Right,
    Both,
}

impl PadHand {
    pub fn hands(self) -> &'static [usize] {
        match self {
            PadHand::Left => &[0],
            PadHand::Right => &[1],
            PadHand::Both => &[0, 1],
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            PadHand::Left => "left",
            PadHand::Right => "right",
            PadHand::Both => "both",
        }
    }

    pub fn from_id(id: &str) -> PadHand {
        match id {
            "left" => PadHand::Left,
            "both" => PadHand::Both,
            _ => PadHand::Right,
        }
    }
}

/// Turns a stream of `PadState` into 0x14 snapshots.
#[derive(Debug)]
pub struct PadMapper {
    session: u64,
    sequence: u32,
    device: Option<(PadSource, u32)>,
    latches: [BTreeMap<usize, DigitalLatch>; 2],
}

impl Default for PadMapper {
    fn default() -> Self {
        PadMapper::new()
    }
}

impl PadMapper {
    pub fn new() -> PadMapper {
        PadMapper {
            session: 1,
            sequence: 0,
            device: None,
            latches: [BTreeMap::new(), BTreeMap::new()],
        }
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    /// Begins a new sender session. The driver accepts a new session only after
    /// its current one has been silent for its timeout, so this is called on
    /// device changes, mode changes and bridge restarts rather than per frame.
    pub fn rotate_session(&mut self, seed: u64) {
        self.sequence = 0;
        self.session = seed.max(1);
        self.release_all();
    }

    /// Forces every latch to release and the next snapshot to carry no press.
    pub fn release_all(&mut self) {
        for map in self.latches.iter_mut() {
            for latch in map.values_mut() {
                latch.force_release();
            }
        }
    }

    fn latch_for(&mut self, hand: usize, target: usize) -> &mut DigitalLatch {
        self.latches[hand].entry(target).or_default()
    }

    /// Produces one snapshot for one hand.
    ///
    /// `rows` is the resolved binding set for the active device (the shared set
    /// with that device's overrides applied). `age_us` is the local arrival age
    /// the caller measured for this sample.
    pub fn step(
        &mut self,
        state: &PadState,
        rows: &[PadBinding],
        hand: usize,
        now_us: u64,
        age_us: u32,
    ) -> ControllerInput {
        let hand = hand.min(1);
        if self.device != Some((state.source, state.device_id)) {
            self.device = Some((state.source, state.device_id));
            self.release_all();
        }
        self.sequence = self.sequence.wrapping_add(1);
        if self.sequence == 0 {
            self.session = self.session.wrapping_add(1).max(1);
            self.sequence = 1;
        }
        let mut out = ControllerInput {
            session: self.session,
            sequence: self.sequence,
            age_us,
            hand: hand as u8,
            tracked: state.valid,
            buttons: 0,
            scalars: [0.0; crate::net::controller_input::SCALAR_COUNT],
        };
        if !state.valid {
            if let Some(map) = self.latches.get_mut(hand) {
                for latch in map.values_mut() {
                    latch.force_release();
                }
            }
            return out;
        }

        for target in 0..PAD_TARGETS.min(rows.len()).min(TARGETS) {
            let binding = rows[target].sanitized();
            if !binding.is_bound() {
                continue;
            }
            let output = OUTPUTS[target];
            let magnitude = source_magnitude(&binding, &state.axes, state.buttons).unwrap_or(0.0);
            let pressed = match binding.mode {
                PadMode::Analog => magnitude >= binding.threshold as f32 / 100.0,
                PadMode::Digital => self.latch_for(hand, target).update(&binding, magnitude, now_us),
            };
            if output > 0 {
                let bit = (output - 1) as usize;
                if pressed && bit < 32 {
                    out.buttons |= 1u32 << bit;
                }
            } else {
                let index = (-output - 1) as usize;
                if index < out.scalars.len() {
                    // A trigger leaf is one-sided at the driver: rest 0, pulled
                    // 1. `magnitude` is already in that domain (a trigger axis
                    // reports its travel towards the pulled side as positive),
                    // so no fold happens twice.
                    out.scalars[index] = match binding.mode {
                        PadMode::Analog => magnitude.clamp(0.0, 1.0),
                        PadMode::Digital => {
                            if pressed {
                                1.0
                            } else {
                                0.0
                            }
                        }
                    };
                }
            }
        }

        // Two-sided leaves: the row stores one direction, the axis supplies the
        // sign, so a negative push is not lost when only the + row is bound.
        for (target, index) in [
            (6, scalar::TRACKPAD_X),
            (7, scalar::TRACKPAD_Y),
            (8, scalar::STICK_X),
            (9, scalar::STICK_Y),
        ] {
            if let Some(value) = signed_leaf(state, rows, target) {
                out.scalars[index] = value;
            }
        }
        // A trigger row and its click/touch row describe the same hardware
        // value. Whichever of the two is bound supplies the analog leaf, so a
        // value is never reported by half.
        for (index, value_target, sibling) in [
            (scalar::TRIGGER_VALUE, 11, 14),
            (scalar::GRIP_VALUE, 10, 15),
        ] {
            if out.scalars[index] == 0.0 {
                out.scalars[index] = analog_leaf(state, rows, value_target)
                    .or_else(|| analog_leaf(state, rows, sibling))
                    .unwrap_or(0.0);
            }
        }
        out.scalars[scalar::GRIP_FORCE] = out.scalars[scalar::GRIP_VALUE];
        if out.scalars[scalar::TRACKPAD_FORCE] == 0.0 {
            out.scalars[scalar::TRACKPAD_FORCE] = out.scalars[scalar::TRACKPAD_X]
                .abs()
                .max(out.scalars[scalar::TRACKPAD_Y].abs());
        }
        out
    }
}

/// Signed value for a two-axis leaf that has a two-sided axis bound.
fn signed_leaf(state: &PadState, rows: &[PadBinding], target: usize) -> Option<f32> {
    let binding = rows.get(target).copied()?.sanitized();
    let PadInput::Axis(axis, _) = binding.input else {
        return None;
    };
    if axis.is_trigger() {
        return None;
    }
    // The scaled magnitude is unsigned here (the row binds one direction), so
    // the *raw* axis supplies the sign. A stick bound only on `+X` still
    // reports a left push as negative instead of dropping it.
    let magnitude = scale_axis(&binding, state.axes[axis as usize], axis).abs();
    Some(if state.axes[axis as usize] < 0.0 { -magnitude } else { magnitude })
}

/// Value for an analog leaf target, clamped to `[0,1]`.
fn analog_leaf(state: &PadState, rows: &[PadBinding], target: usize) -> Option<f32> {
    let binding = rows.get(target).copied()?.sanitized();
    source_magnitude(&binding, &state.axes, state.buttons).map(|v| v.clamp(0.0, 1.0))
}

/// Wire output for one row (`input_eval::OUTPUTS`).
pub fn output_for(target: usize) -> i32 {
    OUTPUTS.get(target).copied().unwrap_or(0)
}

/// Inputs a state is currently driving, for the live panel and diagnostics.
pub fn active_inputs(state: &PadState) -> Vec<(PadInput, f32)> {
    let mut out = Vec::new();
    if !state.valid {
        return out;
    }
    for axis in PadAxis::ALL {
        let v = state.axes[axis as usize];
        if v.abs() > super::listen::NOISE_FLOOR {
            out.push((PadInput::Axis(axis, AxisDirection::Positive), v));
        }
    }
    for button in PadButton::ALL {
        if state.button(button) {
            out.push((PadInput::Button(button), 1.0));
        }
    }
    out
}

/// Number of axes a source must fill; kept next to the mapper so a source that
/// changes the array width fails to compile here.
pub const AXIS_SLOTS: usize = PAD_AXIS_COUNT;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::bindings::default_rows;
    use crate::net::controller_input::SCALAR_COUNT;

    fn pad(buttons: u32, axes: [f32; PAD_AXIS_COUNT]) -> PadState {
        PadState::build(PadSource::Pc, 7, 0, buttons, axes, None, true, true)
    }

    fn axis_only(axis: PadAxis, v: f32) -> [f32; PAD_AXIS_COUNT] {
        let mut out = [0.0; PAD_AXIS_COUNT];
        out[axis as usize] = v;
        out
    }

    #[test]
    fn row_count_matches_the_gesture_target_table() {
        assert_eq!(default_rows().len(), PAD_TARGETS);
        assert_eq!(OUTPUTS.len(), TARGETS);
        assert!(PAD_TARGETS <= TARGETS);
    }

    #[test]
    fn every_wire_scalar_index_is_reachable_from_a_row() {
        let reachable: std::collections::BTreeSet<i32> = OUTPUTS
            .iter()
            .copied()
            .filter(|o| *o < 0)
            .map(|o| -o - 1)
            .collect();
        for index in 0..SCALAR_COUNT as i32 {
            assert!(reachable.contains(&index), "scalar {index} has no row");
        }
    }

    #[test]
    fn a_pressed_button_publishes_its_wire_bit() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let out = mapper.step(
            &pad(1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT]),
            &rows,
            1,
            0,
            0,
        );
        assert_eq!(out.buttons & (1 << 5), 1 << 5, "A/click is boolean bit 5");
        assert!(out.tracked);
        assert_eq!(out.hand, 1);
    }

    #[test]
    fn holding_a_button_does_not_republish_anything_new() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let a = pad(1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT]);
        let first = mapper.step(&a, &rows, 1, 0, 0);
        let second = mapper.step(&a, &rows, 1, 10_000, 0);
        assert_eq!(first.buttons, second.buttons);
        let released = mapper.step(&pad(0, [0.0; PAD_AXIS_COUNT]), &rows, 1, 20_000, 0);
        assert_eq!(released.buttons, 0);
    }

    #[test]
    fn trigger_rows_fill_value_and_force_from_the_same_axis() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let out = mapper.step(&pad(0, axis_only(PadAxis::RightTrigger, 0.75)), &rows, 1, 0, 0);
        assert!((out.scalars[scalar::TRIGGER_VALUE] - 0.75).abs() < 0.02);
        assert_eq!(out.scalars[scalar::GRIP_VALUE], 0.0);
        // The right trigger is also bound to trigger/click (row 0), which
        // passes its 50% threshold here.
        assert_eq!(out.buttons & (1 << 2), 1 << 2);
    }

    #[test]
    fn left_trigger_drives_grip_value_and_force() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let out = mapper.step(&pad(0, axis_only(PadAxis::LeftTrigger, 1.0)), &rows, 1, 0, 0);
        assert!((out.scalars[scalar::GRIP_VALUE] - 1.0).abs() < 1e-6);
        assert!((out.scalars[scalar::GRIP_FORCE] - 1.0).abs() < 1e-6);
        assert_eq!(out.buttons & (1 << 1), 0, "grip/click is the shoulder");
    }

    #[test]
    fn a_trigger_axis_fills_its_leaf_even_when_only_the_touch_row_is_bound() {
        let mut rows = default_rows();
        rows[11] = PadBinding::unbound();
        let mut mapper = PadMapper::new();
        let out = mapper.step(&pad(0, axis_only(PadAxis::RightTrigger, 0.6)), &rows, 1, 0, 0);
        assert!((out.scalars[scalar::TRIGGER_VALUE] - 0.6).abs() < 0.02);
    }

    #[test]
    fn stick_axes_stay_signed_on_both_halves() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let out = mapper.step(&pad(0, axis_only(PadAxis::LeftX, -0.8)), &rows, 1, 0, 0);
        assert!(out.scalars[scalar::STICK_X] < -0.5, "left push is negative");
        let out = mapper.step(&pad(0, axis_only(PadAxis::LeftX, 0.8)), &rows, 1, 10_000, 0);
        assert!(out.scalars[scalar::STICK_X] > 0.5, "right push is positive");
        assert_eq!(out.scalars[scalar::STICK_Y], 0.0);
    }

    #[test]
    fn a_deadzone_at_rest_yields_exact_zero() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let out = mapper.step(&pad(0, axis_only(PadAxis::LeftX, 0.05)), &rows, 1, 0, 0);
        assert_eq!(out.scalars[scalar::STICK_X], 0.0);
    }

    #[test]
    fn an_invalid_sample_releases_everything() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        mapper.step(&pad(0xff, axis_only(PadAxis::RightTrigger, 1.0)), &rows, 1, 0, 0);
        let lost = PadState::build(PadSource::Pc, 7, 0, 0xff, [1.0; PAD_AXIS_COUNT], None, false, false);
        let out = mapper.step(&lost, &rows, 1, 10_000, 0);
        assert!(!out.tracked);
        assert_eq!(out.buttons, 0);
        assert_eq!(out.scalars, [0.0; SCALAR_COUNT]);
    }

    #[test]
    fn a_new_device_must_release_before_pressing() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let a = pad(1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT]);
        assert_eq!(mapper.step(&a, &rows, 1, 0, 0).buttons, 1 << 5);
        let other = PadState::build(PadSource::Pc, 8, 0, 1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT], None, true, true);
        let out = mapper.step(&other, &rows, 1, 10_000, 0);
        assert_eq!(out.buttons & (1 << 5), 0, "no stuck press across devices");
        let released = PadState::build(PadSource::Pc, 8, 0, 0, [0.0; PAD_AXIS_COUNT], None, true, true);
        mapper.step(&released, &rows, 1, 20_000, 0);
        let out = mapper.step(&other, &rows, 1, 30_000, 0);
        assert_eq!(out.buttons & (1 << 5), 1 << 5);
    }

    #[test]
    fn sequence_increases_and_session_rolls_over() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        mapper.rotate_session(99);
        let first = mapper.step(&pad(0, [0.0; PAD_AXIS_COUNT]), &rows, 0, 0, 0);
        let second = mapper.step(&pad(0, [0.0; PAD_AXIS_COUNT]), &rows, 0, 1_000, 0);
        assert_eq!(first.session, 99);
        assert_eq!(first.sequence + 1, second.sequence);
        mapper.rotate_session(100);
        let third = mapper.step(&pad(0, [0.0; PAD_AXIS_COUNT]), &rows, 0, 2_000, 0);
        assert_eq!(third.session, 100);
        assert_eq!(third.sequence, 1);
    }

    #[test]
    fn hands_are_independent() {
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let a = pad(1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT]);
        let right = mapper.step(&a, &rows, 1, 0, 0);
        let left = mapper.step(&a, &rows, 0, 0, 0);
        assert_eq!(right.hand, 1);
        assert_eq!(left.hand, 0);
        assert_eq!(right.buttons, left.buttons);
        assert_ne!(right.sequence, left.sequence);
    }

    #[test]
    fn an_unbound_row_sends_nothing() {
        let mut rows = default_rows();
        rows[2] = PadBinding::unbound();
        let mut mapper = PadMapper::new();
        let out = mapper.step(&pad(1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT]), &rows, 1, 0, 0);
        assert_eq!(out.buttons, 0);
    }

    #[test]
    fn active_inputs_reports_live_values_only() {
        let list = active_inputs(&pad(0, axis_only(PadAxis::LeftX, 0.0)));
        assert!(list.is_empty());
        let list = active_inputs(&pad(1 << PadButton::Y as u32, axis_only(PadAxis::LeftX, -0.5)));
        assert!(list.iter().any(|(i, _)| *i == PadInput::Button(PadButton::Y)));
        assert!(list
            .iter()
            .any(|(i, v)| *i == PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive) && *v < 0.0));
    }

    #[test]
    fn an_analog_row_bound_to_a_boolean_leaf_still_latches() {
        let mut rows = default_rows();
        rows[2] = PadBinding {
            input: PadInput::Axis(PadAxis::RightTrigger, AxisDirection::Positive),
            mode: PadMode::Analog,
            threshold: 40,
            ..PadBinding::default()
        };
        let mut mapper = PadMapper::new();
        let out = mapper.step(&pad(0, axis_only(PadAxis::RightTrigger, 0.6)), &rows, 1, 0, 0);
        assert_eq!(out.buttons & (1 << 5), 1 << 5, "A/click latched from the trigger");
        let out = mapper.step(&pad(0, axis_only(PadAxis::RightTrigger, 0.2)), &rows, 1, 10_000, 0);
        assert_eq!(out.buttons & (1 << 5), 0);
    }
}
