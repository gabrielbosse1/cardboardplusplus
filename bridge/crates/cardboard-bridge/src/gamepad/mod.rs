//! Physical gamepad support: the second input source for the emulated
//! controller.
//!
//! The layers are deliberately separate, and every module below the OS boundary
//! is pure so it can be tested without hardware:
//!
//! - [`schema`] normalised state every source produces;
//! - [`device`] identity, capabilities and family/legend resolution;
//! - [`layout`] the drawn controls, derived from capabilities;
//! - [`bindings`] the persisted binding set and its scaling rules;
//! - [`map`] pad state → the existing 0x14 `ControllerInput` snapshot;
//! - [`listen`] the "listen for input" state machine;
//! - [`device_registry`] which pad is active, across PC and phone;
//! - [`evdev_map`], [`xinput_map`], [`android_wire`] platform translation;
//! - [`linux`], [`windows`] the thin OS handles;
//! - [`input`] decoding `InputEvent`s and coalescing them into `PadState`;
//! - [`runtime`] the thread that polls the OS and publishes to the driver.

pub mod android_wire;
pub mod bindings;
pub mod device;
pub mod device_registry;
pub mod evdev_map;
pub mod input;
pub mod layout;
pub mod listen;
pub mod linux;
pub mod map;
#[cfg(test)]
mod parity;
pub mod runtime;
pub mod schema;
pub mod ui_model;
pub mod windows;
pub mod xinput_map;

pub use bindings::{PadBinding, PadBindingSet, PAD_TARGETS};
pub use device::{PadCaps, PadConnection, PadFamily, PadIdentity};
pub use device_registry::DeviceRegistry;
pub use listen::{ListenSession, ListenStatus};
pub use map::{output_for, PadHand, PadMapper};
pub use schema::{PadAxis, PadButton, PadInput, PadSource, PadState};

/// A phone pad with no new frame for this long is treated as gone. Longer than
/// a few dropped datagrams, shorter than the phone link timeout, so a pad
/// unplugged from the phone releases its buttons before the phone itself does.
pub const LISTEN_STALE_US: u64 = 1_500_000;

/// Localized name of the driver leaf a target publishes. Kept here rather than
/// in the UI so the row model and the diagnostics table agree.
pub fn gestures_target_label(target: usize) -> &'static str {
    const LABELS: [&str; 25] = [
        "Trigger click",
        "Grip click",
        "A / click",
        "B / click",
        "Trackpad centre",
        "Stick centre",
        "Trackpad X",
        "Trackpad Y",
        "Stick X",
        "Stick Y",
        "Grip force",
        "Trigger value",
        "System click",
        "System touch",
        "Trigger touch",
        "Grip touch",
        "A / touch",
        "B / touch",
        "Trackpad force",
        "Stick touch",
        "Thumb curl",
        "Index curl",
        "Middle curl",
        "Ring curl",
        "Pinky curl",
    ];
    LABELS.get(target).copied().unwrap_or("")
}

/// Stable code for a listen session's state, so the wording lives in the
/// translation file (the bridge has no access to `I18n`). `0` means no session.
pub fn listen_state_code(status: &listen::ListenStatus) -> i32 {
    match status {
        listen::ListenStatus::Waiting => 1,
        listen::ListenStatus::Candidate { .. } => 2,
        listen::ListenStatus::AlreadyBound { .. } => 3,
        listen::ListenStatus::Ambiguous { .. } => 4,
        listen::ListenStatus::TimedOut { .. } => 5,
        listen::ListenStatus::DeviceLost { .. } => 6,
        listen::ListenStatus::Assigned { .. } => 7,
    }
}

/// Label for the driver-side mode. Kept next to the module so the bridge and
/// the driver setting use one spelling.
pub const MODE_HAND: &str = "hand_tracking";
pub const MODE_GAMEPAD: &str = "gamepad";

/// The driver stores the mode as an enum string; the UI and Rust keep using an
/// integer so Slint does not need string comparisons in hot paths.
pub fn mode_to_index(mode: &str) -> i32 {
    if mode == MODE_GAMEPAD {
        1
    } else {
        0
    }
}

pub fn index_to_mode(index: i32) -> &'static str {
    if index == 1 {
        MODE_GAMEPAD
    } else {
        MODE_HAND
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_strings_round_trip() {
        assert_eq!(mode_to_index(MODE_GAMEPAD), 1);
        assert_eq!(mode_to_index(MODE_HAND), 0);
        assert_eq!(mode_to_index("anything else"), 0);
        assert_eq!(index_to_mode(1), MODE_GAMEPAD);
        assert_eq!(index_to_mode(0), MODE_HAND);
    }
}
