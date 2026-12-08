//! Drawn controller layout, expressed as data.
//!
//! One implementation serves every family: [`regions`] returns the normalized
//! rectangle of each control plus the input it represents, and the Slint
//! component draws exactly those regions. A capability the device does not
//! report has no region, so it cannot be hovered, highlighted or bound.
//!
//! Coordinates are fractions of the drawn body's bounding box, origin at the
//! top-left, x right, y down.

use super::device::{PadCaps, PadFamily};
use super::schema::{AxisDirection, PadAxis, PadButton, PadInput};

/// Where a control sits, and what it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadRegion {
    pub input: PadInput,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Half the square length of a stick's travel, as a fraction of the body
    /// width. Zero for non-stick controls.
    pub travel: f32,
}

impl PadRegion {
    fn button(button: PadButton, x: f32, y: f32, w: f32, h: f32) -> PadRegion {
        PadRegion {
            input: PadInput::Button(button),
            x,
            y,
            w,
            h,
            travel: 0.0,
        }
    }

    fn axis(axis: PadAxis, x: f32, y: f32, w: f32, h: f32, travel: f32) -> PadRegion {
        PadRegion {
            input: PadInput::Axis(axis, AxisDirection::Positive),
            x,
            y,
            w,
            h,
            travel,
        }
    }

    /// True when the point (fx, fy) in body fractions is inside the region.
    pub fn contains(&self, fx: f32, fy: f32) -> bool {
        fx >= self.x && fx <= self.x + self.w && fy >= self.y && fy <= self.y + self.h
    }
}

/// Body aspect ratio (width / height) for a family. The Xbox-style body is the
/// widest; the Switch Pro shell is nearly the same, PlayStation slightly rounder.
pub fn body_aspect(family: PadFamily) -> f32 {
    match family {
        PadFamily::Xbox => 1.72,
        PadFamily::PlayStation => 1.66,
        PadFamily::Switch => 1.78,
        PadFamily::Generic => 1.7,
    }
}

/// Every control the device actually has, in a stable order (buttons, then
/// sticks, then triggers, then hat directions when the hat is the D-pad).
pub fn regions(family: PadFamily, caps: &PadCaps) -> Vec<PadRegion> {
    let caps = caps.sanitized();
    let mut out = Vec::new();
    let face = [PadButton::A, PadButton::B, PadButton::X, PadButton::Y];

    // Face cluster: bottom, right, left, top diamonds on the right-hand side.
    let face_positions = [(0.760, 0.470), (0.828, 0.380), (0.692, 0.380), (0.760, 0.290)];
    for (button, (x, y)) in face.iter().zip(face_positions) {
        if caps.has_button(*button) {
            out.push(PadRegion::button(*button, x, y, 0.058, 0.058 * body_aspect(family)));
        }
    }

    // Left stick (thumbrest) and right stick.
    if caps.has_axis(PadAxis::LeftX) && caps.has_axis(PadAxis::LeftY) {
        out.push(PadRegion::axis(PadAxis::LeftX, 0.300, 0.290, 0.108, 0.108, 0.042));
    }
    if caps.has_axis(PadAxis::RightX) && caps.has_axis(PadAxis::RightY) {
        out.push(PadRegion::axis(PadAxis::RightX, 0.640, 0.560, 0.108, 0.108, 0.042));
    }

    // D-pad: four directions, drawn as a cross at the left.
    let dpad = [
        (PadButton::DpadUp, 0.200, 0.480, 0.040, 0.052, 0.050),
        (PadButton::DpadDown, 0.200, 0.536, 0.040, 0.052, 0.050),
        (PadButton::DpadLeft, 0.152, 0.508, 0.052, 0.040, 0.050),
        (PadButton::DpadRight, 0.196, 0.508, 0.052, 0.040, 0.050),
    ];
    for (button, x, y, w, h, _) in dpad {
        if caps.has_button(button) {
            out.push(PadRegion::button(button, x, y, w, h));
        }
    }

    // Triggers on the top edge, drawn as vertical bars.
    if caps.has_axis(PadAxis::LeftTrigger) {
        out.push(PadRegion::axis(PadAxis::LeftTrigger, 0.058, 0.060, 0.150, 0.085, 0.0));
    }
    if caps.has_axis(PadAxis::RightTrigger) {
        out.push(PadRegion::axis(PadAxis::RightTrigger, 0.792, 0.060, 0.150, 0.085, 0.0));
    }

    // Shoulders sit under the triggers.
    let shoulders = [
        (PadButton::LeftShoulder, 0.066, 0.160, 0.150, 0.075),
        (PadButton::RightShoulder, 0.796, 0.160, 0.150, 0.075),
    ];
    for (button, x, y, w, h) in shoulders {
        if caps.has_button(button) {
            out.push(PadRegion::button(button, x, y, w, h));
        }
    }

    // Menu cluster in the middle.
    let menu = [
        (PadButton::Back, 0.415, 0.470, 0.058, 0.070),
        (PadButton::Start, 0.530, 0.470, 0.058, 0.070),
        (PadButton::Guide, 0.478, 0.360, 0.052, 0.062),
    ];
    for (button, x, y, w, h) in menu {
        if caps.has_button(button) {
            out.push(PadRegion::button(button, x, y, w, h));
        }
    }

    // Stick clicks are drawn on the face of each stick.
    for (button, _axis, x, y) in [
        (PadButton::LeftStick, PadAxis::LeftX, 0.300, 0.290),
        (PadButton::RightStick, PadAxis::RightX, 0.640, 0.560),
    ] {
        if caps.has_button(button) {
            out.push(PadRegion::button(button, x + 0.030, y + 0.030, 0.048, 0.048));
        }
    }

    // Extra buttons reported by unusual hardware: a row along the bottom so
    // they exist visually instead of being invisible-but-bound.
    let misc = [PadButton::Misc1, PadButton::Misc2, PadButton::Misc3, PadButton::Misc4];
    let mut shown = 0;
    for button in misc {
        if caps.has_button(button) {
            out.push(PadRegion::button(button, 0.300 + 0.100 * shown as f32, 0.900, 0.070, 0.070));
            shown += 1;
        }
    }
    out
}

/// Inputs a device exposes, in the order the binding table lists them.
/// Used by the binding UI to build the picker and by tests to prove the UI
/// never offers an input the device lacks.
pub fn available_inputs(caps: &PadCaps) -> Vec<PadInput> {
    let caps = caps.sanitized();
    let mut out = Vec::new();
    for button in PadButton::ALL {
        if caps.has_button(button) {
            out.push(PadInput::Button(button));
        }
    }
    for axis in PadAxis::ALL {
        if !caps.has_axis(axis) {
            continue;
        }
        if axis.is_trigger() {
            out.push(PadInput::Axis(axis, AxisDirection::Positive));
        } else {
            out.push(PadInput::Axis(axis, AxisDirection::Positive));
            out.push(PadInput::Axis(axis, AxisDirection::Negative));
        }
    }
    out
}

/// Human label for an input under a family's legends.
pub fn input_label(input: PadInput, family: PadFamily) -> String {
    let face = family.face_labels();
    match input {
        PadInput::None => "None".into(),
        PadInput::Button(b) => match b {
            PadButton::A => face[0].into(),
            PadButton::B => face[1].into(),
            PadButton::X => face[2].into(),
            PadButton::Y => face[3].into(),
            other => other.name().into(),
        },
        PadInput::Axis(a, AxisDirection::Positive) => format!("{}+", a.name()),
        PadInput::Axis(a, AxisDirection::Negative) => format!("{}-", a.name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conventional_pad_draws_every_control_it_claims() {
        let caps = PadCaps::default();
        let regions = regions(PadFamily::Xbox, &caps);
        let has = |input: PadInput| regions.iter().any(|r| r.input == input);
        for button in [
            PadButton::A,
            PadButton::B,
            PadButton::X,
            PadButton::Y,
            PadButton::LeftShoulder,
            PadButton::RightShoulder,
            PadButton::Back,
            PadButton::Start,
            PadButton::Guide,
            PadButton::LeftStick,
            PadButton::RightStick,
            PadButton::DpadUp,
            PadButton::DpadDown,
            PadButton::DpadLeft,
            PadButton::DpadRight,
        ] {
            assert!(has(PadInput::Button(button)), "missing region for {button:?}");
        }
        for axis in [
            PadAxis::LeftX,
            PadAxis::RightX,
            PadAxis::LeftTrigger,
            PadAxis::RightTrigger,
        ] {
            assert!(
                has(PadInput::Axis(axis, AxisDirection::Positive)),
                "missing region for {axis:?}"
            );
        }
    }

    #[test]
    fn a_sparse_device_has_no_phantom_controls() {
        let caps = PadCaps {
            buttons: (1 << PadButton::A as u32) | (1 << PadButton::B as u32),
            axes: 1 << PadAxis::LeftX as u32,
            hat: false,
        };
        let regions = regions(PadFamily::Generic, &caps);
        assert!(regions.iter().all(|r| matches!(
            r.input,
            PadInput::Button(PadButton::A) | PadInput::Button(PadButton::B) | PadInput::Axis(PadAxis::LeftX, _)
        )));
        assert!(!regions
            .iter()
            .any(|r| r.input == PadInput::Button(PadButton::RightShoulder)));
    }

    #[test]
    fn a_hat_only_device_still_draws_the_dpad() {
        let caps = PadCaps {
            buttons: 0,
            axes: 0,
            hat: true,
        };
        let regions = regions(PadFamily::Switch, &caps);
        for button in [
            PadButton::DpadUp,
            PadButton::DpadDown,
            PadButton::DpadLeft,
            PadButton::DpadRight,
        ] {
            assert!(regions.iter().any(|r| r.input == PadInput::Button(button)));
        }
    }

    #[test]
    fn additional_buttons_are_drawn_not_hidden() {
        let caps = PadCaps {
            buttons: PadCaps::conventional_buttons() | (1 << PadButton::Misc1 as u32) | (1 << PadButton::Misc2 as u32),
            axes: PadCaps::conventional_axes(),
            hat: false,
        };
        let regions = regions(PadFamily::Generic, &caps);
        assert!(regions.iter().any(|r| r.input == PadInput::Button(PadButton::Misc1)));
        assert!(regions.iter().any(|r| r.input == PadInput::Button(PadButton::Misc2)));
    }

    #[test]
    fn regions_stay_inside_the_body_and_do_not_overlap_the_hit_test() {
        for family in [PadFamily::Xbox, PadFamily::PlayStation, PadFamily::Switch, PadFamily::Generic] {
            let regions = regions(family, &PadCaps::default());
            for r in &regions {
                assert!(r.x >= 0.0 && r.x + r.w <= 1.0, "{:?} x out of body", r.input);
                assert!(r.y >= 0.0 && r.y + r.h <= 1.0, "{:?} y out of body", r.input);
                assert!(r.contains(r.x + r.w / 2.0, r.y + r.h / 2.0));
                assert!(!r.contains(r.x - 0.01, r.y));
            }
        }
    }

    #[test]
    fn available_inputs_match_capabilities() {
        let caps = PadCaps {
            buttons: (1 << PadButton::A as u32) | (1 << PadButton::B as u32),
            axes: 1 << PadAxis::LeftTrigger as u32,
            hat: false,
        };
        let inputs = available_inputs(&caps);
        assert!(inputs.contains(&PadInput::Button(PadButton::A)));
        assert!(!inputs.contains(&PadInput::Button(PadButton::Y)));
        // A trigger is one-sided: no negative half.
        assert_eq!(inputs.iter().filter(|i| matches!(i, PadInput::Axis(..))).count(), 1);
        assert!(inputs.contains(&PadInput::Axis(PadAxis::LeftTrigger, AxisDirection::Positive)));
        // A two-sided axis offers both halves.
        let full = available_inputs(&PadCaps::default());
        assert!(full.contains(&PadInput::Axis(PadAxis::LeftX, AxisDirection::Negative)));
    }

    #[test]
    fn labels_use_the_family_legends() {
        assert_eq!(input_label(PadInput::Button(PadButton::A), PadFamily::Xbox), "A");
        assert_eq!(input_label(PadInput::Button(PadButton::A), PadFamily::PlayStation), "Cross");
        assert_eq!(input_label(PadInput::Button(PadButton::A), PadFamily::Switch), "B");
        assert_eq!(
            input_label(PadInput::Axis(PadAxis::LeftX, AxisDirection::Negative), PadFamily::Xbox),
            "Left stick X-"
        );
    }
}
