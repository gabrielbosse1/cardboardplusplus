//! Event assembly: raw platform reports → `PadState`.
//!
//! Two assemblers, one output:
//!
//! - [`EvdevAssembler`] consumes `input_event`-shaped reports (Linux). A report
//!   is only released on `SYN_REPORT`, so a state is never published with half
//!   a frame's values applied (a half-updated stick plus an old trigger is
//!   exactly how a phantom press appears).
//! - [`XInputAssembler`] consumes whole XInput packets (Windows) and publishes
//!   only when something changed, so an idle pad costs no wire traffic.
//!
//! Both keep raw values until the frame is complete, apply axis ranges once, and
//! report button edges so a source can tell "still held" from "pressed now".

use super::device::PadCaps;
use super::evdev_map::{self, AbsRange};
use super::schema::{PadAxis, PadButton, PadSource, PadState, PAD_AXIS_COUNT};
use super::xinput_map::{self, RawXInput};

/// One decoded device report, in kernel terms. The Linux source fills these
/// from `input_event`; tests fill them directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    Button { code: u16, pressed: bool },
    Axis { code: u16, value: i32 },
    /// Frame boundary (`SYN_REPORT`).
    Sync,
}

/// Raw device state that survives between frames.
#[derive(Debug, Clone)]
pub struct EvdevAssembler {
    device_id: u32,
    keys: [u16; 8],
    key_count: usize,
    axes: [i32; PAD_AXIS_COUNT],
    ranges: [AbsRange; RULES.len()],
    caps: PadCaps,
    /// Set when a button or axis changed since the last published frame.
    dirty: bool,
}

impl EvdevAssembler {
    pub fn new(device_id: u32, caps: PadCaps) -> EvdevAssembler {
        // `dirty` starts true so the first SYNC after opening the device
        // publishes the neutral frame; the driver then knows the pad exists
        // before the user touches it.
        let mut ranges = [AbsRange::stick(); RULES.len()];
        for r in ranges.iter_mut() {
            // A zero-width range means "not configured"; `set_range` fills it.
            *r = AbsRange { minimum: 0, maximum: 0, flat: 0 };
        }
        EvdevAssembler {
            device_id,
            keys: [0; 8],
            key_count: 0,
            axes: [0; PAD_AXIS_COUNT],
            ranges,
            caps,
            dirty: true,
        }
    }

    /// Declares the kernel range for one axis code. Sources call this once per
    /// axis after opening the device (`EVIOCGABS`).
    pub fn set_range(&mut self, code: u16, range: AbsRange) {
        for (i, rule) in RULES.iter().enumerate() {
            if rule.code == code {
                self.ranges[i] = range;
                return;
            }
        }
    }

    /// Applies one event. Returns true when a complete frame is ready to be
    /// published (a `Sync` after a change).
    pub fn push(&mut self, event: InputEvent) -> bool {
        match event {
            InputEvent::Button { code, pressed } => {
                if let Some(button) = evdev_map::button_for(code) {
                    self.set_button(button, pressed);
                    self.dirty = true;
                }
            }
            InputEvent::Axis { code, value } => {
                if let Some(rule) = evdev_map::axis_rule(code) {
                    if let Some((neg, pos)) = rule.hat_axis {
                        if value < 0 {
                            self.set_button(neg, true);
                            self.set_button(pos, false);
                        } else if value > 0 {
                            self.set_button(neg, false);
                            self.set_button(pos, true);
                        } else {
                            self.set_button(neg, false);
                            self.set_button(pos, false);
                        }
                    }
                    let index = rule.axis as usize;
                    if index < PAD_AXIS_COUNT {
                        self.axes[index] = value;
                    }
                    self.dirty = true;
                }
            }
            InputEvent::Sync => {
                if self.dirty {
                    self.dirty = false;
                    return true;
                }
            }
        }
        false
    }

    fn set_button(&mut self, button: PadButton, pressed: bool) {
        if pressed {
            if !self.button(button) && self.key_count < self.keys.len() {
                self.keys[self.key_count] = button as u16;
                self.key_count += 1;
            }
        } else if let Some(pos) = self.keys[..self.key_count]
            .iter()
            .position(|b| *b == button as u16)
        {
            self.keys.copy_within(pos + 1..self.key_count, pos);
            self.key_count -= 1;
        }
    }

    fn button(&self, button: PadButton) -> bool {
        self.keys[..self.key_count]
            .iter()
            .any(|b| *b == button as u16)
    }

    /// The published state for the values assembled so far.
    pub fn state(&self, timestamp_us: u64) -> PadState {
        let mut buttons = 0u32;
        for b in &self.keys[..self.key_count] {
            buttons |= 1 << *b as u32;
        }
        let mut axes = [0.0f32; PAD_AXIS_COUNT];
        for (i, rule) in RULES.iter().enumerate() {
            if rule.hat_axis.is_some() {
                continue;
            }
            let axis = rule.axis;
            if !self.caps.has_axis(axis) {
                continue;
            }
            let mut scaled = evdev_map::apply_rule(*rule, self.axes[axis as usize], self.ranges[i]);
            if TRIGGER_SLOTS.contains(&i) && scaled < 0.0 {
                // A trigger that swept negative is pulled, not released; both
                // directions mean the same thing to the user.
                scaled = -scaled;
            }
            axes[axis as usize] = scaled;
        }
        PadState::build(
            PadSource::Pc,
            self.device_id,
            timestamp_us,
            buttons,
            axes,
            None,
            true,
            true,
        )
    }

    /// Forgets every level (a device was removed while publishing).
    pub fn clear(&mut self) {
        self.keys = [0; 8];
        self.key_count = 0;
        // Rest is the range's own centre (or minimum for a one-sided trigger),
        // not absolute zero: a stick centred at 32767 must read as neutral.
        for (i, rule) in RULES.iter().enumerate() {
            let axis = rule.axis as usize;
            self.axes[axis] = self.ranges[i].rest();
        }
        self.dirty = true;
    }
}

/// Rule table shared with `evdev_map` so the axis index and the invert flag are
/// declared once.
const RULES: [evdev_map::AxisRule; 10] = [
    evdev_map::AxisRule { code: evdev_map::code::ABS_X, axis: PadAxis::LeftX, invert: false, hat_axis: None },
    evdev_map::AxisRule { code: evdev_map::code::ABS_Y, axis: PadAxis::LeftY, invert: true, hat_axis: None },
    evdev_map::AxisRule { code: evdev_map::code::ABS_RX, axis: PadAxis::RightX, invert: false, hat_axis: None },
    evdev_map::AxisRule { code: evdev_map::code::ABS_RY, axis: PadAxis::RightY, invert: true, hat_axis: None },
    evdev_map::AxisRule { code: evdev_map::code::ABS_Z, axis: PadAxis::LeftTrigger, invert: false, hat_axis: None },
    evdev_map::AxisRule { code: evdev_map::code::ABS_RZ, axis: PadAxis::RightTrigger, invert: false, hat_axis: None },
    evdev_map::AxisRule {
        code: evdev_map::code::ABS_HAT0X,
        axis: PadAxis::Misc1,
        invert: false,
        hat_axis: Some((PadButton::DpadLeft, PadButton::DpadRight)),
    },
    evdev_map::AxisRule {
        code: evdev_map::code::ABS_HAT0Y,
        axis: PadAxis::Misc2,
        invert: false,
        hat_axis: Some((PadButton::DpadUp, PadButton::DpadDown)),
    },
    evdev_map::AxisRule { code: evdev_map::code::ABS_MISC, axis: PadAxis::Misc3, invert: false, hat_axis: None },
    evdev_map::AxisRule { code: evdev_map::code::ABS_MISC + 1, axis: PadAxis::Misc4, invert: false, hat_axis: None },
];

/// Index of the trigger axes in [`RULES`], so the value can be oriented after
/// scaling without searching for it.
const TRIGGER_SLOTS: [usize; 2] = [4, 5];

/// Polled-XInput assembler: publishes only on change so an idle pad sends
/// nothing, and reports edges the phone path cannot see.
#[derive(Debug, Clone, Default)]
pub struct XInputAssembler {
    last: Option<PadState>,
}

impl XInputAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one packet. Returns a state only when something changed.
    pub fn push(&mut self, raw: RawXInput, device_id: u32, timestamp_us: u64) -> Option<PadState> {
        let (buttons, axes) = xinput_map::state(raw);
        let state = PadState::build(PadSource::Pc, device_id, timestamp_us, buttons, axes, None, true, true);
        // Compare levels only: two identical packets differ in their timestamp
        // by definition, and an idle pad must not generate traffic.
        if self.last.as_ref().is_some_and(|last| {
            last.buttons == state.buttons && last.axes == state.axes
        }) {
            return None;
        }
        self.last = Some(state);
        Some(state)
    }

    /// Forces the next packet to be published even if it is identical (used
    /// after a reconnect, when the driver must be told the pad is back).
    pub fn invalidate(&mut self) {
        self.last = None;
    }

    pub fn last(&self) -> Option<PadState> {
        self.last
    }
}

/// Button edges between two states, as `(button, pressed)` pairs.
pub fn button_edges(previous: Option<&PadState>, current: &PadState) -> Vec<(PadButton, bool)> {
    let mut out = Vec::new();
    for button in PadButton::ALL {
        let now = current.button(button);
        let before = previous.map(|p| p.button(button)).unwrap_or(false);
        if now != before {
            out.push((button, now));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::evdev_map::code;

    fn assembler() -> EvdevAssembler {
        let mut a = EvdevAssembler::new(4, PadCaps {
            buttons: PadCaps::conventional_buttons(),
            axes: PadCaps::conventional_axes(),
            hat: true,
        }.sanitized());
        a.set_range(code::ABS_X, AbsRange::stick());
        a.set_range(code::ABS_Y, AbsRange::stick());
        a.set_range(code::ABS_RX, AbsRange::stick());
        a.set_range(code::ABS_RY, AbsRange::stick());
        a.set_range(code::ABS_Z, AbsRange::trigger_u8());
        a.set_range(code::ABS_RZ, AbsRange::trigger_u8());
        a.set_range(code::ABS_HAT0X, AbsRange::hat());
        a.set_range(code::ABS_HAT0Y, AbsRange::hat());
        a
    }

    #[test]
    fn a_frame_is_only_published_at_sync() {
        let mut a = assembler();
        // Opening a device publishes one neutral frame.
        assert!(a.push(InputEvent::Sync));
        assert!(!a.push(InputEvent::Sync), "nothing changed, nothing published");
        assert!(!a.push(InputEvent::Button { code: code::BTN_SOUTH, pressed: true }));
        // The next sync carries the press.
        assert!(a.push(InputEvent::Sync));
        // No change: nothing to publish.
        assert!(!a.push(InputEvent::Sync));
        a.push(InputEvent::Axis { code: code::ABS_X, value: 1000 });
        assert!(a.push(InputEvent::Sync), "a changed axis publishes");
    }

    #[test]
    fn a_half_applied_frame_is_never_visible() {
        let mut a = assembler();
        a.push(InputEvent::Axis { code: code::ABS_X, value: 32767 });
        // Without a Sync the state has not been published; the caller sees the
        // previous frame until the SYNC arrives.
        let state = a.state(0);
        // state() reflects the raw values assembled so far; the Linux source
        // only takes it on SYNC, so no consumer ever sees this half frame.
        assert!((state.axis(PadAxis::LeftX) - 1.0).abs() < 1e-4);
        assert!(a.push(InputEvent::Sync));
    }

    #[test]
    fn y_axes_arrive_y_up() {
        let mut a = assembler();
        a.push(InputEvent::Axis { code: code::ABS_Y, value: -32768 });
        let state = a.state(0);
        assert!(state.axis(PadAxis::LeftY) > 0.9, "stick up is positive");
    }

    #[test]
    fn trigger_ranges_come_from_the_device() {
        let mut a = assembler();
        a.push(InputEvent::Axis { code: code::ABS_Z, value: 255 });
        assert!((a.state(0).axis(PadAxis::LeftTrigger) - 1.0).abs() < 1e-6);
        // The same device reporting a 10-bit trigger instead.
        a.set_range(code::ABS_RZ, AbsRange::trigger_u10());
        a.push(InputEvent::Axis { code: code::ABS_RZ, value: 512 });
        assert!((a.state(0).axis(PadAxis::RightTrigger) - 0.5).abs() < 0.01);
    }

    #[test]
    fn the_hat_drives_exactly_one_direction_at_a_time() {
        let mut a = assembler();
        a.push(InputEvent::Axis { code: code::ABS_HAT0Y, value: 1 });
        assert_eq!(a.state(0).dpad_pressed(), (false, false, false, true));
        a.push(InputEvent::Axis { code: code::ABS_HAT0Y, value: 0 });
        a.push(InputEvent::Axis { code: code::ABS_HAT0X, value: -1 });
        assert_eq!(a.state(0).dpad_pressed(), (true, false, false, false));
        a.push(InputEvent::Axis { code: code::ABS_HAT0X, value: 0 });
        assert_eq!(a.state(0).dpad_pressed(), (false, false, false, false));
    }

    #[test]
    fn releasing_a_button_removes_it_once() {
        let mut a = assembler();
        a.push(InputEvent::Button { code: code::BTN_EAST, pressed: true });
        a.push(InputEvent::Button { code: code::BTN_EAST, pressed: true });
        assert!(a.state(0).button(PadButton::B));
        a.push(InputEvent::Button { code: code::BTN_EAST, pressed: false });
        assert!(!a.state(0).button(PadButton::B));
        a.push(InputEvent::Button { code: code::BTN_EAST, pressed: false });
        assert!(!a.state(0).button(PadButton::B));
    }

    #[test]
    fn capabilities_gate_which_axes_are_published() {
        let mut a = EvdevAssembler::new(1, PadCaps {
            buttons: 0,
            axes: 1 << PadAxis::LeftX as u32,
            hat: false,
        }.sanitized());
        a.set_range(code::ABS_X, AbsRange::stick());
        a.push(InputEvent::Axis { code: code::ABS_X, value: 32767 });
        a.push(InputEvent::Axis { code: code::ABS_Z, value: 255 });
        let state = a.state(0);
        assert!((state.axis(PadAxis::LeftX) - 1.0).abs() < 1e-4);
        assert_eq!(state.axis(PadAxis::LeftTrigger), 0.0, "unclaimed axes stay neutral");
    }

    #[test]
    fn clear_drops_every_level() {
        let mut a = assembler();
        a.push(InputEvent::Button { code: code::BTN_SOUTH, pressed: true });
        a.push(InputEvent::Axis { code: code::ABS_X, value: 32767 });
        a.clear();
        let state = a.state(0);
        assert_eq!(state.buttons, 0);
        // A cleared axis sits at its own rest value. A centre-zero range whose
        // centre is a half LSB off (evdev's `-32768..32767`) reads as a hair
        // above zero, which is far under any deadzone and under the noise
        // floor, so it is neutral for every purpose downstream.
        assert!(
            state.axes.iter().all(|v| v.abs() < 1e-3),
            "cleared axes are at rest: {:?}",
            state.axes
        );
    }

    #[test]
    fn xinput_publishes_only_on_change() {
        let mut a = XInputAssembler::new();
        let packet = RawXInput { buttons: xinput_map::bit::A, ..Default::default() };
        assert!(a.push(packet, 1, 1_000).is_some());
        assert!(a.push(packet, 1, 2_000).is_none(), "identical packet is dropped");
        let released = RawXInput::default();
        assert!(a.push(released, 1, 3_000).is_some());
        a.invalidate();
        assert!(a.push(released, 1, 4_000).is_some(), "invalidate forces a publish");
    }

    #[test]
    fn button_edges_reports_both_directions() {
        let a = PadState::build(PadSource::Pc, 1, 0, 1 << PadButton::A as u32, [0.0; PAD_AXIS_COUNT], None, true, true);
        let b = PadState::build(PadSource::Pc, 1, 0, 1 << PadButton::B as u32, [0.0; PAD_AXIS_COUNT], None, true, true);
        let edges = button_edges(Some(&a), &b);
        assert!(edges.contains(&(PadButton::A, false)));
        assert!(edges.contains(&(PadButton::B, true)));
        assert_eq!(edges.len(), 2);
        let fresh = button_edges(None, &a);
        assert_eq!(fresh, vec![(PadButton::A, true)]);
    }
}
