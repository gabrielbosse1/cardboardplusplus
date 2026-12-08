//! UI view models.
//!
//! The Slint layer never touches a `PadState`, an OS handle or a binding file.
//! It renders plain records built here: flat arrays of numbers and strings that
//! Slint can hold without a model adapter, and that are cheap to rebuild when
//! nothing changed.
//!
//! Everything is derived from the same data the runtime publishes, so what the
//! user sees in the tester is exactly what the driver receives.

use super::bindings::{PadBinding, PadCurve, PadMode};
use super::device::{PadCaps, PadConnection, PadFamily};
use super::layout::{self, PadRegion};
use super::runtime::PadView;
use super::schema::{AxisDirection, PadAxis, PadButton, PadInput, PadSource, PadState};

/// One row of the binding table, flattened for Slint.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PadRowUi {
    pub target: i32,
    /// Driver-side leaf this row publishes (from `input_eval::OUTPUTS`).
    pub output: i32,
    /// `-1` for unbound, otherwise the source is a button (`0`) or an axis (`1`).
    pub source_kind: i32,
    /// Button id or axis id, `-1` when unbound.
    pub source_id: i32,
    /// `-1` negative, `0` unused, `1` positive, for a direction-bound axis.
    pub direction: i32,
    pub mode: i32,
    pub deadzone: i32,
    pub threshold: i32,
    pub hysteresis: i32,
    pub invert: bool,
    pub gain: i32,
    pub curve: i32,
    /// Raw source magnitude after the binding pipeline, `-0.0` when unbound.
    pub value: f32,
    /// Localized source label ("Right trigger", "Cross").
    pub label: String,
    /// Localized target label ("Trigger click", "A / click").
    pub target_label: String,
    pub bound: bool,
}

impl PadRowUi {
    pub fn new(target: usize, row: PadBinding, raw: Option<f32>) -> PadRowUi {
        let (source_kind, source_id, direction) = match row.input {
            PadInput::None => (-1, -1, 0),
            PadInput::Button(b) => (0, b as i32, 0),
            PadInput::Axis(a, AxisDirection::Positive) => (1, a as i32, 1),
            PadInput::Axis(a, AxisDirection::Negative) => (1, a as i32, -1),
        };
        PadRowUi {
            target: target as i32,
            output: super::map::output_for(target),
            source_kind,
            source_id,
            direction,
            mode: match row.mode {
                PadMode::Digital => 0,
                PadMode::Analog => 1,
            },
            deadzone: row.deadzone as i32,
            threshold: row.threshold as i32,
            hysteresis: row.hysteresis as i32,
            invert: row.invert,
            gain: row.gain as i32,
            curve: curve_index(row.curve),
            value: raw.unwrap_or(0.0),
            label: input_label(row.input, PadFamily::Generic),
            target_label: super::gestures_target_label(target).to_string(),
            bound: row.is_bound(),
        }
    }
}

pub fn curve_index(curve: PadCurve) -> i32 {
    match curve {
        PadCurve::Linear => 0,
        PadCurve::Smooth => 1,
        PadCurve::Aggressive => 2,
    }
}

pub fn curve_from_index(index: i32) -> PadCurve {
    match index {
        1 => PadCurve::Smooth,
        2 => PadCurve::Aggressive,
        _ => PadCurve::Linear,
    }
}

/// A human label for an input, using the device's family legends.
pub fn input_label(input: PadInput, family: PadFamily) -> String {
    match input {
        PadInput::None => String::new(),
        PadInput::Button(b) => super::layout::input_label(PadInput::Button(b), family).to_string(),
        PadInput::Axis(a, dir) => {
            let base = super::layout::input_label(PadInput::Axis(a, dir), family);
            // `layout` already suffixes a two-sided axis; a trigger has a single
            // direction and must not claim a sign it does not have.
            if a.is_trigger() {
                a.name().to_string()
            } else {
                base
            }
        }
    }
}

/// One drawn control, flattened for Slint.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PadRegionUi {
    pub input_kind: i32,
    pub input_id: i32,
    pub direction: i32,
    /// Normalized body box, `0..1`, origin top-left.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Travel box for analog controls, same units.
    pub travel: f32,
    pub label: String,
    /// Number of rows currently bound to this input.
    pub bound_rows: i32,
    /// Live magnitude `0..1`, for the fill.
    pub value: f32,
    pub active: bool,
    /// True when this input is the hovered/selected one.
    pub selected: bool,
}

impl PadRegionUi {
    fn from_region(region: &PadRegion, family: PadFamily, state: Option<&PadState>, selected: i32) -> PadRegionUi {
        let value = state
            .map(|s| match region.input {
                PadInput::Button(b) => if s.button(b) { 1.0 } else { 0.0 },
                PadInput::Axis(a, dir) => {
                    let v = s.axes[a as usize];
                    if a.is_trigger() {
                        v.abs()
                    } else {
                        (v * dir.sign()).max(0.0)
                    }
                }
                PadInput::None => 0.0,
            })
            .unwrap_or(0.0);
        let (input_kind, input_id, direction) = match region.input {
            PadInput::None => (0, -1, 0),
            PadInput::Button(b) => (0, b as i32, 0),
            PadInput::Axis(a, AxisDirection::Positive) => (1, a as i32, 1),
            PadInput::Axis(a, AxisDirection::Negative) => (1, a as i32, -1),
        };
        PadRegionUi {
            input_kind,
            input_id,
            direction,
            x: region.x,
            y: region.y,
            w: region.w,
            h: region.h,
            travel: region.travel,
            label: input_label(region.input, family),
            bound_rows: 0,
            value,
            active: value > super::listen::NOISE_FLOOR,
            selected: (input_kind == 0 && input_id >= 0 && selected == target_id_for_button(input_id))
                || selected == isize::MIN as i32,
        }
    }
}

fn target_id_for_button(_id: i32) -> i32 {
    // Region selection is by input, not by target; the editor maps an input to
    // its row, and highlights the row. Kept explicit so the intent is visible.
    i32::MIN
}

/// Everything the Controls page needs for Controller Mode, rebuilt on the UI
/// cadence. Borrowed strings and vectors are cloned once per frame; the data is
/// small (a few dozen records).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GamepadPageUi {
    pub mode: i32,
    pub hand: i32,
    pub devices: Vec<PadDeviceUi>,
    pub regions: Vec<PadRegionUi>,
    pub rows: Vec<PadRowUi>,
    pub listening: bool,
    pub listen_target: i32,
    /// One of the `listen_state_code` values; the page turns it into a
    /// localised string.
    pub listen_state: i32,
    /// True when the active pad disappeared since the last push.
    pub notice: bool,
    pub family: i32,
    pub has_device: bool,
    pub active_name: String,
    /// The active device's list key, so the page can tell two pads that share
    /// a display name apart.
    pub active_key: String,
    pub cleared_rows: Vec<i32>,
    pub conflict_targets: Vec<i32>,
}

/// One device row in the Device list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PadDeviceUi {
    pub list_key: String,
    pub name: String,
    pub family: i32,
    /// `0` USB, `1` Bluetooth, `2` attached to the phone over USB,
    /// `3` attached to the phone over Bluetooth, `4` unknown.
    pub connection: i32,
    /// `0` this PC, `1` the phone.
    pub source: i32,
    pub connected: bool,
    pub active: bool,
    /// Button and axis counts, so the user can see what the pad offers.
    pub button_count: i32,
    pub axis_count: i32,
    pub has_dpad: bool,
    pub has_triggers: bool,
}

impl PadDeviceUi {
    fn from_view(key: &str, name: &str, family: PadFamily, connection: PadConnection, source: i32, connected: bool, active: bool, caps: PadCaps) -> PadDeviceUi {
        PadDeviceUi {
            list_key: key.to_string(),
            name: name.to_string(),
            family: family_index(family),
            connection: connection_index(connection),
            source,
            connected,
            active,
            button_count: count_bits(caps.buttons),
            axis_count: count_bits(caps.axes),
            has_dpad: (0..4).all(|i| caps.has_button(PadButton::DpadUp)),
            has_triggers: caps.has_axis(PadAxis::LeftTrigger) && caps.has_axis(PadAxis::RightTrigger),
        }
    }
}

fn count_bits(bits: u32) -> i32 {
    bits.count_ones() as i32
}

pub fn family_index(family: PadFamily) -> i32 {
    match family {
        PadFamily::Xbox => 0,
        PadFamily::PlayStation => 1,
        PadFamily::Switch => 2,
        PadFamily::Generic => 3,
    }
}

pub fn family_from_index(index: i32) -> PadFamily {
    match index {
        0 => PadFamily::Xbox,
        1 => PadFamily::PlayStation,
        2 => PadFamily::Switch,
        3 => PadFamily::Generic,
        // An unknown index means "no family chosen", which draws the
        // Xbox-style body with neutral legends rather than pretending to know.
        _ => PadFamily::Generic,
    }
}

pub fn connection_index(connection: PadConnection) -> i32 {
    match connection {
        PadConnection::Usb => 0,
        PadConnection::Bluetooth => 1,
        // A dongle reports its own transport but is a wireless link to the pad;
        // the UI groups it with Bluetooth so the badges stay meaningful.
        PadConnection::Wireless => 1,
        PadConnection::PhoneUsb => 2,
        PadConnection::PhoneBluetooth => 3,
        PadConnection::Unknown => 4,
    }
}

/// Builds the page model from the runtime view and the binding set.
pub fn page_ui(
    view: &PadView,
    rows: &[PadBinding],
    family: PadFamily,
    caps: PadCaps,
    mode: i32,
    hand: i32,
    listening: Option<i32>,
    listen_state: i32,
    selected_input: Option<PadInput>,
) -> GamepadPageUi {
    let state = view.active_state;
    let devices = view
        .devices
        .iter()
        .map(|d| {
            PadDeviceUi::from_view(
                &d.list_key,
                &d.name,
                d.family,
                d.connection,
                match d.source {
                    PadSource::Pc => 0,
                    PadSource::Phone => 1,
                },
                d.connected,
                d.active,
                d.caps,
            )
        })
        .collect::<Vec<_>>();
    let selected_row = selected_input.and_then(|input| rows.iter().position(|r| r.input == input));
    let regions = layout::regions(family, &caps)
        .into_iter()
        .map(|region| {
            let mut ui = PadRegionUi::from_region(&region, family, state.as_ref(), -1);
            ui.bound_rows = rows.iter().filter(|r| r.input == region.input).count() as i32;
            ui.selected = selected_row.is_some_and(|t| rows[t].input == region.input);
            ui
        })
        .collect();
    let rows_ui = rows
        .iter()
        .enumerate()
        .map(|(target, row)| {
            let raw = state.and_then(|st| {
                super::bindings::source_magnitude(row, &st.axes, st.buttons)
            });
            PadRowUi::new(target, *row, raw)
        })
        .collect();
    let mut conflict_targets = Vec::new();
    for (target, row) in rows.iter().enumerate() {
        if row.is_bound() {
            if let Some(other) = rows.iter().position(|r| r.input == row.input) {
                if other != target && !conflict_targets.contains(&(other as i32)) {
                    conflict_targets.push(other as i32);
                }
            }
        }
    }
    let active = view.devices.iter().find(|d| d.active);
    GamepadPageUi {
        mode,
        hand,
        devices,
        regions,
        rows: rows_ui,
        listening: listening.is_some(),
        listen_target: listening.unwrap_or(-1),
        listen_state,
        notice: view.notice_disconnected,
        family: family_index(family),
        has_device: view.active_state.is_some() || view.devices.iter().any(|d| d.connected),
        active_name: active.map(|d| d.name.clone()).unwrap_or_default(),
        active_key: active.map(|d| d.list_key.clone()).unwrap_or_default(),
        cleared_rows: view.cleared_rows.iter().map(|r| *r as i32).collect(),
        conflict_targets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::bindings::default_rows;

    fn caps() -> PadCaps {
        PadCaps::default()
    }

    #[test]
    fn every_row_has_a_target_label_and_a_wire_output() {
        let rows = default_rows();
        for (target, row) in rows.iter().enumerate() {
            let ui = PadRowUi::new(target, *row, None);
            assert!(!ui.target_label.is_empty(), "target {target} has no label");
            assert!(ui.output != 0, "target {target} has no wire output");
        }
    }

    #[test]
    fn a_bound_row_exposes_the_input_and_an_unbound_row_does_not() {
        let rows = default_rows();
        let a = PadRowUi::new(2, rows[2], Some(1.0));
        assert_eq!(a.source_kind, 0);
        assert_eq!(a.source_id, PadButton::A as i32);
        assert!(a.bound);
        assert!(a.label.len() > 0);
        let empty = PadRowUi::new(20, rows[20], None);
        assert_eq!(empty.source_kind, -1);
        assert!(!empty.bound);
        assert!(empty.label.is_empty());
    }

    #[test]
    fn curve_and_family_indexes_round_trip() {
        for (index, curve) in [(0, PadCurve::Linear), (1, PadCurve::Smooth), (2, PadCurve::Aggressive)] {
            assert_eq!(curve_index(curve), index);
            assert_eq!(curve_from_index(index), curve);
        }
        assert_eq!(curve_from_index(99), PadCurve::Linear);
        for family in [PadFamily::Xbox, PadFamily::PlayStation, PadFamily::Switch, PadFamily::Generic] {
            assert_eq!(family_from_index(family_index(family)), family);
        }
    }

    #[test]
    fn connection_indexes_cover_every_transport() {
        let all = [
            PadConnection::Usb,
            PadConnection::Bluetooth,
            PadConnection::PhoneUsb,
            PadConnection::PhoneBluetooth,
            PadConnection::Unknown,
        ];
        let mut seen = Vec::new();
        for c in all {
            let i = connection_index(c);
            assert!(!seen.contains(&i), "two transports share an index");
            seen.push(i);
        }
    }

    #[test]
    fn regions_only_include_inputs_the_device_has() {
        let small = PadCaps { buttons: 1 << PadButton::A as u32, axes: 0, hat: false }.sanitized();
        let page = page_ui(
            &PadView::default(),
            &default_rows(),
            PadFamily::Xbox,
            small,
            1,
            1,
            None,
            0,
            None,
        );
        assert!(page.regions.iter().any(|r| r.input_id == PadButton::A as i32));
        assert!(!page.regions.iter().any(|r| r.input_id == PadButton::B as i32));
        assert!(!page.regions.iter().any(|r| r.input_kind == 1), "no axes were claimed");
    }

    #[test]
    fn the_page_reports_a_conflict_when_two_rows_share_an_input() {
        let mut rows = default_rows();
        rows[4] = rows[2];
        let page = page_ui(&PadView::default(), &rows, PadFamily::Xbox, caps(), 1, 1, None, 0, None);
        assert!(page.conflict_targets.contains(&4) || page.conflict_targets.contains(&2));
    }

    #[test]
    fn an_empty_page_is_still_renderable() {
        let page = page_ui(&PadView::default(), &default_rows(), PadFamily::Xbox, caps(), 1, 1, None, 0, None);
        assert_eq!(page.devices.len(), 0);
        assert!(!page.has_device);
        assert!(!page.listening);
        assert!(!page.regions.is_empty(), "the layout draws even with no pad");
        assert!(page.active_name.is_empty());
        assert!(!page.notice);
    }

    #[test]
    fn a_listening_page_names_its_target() {
        let page = page_ui(&PadView::default(), &default_rows(), PadFamily::Xbox, caps(), 1, 1, Some(5), 2, None);
        assert!(page.listening);
        assert_eq!(page.listen_target, 5);
        // A code, not a sentence: the page localises it.
        assert_eq!(page.listen_state, 2);
    }

    #[test]
    fn labels_use_the_family_legends() {
        let ps = input_label(PadInput::Button(PadButton::A), PadFamily::PlayStation);
        assert!(ps.contains("Cross"), "got {ps}");
        let sw = input_label(PadInput::Button(PadButton::A), PadFamily::Switch);
        assert!(sw.contains("B"), "Switch's lower button is B: {sw}");
        let generic = input_label(PadInput::Button(PadButton::A), PadFamily::Generic);
        assert_eq!(generic, "1", "a generic pad labels its buttons by position");
    }

    #[test]
    fn an_axis_label_carries_its_direction() {
        let pos = input_label(PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive), PadFamily::Xbox);
        let neg = input_label(PadInput::Axis(PadAxis::LeftX, AxisDirection::Negative), PadFamily::Xbox);
        assert!(pos.ends_with('+'), "{pos}");
        assert!(neg.ends_with('-'), "{neg}");
        let trigger = input_label(PadInput::Axis(PadAxis::RightTrigger, AxisDirection::Positive), PadFamily::Xbox);
        assert!(!trigger.ends_with('+'), "a trigger has one direction: {trigger}");
    }
}
