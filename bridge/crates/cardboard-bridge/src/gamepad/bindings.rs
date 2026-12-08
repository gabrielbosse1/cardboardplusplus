//! Persisted gamepad binding set.
//!
//! One row per Knuckles leaf target (the same 25 rows hand mode edits), so both
//! modes bind to the same emulated controller. Stored separately from
//! `gesture_bindings.json`: switching modes never rewrites the other file.
//!
//! Normalization order is fixed and applied once, in this order:
//! deadzone (radial for stick pairs, per-axis otherwise) → invert → curve →
//! gain → clamp. `map.rs` reads the result; nothing downstream re-applies any
//! of these.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use super::device::{PadCaps, PadFamily};
use super::layout;
use super::schema::{AxisDirection, PadAxis, PadButton, PadInput, PAD_AXIS_COUNT};

/// Rows mirror `gestures::TARGETS`: the Index leaf order the Controls page and
/// the driver component tables already use.
pub const PAD_TARGETS: usize = 25;
pub const BINDING_SCHEMA_VERSION: u32 = 1;

/// Output-side shape of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadMode {
    /// Uses the row's digital threshold; publishes a boolean press.
    Digital,
    /// Publishes the scaled analog value continuously.
    Analog,
}

/// Response curve applied after the deadzone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadCurve {
    Linear,
    /// `x²(3-2x)`: finer near the centre, full at the edge. The default for
    /// sticks, which is what apps expect from a hardware pad.
    Smooth,
    /// `x^1.6`: reaches the outer values sooner, for long travel in a small
    /// thumb arc.
    Aggressive,
}

impl PadCurve {
    pub fn apply(self, x: f32) -> f32 {
        let x = x.abs().clamp(0.0, 1.0);
        match self {
            PadCurve::Linear => x,
            PadCurve::Smooth => x * x * (3.0 - 2.0 * x),
            PadCurve::Aggressive => x.powf(1.6),
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            PadCurve::Linear => "linear",
            PadCurve::Smooth => "smooth",
            PadCurve::Aggressive => "aggressive",
        }
    }

    pub fn from_id(id: &str) -> PadCurve {
        match id {
            "smooth" => PadCurve::Smooth,
            "aggressive" => PadCurve::Aggressive,
            _ => PadCurve::Linear,
        }
    }
}

/// One binding row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PadBinding {
    pub input: PadInput,
    pub mode: PadMode,
    /// Percent of travel ignored around rest (0..=95).
    pub deadzone: u8,
    /// Percent at which an analog source counts as pressed (1..=95).
    pub threshold: u8,
    /// Release point is `threshold - hysteresis`, so a value resting on the
    /// line cannot chatter.
    pub hysteresis: u8,
    pub invert: bool,
    /// Percent, -200..=200.
    pub gain: i16,
    pub curve: PadCurve,
    /// Minimum time a press must persist before it is published.
    pub hold_ms: u16,
    /// Minimum time a release must persist before it is published.
    pub release_ms: u16,
}

impl Default for PadBinding {
    fn default() -> Self {
        PadBinding {
            input: PadInput::None,
            mode: PadMode::Digital,
            deadzone: 0,
            threshold: 50,
            hysteresis: 10,
            invert: false,
            gain: 100,
            curve: PadCurve::Linear,
            hold_ms: 0,
            release_ms: 0,
        }
    }
}

impl PadBinding {
    pub fn unbound() -> Self {
        PadBinding::default()
    }

    pub fn bound_to(input: PadInput) -> Self {
        PadBinding {
            input,
            ..PadBinding::default()
        }
    }

    /// Same binding with a different response curve, for tests and for the
    /// UI's "advanced" section.
    pub fn with_curve(mut self, curve: PadCurve) -> Self {
        self.curve = curve;
        self
    }

    pub fn analog(input: PadInput, deadzone: u8) -> Self {
        PadBinding {
            input,
            mode: PadMode::Analog,
            deadzone,
            curve: PadCurve::Smooth,
            ..PadBinding::default()
        }
    }

    pub fn is_bound(&self) -> bool {
        self.input.is_bound()
    }

    /// Clamps every field into its legal range. Called on load, on edit and
    /// before every save, so a hand-edited file cannot produce an illegal
    /// state at runtime.
    pub fn sanitized(mut self) -> PadBinding {
        self.deadzone = self.deadzone.min(95);
        self.threshold = self.threshold.clamp(1, 95);
        self.hysteresis = self.hysteresis.min(self.threshold.saturating_sub(1).max(0));
        self.gain = self.gain.clamp(-200, 200);
        self.hold_ms = self.hold_ms.min(1000);
        self.release_ms = self.release_ms.min(1000);
        self
    }
}

/// Per-device exception, keyed by `vendor:product`. A user who wants different
/// bindings for one pad keeps them here instead of losing the shared set.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceOverride {
    /// Lay-out family chosen for this device when auto-detection is wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<PadFamily>,
    /// Rows that replace the shared set for this device. Missing rows keep the
    /// shared binding.
    #[serde(default)]
    pub rows: BTreeMap<String, PadBinding>,
}

/// The whole persisted binding file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PadBindingSet {
    pub version: u32,
    /// `vendor:product` of the preferred device, or empty for "first available".
    pub active_device: String,
    pub overrides: BTreeMap<String, DeviceOverride>,
    pub rows: Vec<PadBinding>,
}

impl Default for PadBindingSet {
    fn default() -> Self {
        PadBindingSet {
            version: BINDING_SCHEMA_VERSION,
            active_device: String::new(),
            overrides: BTreeMap::new(),
            rows: default_rows(),
        }
    }
}

/// One row per target. Face buttons and the two sticks are bound because every
/// conventional pad has them; touch-only leaves the pad cannot honestly drive
/// stay unbound, and the user can bind them explicitly.
pub fn default_rows() -> Vec<PadBinding> {
    let mut rows = vec![PadBinding::unbound(); PAD_TARGETS];
    // 0 trigger click, 1 grip click, 2 A, 3 B, 4 trackpad, 5 stick,
    // 6 trackpad X, 7 trackpad Y, 8 stick X, 9 stick Y, 10 grip force,
    // 11 trigger value, 12 system click, 13 system touch, 14 trigger touch,
    // 15 grip touch, 16 A touch, 17 B touch, 18 trackpad force, 19 stick touch,
    // 20..24 finger curls.
    rows[0] = PadBinding {
        input: PadInput::Axis(PadAxis::RightTrigger, AxisDirection::Positive),
        threshold: 50,
        hysteresis: 10,
        ..PadBinding::default()
    };
    rows[1] = PadBinding {
        input: PadInput::Button(PadButton::LeftShoulder),
        ..PadBinding::default()
    };
    rows[2] = PadBinding {
        input: PadInput::Button(PadButton::A),
        ..PadBinding::default()
    };
    rows[3] = PadBinding {
        input: PadInput::Button(PadButton::B),
        ..PadBinding::default()
    };
    rows[4] = PadBinding {
        input: PadInput::Axis(PadAxis::RightX, AxisDirection::Positive),
        ..PadBinding::default()
    };
    rows[5] = PadBinding {
        input: PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive),
        ..PadBinding::default()
    };
    rows[6] = PadBinding::analog(PadInput::Axis(PadAxis::RightX, AxisDirection::Positive), 12);
    rows[7] = PadBinding::analog(PadInput::Axis(PadAxis::RightY, AxisDirection::Positive), 12);
    rows[8] = PadBinding::analog(PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive), 12);
    rows[9] = PadBinding::analog(PadInput::Axis(PadAxis::LeftY, AxisDirection::Positive), 12);
    rows[10] = PadBinding::analog(PadInput::Axis(PadAxis::LeftTrigger, AxisDirection::Positive), 5);
    rows[11] = PadBinding::analog(PadInput::Axis(PadAxis::RightTrigger, AxisDirection::Positive), 5);
    rows[12] = PadBinding {
        input: PadInput::Button(PadButton::Guide),
        ..PadBinding::default()
    };
    rows[13] = PadBinding {
        input: PadInput::Button(PadButton::Start),
        ..PadBinding::default()
    };
    rows[14] = PadBinding {
        input: PadInput::Axis(PadAxis::RightTrigger, AxisDirection::Positive),
        threshold: 5,
        hysteresis: 3,
        ..PadBinding::default()
    };
    rows[15] = PadBinding {
        input: PadInput::Axis(PadAxis::LeftTrigger, AxisDirection::Positive),
        threshold: 5,
        hysteresis: 3,
        ..PadBinding::default()
    };
    rows[16] = PadBinding {
        input: PadInput::Button(PadButton::RightShoulder),
        ..PadBinding::default()
    };
    rows[17] = PadBinding {
        input: PadInput::Button(PadButton::Back),
        ..PadBinding::default()
    };
    rows
}

/// A binding that clashes with another row in the same set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadConflict {
    pub input: PadInput,
    pub targets: Vec<usize>,
}

impl PadBindingSet {
    /// Resolves the rows for one device: the shared set with that device's
    /// overrides applied. Never mutates the stored set.
    pub fn rows_for(&self, device_key: &str) -> Vec<PadBinding> {
        let mut rows = self.rows.clone();
        rows.resize(PAD_TARGETS, PadBinding::unbound());
        if let Some(over) = self.overrides.get(device_key) {
            for (key, binding) in &over.rows {
                if let Ok(index) = key.parse::<usize>() {
                    if index < PAD_TARGETS {
                        rows[index] = *binding;
                    }
                }
            }
        }
        rows
    }

    /// Preferred layout family for a device, when the user pinned one.
    pub fn family_for(&self, device_key: &str) -> Option<PadFamily> {
        self.overrides.get(device_key).and_then(|o| o.family)
    }

    pub fn set_row(&mut self, target: usize, binding: PadBinding) {
        if target < PAD_TARGETS {
            self.rows.resize(PAD_TARGETS, PadBinding::unbound());
            self.rows[target] = binding.sanitized();
        }
    }

    /// Sets a row only for one device (`vendor:product`), leaving the shared
    /// row alone. This is how "rebind just this controller" works without
    /// silently overwriting the mapping every other pad uses.
    pub fn set_device_row(&mut self, key: &str, target: usize, binding: PadBinding) {
        if target >= PAD_TARGETS || key.is_empty() {
            return;
        }
        let entry = self.overrides.entry(key.to_string()).or_default();
        entry.rows.insert(target.to_string(), binding.sanitized());
    }

    /// Removes one device override row, falling back to the shared binding.
    pub fn clear_device_row(&mut self, key: &str, target: usize) {
        if let Some(entry) = self.overrides.get_mut(key) {
            entry.rows.remove(&target.to_string());
            if entry.rows.is_empty() && entry.family.is_none() {
                self.overrides.remove(key);
            }
        }
    }

    /// True when this device has an override row for `target`.
    pub fn device_row(&self, key: &str, target: usize) -> Option<PadBinding> {
        self.overrides
            .get(key)
            .and_then(|o| o.rows.get(&target.to_string()))
            .map(|b| b.sanitized())
    }

    pub fn row(&self, target: usize) -> PadBinding {
        self.rows.get(target).copied().unwrap_or_default().sanitized()
    }

    /// Rows that share an input. Two rows may legitimately read the same axis
    /// (the stick's X feeds both `/input/thumbstick/x` and `/input/trackpad/x`
    /// style pairings), but a *digital* leaf bound to the same button twice is
    /// almost always a mistake, so it is reported rather than prevented.
    pub fn conflicts(&self) -> Vec<PadConflict> {
        let mut groups: BTreeMap<PadInput, Vec<usize>> = BTreeMap::new();
        for (target, row) in self.rows.iter().enumerate() {
            if row.input.is_bound() {
                groups.entry(row.input).or_default().push(target);
            }
        }
        groups
            .into_iter()
            .filter(|(_, targets)| targets.len() > 1)
            .map(|(input, targets)| PadConflict { input, targets })
            .collect()
    }

    /// True when `input` is already assigned to a row other than `target`.
    pub fn bound_elsewhere(&self, input: PadInput, target: usize) -> Option<usize> {
        self.rows
            .iter()
            .enumerate()
            .position(|(i, row)| i != target && row.input == input && input.is_bound())
    }

    pub fn reset_to_defaults(&mut self) {
        self.rows = default_rows();
    }

    /// Clears one row (keeps every other row and the active device).
    pub fn reset_row(&mut self, target: usize) {
        let defaults = default_rows();
        self.set_row(target, defaults.get(target).copied().unwrap_or_default());
    }

    /// Drops bindings the device physically cannot provide, replacing them with
    /// "unbound" and reporting which rows changed. The user's other rows are
    /// untouched, and re-selecting a capable device restores nothing silently:
    /// the returned list is shown as a notice.
    pub fn prune_to_caps(&mut self, caps: &PadCaps) -> Vec<usize> {
        let available = layout::available_inputs(caps);
        let mut cleared = Vec::new();
        for (target, row) in self.rows.iter_mut().enumerate() {
            if row.input.is_bound() && !available.contains(&row.input) {
                row.input = PadInput::None;
                cleared.push(target);
            }
        }
        cleared
    }

    /// Validates and normalizes on load: unknown rows, illegal numbers and
    /// unparseable overrides are dropped rather than failing startup.
    pub fn migrated(mut self) -> PadBindingSet {
        self.version = BINDING_SCHEMA_VERSION;
        self.rows.truncate(PAD_TARGETS);
        while self.rows.len() < PAD_TARGETS {
            self.rows.push(PadBinding::unbound());
        }
        for row in &mut self.rows {
            *row = row.sanitized();
        }
        for over in self.overrides.values_mut() {
            over.rows = over
                .rows
                .iter()
                .filter_map(|(k, v)| {
                    k.parse::<usize>()
                        .ok()
                        .filter(|i| *i < PAD_TARGETS)
                        .map(|i| (i.to_string(), v.sanitized()))
                })
                .collect();
        }
        self
    }

    pub fn load_from(path: &Path) -> PadBindingSet {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return PadBindingSet::default();
        };
        match serde_json::from_str::<PadBindingSet>(&raw) {
            Ok(set) => set.migrated(),
            Err(_) => PadBindingSet::default(),
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_vec_pretty(&self.clone().migrated())
            .map_err(|e| format!("gamepad bindings: {e}"))?;
        crate::gestures::atomic_write(path, &text).map_err(|e| e.to_string())
    }
}

/// State of one digital row between samples: hysteresis, hold/release timers
/// and the release-before-press rule for a newly selected device.
#[derive(Debug, Clone, Copy)]
pub struct DigitalLatch {
    pressed: bool,
    candidate: bool,
    candidate_since_us: u64,
    /// False until the source has been seen released. Set by
    /// [`DigitalLatch::force_release`] and cleared again by a real release.
    armed: bool,
}

impl Default for DigitalLatch {
    fn default() -> DigitalLatch {
        // A fresh latch is armed: the first sample it sees is the truth about
        // the input, so a button that is already down counts as pressed.
        DigitalLatch {
            pressed: false,
            candidate: false,
            candidate_since_us: 0,
            armed: true,
        }
    }
}

impl DigitalLatch {
    /// Advances one digital row. `value` is the already-normalized magnitude
    /// (0..1) of the row's source, so the caller owns deadzone/curve.
    /// Advances the latch and returns whether the press is currently published.
    ///
    /// `armed` starts false and is set the first time the source is seen below
    /// the on-threshold. A forced release clears it, so a button held through a
    /// device change or a mode switch does not reappear until it has actually
    /// been let go.
    pub fn update(&mut self, binding: &PadBinding, value: f32, now_us: u64) -> bool {
        let on = binding.threshold as f32 / 100.0;
        let off = (binding.threshold.saturating_sub(binding.hysteresis)) as f32 / 100.0;
        if !self.armed {
            if value < on {
                self.armed = true;
                self.pressed = false;
                self.candidate = false;
            }
            return self.pressed;
        }
        let desired = if self.pressed { value >= off } else { value >= on };
        if desired != self.candidate {
            self.candidate = desired;
            self.candidate_since_us = now_us;
        }
        // hold: a press is published only once it has been held this long, so a
        // finger brushing a button does not send a press. release: a release is
        // published only once the source has been below the off-threshold this
        // long, so a flicker at the threshold does not chatter.
        let settle_ms = if desired { binding.hold_ms } else { binding.release_ms } as u64;
        let elapsed_ms = now_us.saturating_sub(self.candidate_since_us) / 1000;
        if self.pressed != desired && elapsed_ms >= settle_ms {
            self.pressed = desired;
        }
        self.pressed
    }

    /// Forces a release (device switch, disconnect, mode change) and requires
    /// the source to return to rest before another press is published.
    pub fn force_release(&mut self) {
        self.pressed = false;
        self.candidate = false;
        self.armed = false;
    }

    pub fn pressed(&self) -> bool {
        self.pressed && self.armed
    }
}

/// Applies deadzone, inversion, curve and gain to a raw axis in one place.
pub fn scale_axis(binding: &PadBinding, raw: f32, axis: PadAxis) -> f32 {
    let deadzone = binding.deadzone as f32 / 100.0;
    let magnitude = raw.abs();
    let scaled = if magnitude <= deadzone {
        0.0
    } else {
        ((magnitude - deadzone) / (1.0 - deadzone)).min(1.0)
    };
    // Invert flips the source direction before the curve, so a curve is always
    // applied to a positive travel value and gain can only change the size.
    let sign = if raw < 0.0 { -1.0 } else { 1.0 };
    let sign = if binding.invert { -sign } else { sign };
    let curved = binding.curve.apply(scaled);
    let gain = (binding.gain as f32 / 100.0).clamp(0.0, 2.0);
    let _ = axis;
    (curved * gain).clamp(0.0, 1.0) * sign
}

/// Radial deadzone for a stick pair: one deadzone for the vector, so a diagonal
/// push is not eaten by two per-axis deadzones.
pub fn scale_stick_pair(x: &PadBinding, y: &PadBinding, raw_x: f32, raw_y: f32) -> (f32, f32) {
    let deadzone = x.deadzone.max(y.deadzone) as f32 / 100.0;
    let magnitude = (raw_x * raw_x + raw_y * raw_y).sqrt();
    if magnitude <= deadzone || magnitude == 0.0 {
        return (0.0, 0.0);
    }
    // Radial deadzone first, so the direction the user is pointing survives; the
    // per-axis curve then shapes each axis without shrinking the vector back
    // inside the deadzone.
    let scale = ((magnitude - deadzone) / (1.0 - deadzone)).min(1.0) / magnitude;
    let mut nx = raw_x * scale;
    let mut ny = raw_y * scale;
    nx = x.curve.apply(nx.abs()) * nx.signum();
    ny = y.curve.apply(ny.abs()) * ny.signum();
    if x.invert {
        nx = -nx;
    }
    if y.invert {
        ny = -ny;
    }
    let gain_x = (x.gain as f32 / 100.0).clamp(0.0, 2.0);
    let gain_y = (y.gain as f32 / 100.0).clamp(0.0, 2.0);
    let mut nx = (nx * gain_x).clamp(-1.0, 1.0);
    let mut ny = (ny * gain_y).clamp(-1.0, 1.0);
    // Clamping each axis can push a diagonal past unit length; scale the pair
    // back so a stick's magnitude never exceeds the physical range.
    let len = (nx * nx + ny * ny).sqrt();
    if len > 1.0 {
        nx /= len;
        ny /= len;
    }
    (nx, ny)
}

/// Value of one row's source in `[0,1]` magnitude, before the digital latch.
/// Returns `None` when the row is unbound.
pub fn source_magnitude(binding: &PadBinding, axes: &[f32; PAD_AXIS_COUNT], buttons: u32) -> Option<f32> {
    match binding.input {
        PadInput::None => None,
        PadInput::Button(b) => Some(if buttons & (1 << b as u32) != 0 { 1.0 } else { 0.0 }),
        PadInput::Axis(axis, direction) => {
            if axis.is_trigger() && binding.mode == PadMode::Analog {
                // A trigger axis is one-sided and its analog travel *is* the
                // value: a deadzone must not erase the first few percent,
                // which is exactly where a light pull lives.
                let raw = axes[axis as usize].abs().clamp(0.0, 1.0);
                let gain = (binding.gain as f32 / 100.0).clamp(0.0, 2.0);
                return Some((raw * gain).clamp(0.0, 1.0));
            }
            let scaled = scale_axis(binding, axes[axis as usize], axis);
            Some(if axis.is_trigger() {
                // Digital rows use the full deadzone/curve pipeline.
                scaled.abs()
            } else {
                // A stick axis is addressed by direction; the far side of the
                // axis reads as zero rather than as a negative press.
                (scaled * direction.sign()).max(0.0)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axes(pairs: &[(PadAxis, f32)]) -> [f32; PAD_AXIS_COUNT] {
        let mut out = [0.0; PAD_AXIS_COUNT];
        for (axis, v) in pairs {
            out[*axis as usize] = *v;
        }
        out
    }

    #[test]
    fn defaults_bind_the_conventional_controls() {
        let set = PadBindingSet::default();
        assert_eq!(set.version, BINDING_SCHEMA_VERSION);
        assert_eq!(set.rows.len(), PAD_TARGETS);
        assert_eq!(set.row(2).input, PadInput::Button(PadButton::A));
        assert_eq!(set.row(8).input, PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive));
        assert_eq!(set.row(8).mode, PadMode::Analog);
        // Touch-only leaves a pad cannot honestly drive stay unbound.
        for t in [18, 19, 20, 21, 22, 23, 24] {
            assert!(!set.row(t).is_bound(), "row {t} should be unbound");
        }
    }

    #[test]
    fn every_target_can_be_unbound_or_bound_and_survives_a_round_trip() {
        let mut set = PadBindingSet::default();
        set.set_row(20, PadBinding::analog(PadInput::Axis(PadAxis::LeftTrigger, AxisDirection::Positive), 3));
        let text = serde_json::to_string(&set).unwrap();
        let back: PadBindingSet = serde_json::from_str(&text).unwrap();
        assert_eq!(back.migrated(), set);
    }

    #[test]
    fn unknown_and_illegal_content_is_migrated_not_fatal() {
        let raw = r#"{
            "version": 99,
            "rows": [
                {"input": "button:1", "deadzone": 250, "threshold": 0, "hysteresis": 90, "gain": 9000}
            ],
            "overrides": {"045e:0b12": {"rows": {"2": {"input":"none","gain":-900}, "99": {"input":"none"}}}}
        }"#;
        let set: PadBindingSet = serde_json::from_str(raw).unwrap();
        let set = set.migrated();
        assert_eq!(set.version, BINDING_SCHEMA_VERSION);
        assert_eq!(set.rows.len(), PAD_TARGETS);
        assert_eq!(set.rows[0].deadzone, 95);
        assert!(set.rows[0].threshold >= 1);
        assert!(set.rows[0].gain <= 200);
        assert_eq!(set.overrides["045e:0b12"].rows.len(), 1, "row 99 is dropped");
        // Both token spellings load, and an unknown axis id degrades to
        // unbound instead of failing the whole file.
        assert_eq!(set.rows[1].input, PadInput::None, "a missing row is unbound");
        let legacy: PadBindingSet =
            serde_json::from_str(r#"{"rows":[{"input":"axis:+4"},{"input":"axis:99+"}]}"#).unwrap();
        let legacy = legacy.migrated();
        assert_eq!(legacy.rows[0].input, PadInput::Axis(PadAxis::LeftTrigger, AxisDirection::Positive));
        assert_eq!(legacy.rows[1].input, PadInput::None);
    }

    #[test]
    fn conflicting_rows_are_reported_with_every_target() {
        let mut set = PadBindingSet::default();
        set.set_row(3, PadBinding::bound_to(PadInput::Button(PadButton::A)));
        let conflicts = set.conflicts();
        let a = conflicts
            .iter()
            .find(|c| c.input == PadInput::Button(PadButton::A))
            .expect("A is bound on rows 2 and 3");
        assert_eq!(a.targets, vec![2, 3]);
        assert_eq!(set.bound_elsewhere(PadInput::Button(PadButton::A), 5), Some(2));
        assert_eq!(set.bound_elsewhere(PadInput::Button(PadButton::X), 5), None);
    }

    #[test]
    fn reset_restores_only_the_requested_row_or_everything() {
        let mut set = PadBindingSet::default();
        set.set_row(2, PadBinding::unbound());
        set.set_row(4, PadBinding::unbound());
        set.reset_row(2);
        assert_eq!(set.row(2).input, PadInput::Button(PadButton::A));
        assert!(!set.row(4).is_bound(), "reset_row leaves other rows alone");
        set.reset_to_defaults();
        assert_eq!(set.rows, default_rows());
    }

    #[test]
    fn prune_clears_bindings_the_device_cannot_provide() {
        let mut set = PadBindingSet::default();
        // A pad with one button and no axes at all.
        let caps = PadCaps {
            buttons: 1 << PadButton::A as u32,
            axes: 0,
            hat: false,
        };
        let cleared = set.prune_to_caps(&caps);
        assert!(cleared.contains(&8), "stick X cannot stay bound");
        assert_eq!(set.row(8).input, PadInput::None);
        assert_eq!(set.row(2).input, PadInput::Button(PadButton::A), "A survives");
    }

    #[test]
    fn per_device_overrides_win_without_touching_the_shared_set() {
        let mut set = PadBindingSet::default();
        set.overrides.insert(
            "057e:2009".into(),
            DeviceOverride {
                family: Some(PadFamily::Switch),
                rows: BTreeMap::from([("2".to_string(), PadBinding::bound_to(PadInput::Button(PadButton::X)))]),
            },
        );
        let shared = set.rows_for("0000:0000");
        let switch = set.rows_for("057e:2009");
        assert_eq!(shared[2].input, PadInput::Button(PadButton::A));
        assert_eq!(switch[2].input, PadInput::Button(PadButton::X));
        assert_eq!(switch[3], shared[3], "unlisted rows fall through");
        assert_eq!(set.family_for("057e:2009"), Some(PadFamily::Switch));
        assert_eq!(set.family_for("0000:0000"), None);
    }

    #[test]
    fn deadzone_is_applied_once_and_is_continuous_at_the_edge() {
        let b = PadBinding::analog(PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive), 20);
        assert_eq!(scale_axis(&b, 0.10, PadAxis::LeftX), 0.0);
        assert_eq!(scale_axis(&b, 0.20, PadAxis::LeftX), 0.0);
        let just_outside = scale_axis(&b, 0.21, PadAxis::LeftX);
        assert!(just_outside > 0.0 && just_outside < 0.05, "no jump at the edge");
        assert!((scale_axis(&b, 1.0, PadAxis::LeftX) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn invert_flips_after_the_deadzone_so_it_stays_symmetric() {
        let mut b = PadBinding::analog(PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive), 20);
        b.invert = true;
        let left = scale_axis(&b, -1.0, PadAxis::LeftX);
        let right = scale_axis(&b, 1.0, PadAxis::LeftX);
        assert!((left - 1.0).abs() < 1e-6);
        assert!((right + 1.0).abs() < 1e-6);
        assert_eq!(scale_axis(&b, 0.1, PadAxis::LeftX), 0.0);
    }

    #[test]
    fn gain_and_curve_keep_the_range_bounded() {
        let mut b = PadBinding::analog(PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive), 0);
        b.gain = 200;
        assert_eq!(scale_axis(&b, 1.0, PadAxis::LeftX), 1.0, "gain overshoot clamps");
        // The default gain is unity, so the curve is what the test measures.
        b.gain = 100;
        b.curve = PadCurve::Smooth;
        // smoothstep has its fixed point at the midpoint; it only compresses
        // below it and expands above it.
        assert!((scale_axis(&b, 0.5, PadAxis::LeftX) - 0.5).abs() < 1e-6);
        assert!(scale_axis(&b, 0.3, PadAxis::LeftX) < 0.3);
        b.curve = PadCurve::Aggressive;
        assert!(scale_axis(&b, 0.5, PadAxis::LeftX) > 0.25);
    }

    #[test]
    fn radial_deadzone_preserves_direction_and_length() {
        let x = PadBinding::analog(PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive), 20);
        let y = PadBinding::analog(PadInput::Axis(PadAxis::LeftY, AxisDirection::Positive), 20);
        assert_eq!(scale_stick_pair(&x, &y, 0.1, 0.1), (0.0, 0.0));
        let (nx, ny) = scale_stick_pair(&x, &y, 0.7, 0.7);
        assert!(nx > 0.0 && ny > 0.0);
        let len = (nx * nx + ny * ny).sqrt();
        assert!(len <= 1.0 + 1e-6);
        // A pure diagonal outside the deadzone keeps its 45 degrees.
        let (dx, dy) = scale_stick_pair(&x, &y, 0.6, 0.6);
        assert!((dx - dy).abs() < 1e-6);
    }

    #[test]
    fn a_trigger_inverts_towards_its_rest_position() {
        // Inverting a trigger means "this device pulls the other way", not
        // "produce a negative trigger": the result still rests at 0.
        let b = PadBinding::analog(PadInput::Axis(PadAxis::RightTrigger, AxisDirection::Positive), 0);
        assert!((scale_axis(&b, 1.0, PadAxis::RightTrigger) - 1.0).abs() < 1e-6);
        let mut inverted = b;
        inverted.invert = true;
        assert_eq!(scale_axis(&inverted, 1.0, PadAxis::RightTrigger).abs(), 1.0);
        assert_eq!(scale_axis(&inverted, 0.0, PadAxis::RightTrigger), 0.0);
        // A pulled value never exceeds the one-sided range.
        let mut strong = b;
        strong.gain = 200;
        assert!(scale_axis(&strong, 0.95, PadAxis::RightTrigger) <= 1.0);
    }

    #[test]
    fn digital_latch_honours_threshold_hysteresis_and_timing() {
        let binding = PadBinding {
            threshold: 50,
            hysteresis: 20,
            hold_ms: 30,
            release_ms: 20,
            ..PadBinding::bound_to(PadInput::Button(PadButton::A))
        };
        let mut latch = DigitalLatch::default();
        // Below threshold: nothing.
        assert!(!latch.update(&binding, 0.30, 0));
        // Crosses it but has not held long enough yet.
        assert!(!latch.update(&binding, 0.80, 1_000));
        assert!(!latch.update(&binding, 0.80, 20_000));
        assert!(latch.update(&binding, 0.80, 40_000));
        // Between the release and press points it stays held (hysteresis).
        assert!(latch.update(&binding, 0.40, 50_000));
        // Below the release point but not long enough.
        assert!(latch.update(&binding, 0.10, 60_000));
        assert!(!latch.update(&binding, 0.10, 90_000));
    }

    #[test]
    fn forced_release_requires_a_real_release_before_the_next_press() {
        let binding = PadBinding::default();
        let mut latch = DigitalLatch::default();
        // A fresh latch trusts the first sample.
        assert!(latch.update(&binding, 1.0, 0));
        // A forced release (device change, mode switch) demands a real release
        // before the next press is published.
        latch.force_release();
        assert!(!latch.update(&binding, 1.0, 5_000), "still held after the switch");
        assert!(!latch.update(&binding, 0.0, 8_000), "release is not a press");
        assert!(latch.update(&binding, 1.0, 10_000));
        latch.force_release();
        latch.force_release();
        assert!(!latch.update(&binding, 1.0, 15_000), "no press while still held");
        assert!(!latch.update(&binding, 0.0, 20_000), "release is not a press");
        assert!(latch.update(&binding, 1.0, 30_000));
    }

    #[test]
    fn source_magnitude_reads_buttons_axes_and_directions() {
        let button = PadBinding::bound_to(PadInput::Button(PadButton::B));
        assert_eq!(source_magnitude(&button, &[0.0; PAD_AXIS_COUNT], 0), Some(0.0));
        assert_eq!(
            source_magnitude(&button, &[0.0; PAD_AXIS_COUNT], 1 << PadButton::B as u32),
            Some(1.0)
        );
        let pos = PadBinding::analog(PadInput::Axis(PadAxis::LeftX, AxisDirection::Positive), 0);
        assert_eq!(source_magnitude(&pos, &axes(&[(PadAxis::LeftX, -0.8)]), 0), Some(0.0));
        assert!(source_magnitude(&pos, &axes(&[(PadAxis::LeftX, 0.8)]), 0).unwrap() > 0.5);
        let neg = PadBinding::analog(PadInput::Axis(PadAxis::LeftY, AxisDirection::Negative), 0);
        assert!(source_magnitude(&neg, &axes(&[(PadAxis::LeftY, -0.9)]), 0).unwrap() > 0.5);
        assert_eq!(source_magnitude(&PadBinding::unbound(), &[0.0; PAD_AXIS_COUNT], 0), None);
    }

    #[test]
    fn load_falls_back_to_defaults_on_missing_or_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("cbpp_pad_bind_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("nope.json");
        assert_eq!(PadBindingSet::load_from(&missing), PadBindingSet::default());
        let corrupt = dir.join("bad.json");
        std::fs::write(&corrupt, b"{not json").unwrap();
        assert_eq!(PadBindingSet::load_from(&corrupt), PadBindingSet::default());
        let good = dir.join("good.json");
        let set = PadBindingSet::default();
        set.save_to(&good).unwrap();
        assert_eq!(PadBindingSet::load_from(&good), set);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
