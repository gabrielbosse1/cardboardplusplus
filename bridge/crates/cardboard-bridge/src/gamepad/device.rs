//! Device identity, capabilities and the family/label model.
//!
//! Identity is display-only. Capabilities decide which controls exist, and the
//! only input that ever sets a capability is the source's own report (evdev
//! capability bitmaps, the XInput layout, Android `InputDevice` ranges). A name
//! string is never parsed to guess what buttons a pad has.

use serde::{Deserialize, Serialize};

use super::schema::{PadButton, PadSource, PAD_BUTTON_COUNT};

/// Visual/semantic family. It selects printed legends and the drawn layout, not
/// which inputs exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadFamily {
    Xbox,
    PlayStation,
    Switch,
    Generic,
}

impl PadFamily {
    pub fn label(self) -> &'static str {
        match self {
            PadFamily::Xbox => "Xbox",
            PadFamily::PlayStation => "PlayStation",
            PadFamily::Switch => "Switch",
            PadFamily::Generic => "Generic",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            PadFamily::Xbox => "xbox",
            PadFamily::PlayStation => "playstation",
            PadFamily::Switch => "switch",
            PadFamily::Generic => "generic",
        }
    }

    pub fn from_id(id: &str) -> PadFamily {
        match id {
            "xbox" => PadFamily::Xbox,
            "playstation" => PadFamily::PlayStation,
            "switch" => PadFamily::Switch,
            _ => PadFamily::Generic,
        }
    }

    /// Printed legends for the four face buttons in logical order A, B, X, Y.
    /// The logical position (bottom, right, left, top) is what matters; the
    /// legend is what the user's thumb reads.
    pub fn face_labels(self) -> [&'static str; 4] {
        match self {
            // Xbox: A bottom, B right, X left, Y top.
            PadFamily::Xbox => ["A", "B", "X", "Y"],
            // PlayStation: Cross bottom, Circle right, Square left, Triangle top.
            PadFamily::PlayStation => ["Cross", "Circle", "Square", "Triangle"],
            // Nintendo: B bottom, A right, Y left, X top.
            PadFamily::Switch => ["B", "A", "Y", "X"],
            PadFamily::Generic => ["1", "2", "3", "4"],
        }
    }

    /// Glyph shown inside the drawn face button (falls back to the first letter).
    pub fn face_glyphs(self) -> [&'static str; 4] {
        match self {
            PadFamily::Xbox => ["A", "B", "X", "Y"],
            PadFamily::PlayStation => ["✕", "○", "□", "△"],
            PadFamily::Switch => ["B", "A", "Y", "X"],
            PadFamily::Generic => ["1", "2", "3", "4"],
        }
    }
}

/// How the pad reaches the machine. Shown in the device list; never used to
/// change normalization (a BT pad reports the same ranges as its USB twin).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadConnection {
    Usb,
    Bluetooth,
    Wireless,
    Unknown,
    /// Reported by the phone, which distinguishes USB from Bluetooth itself.
    PhoneUsb,
    PhoneBluetooth,
}

impl PadConnection {
    pub fn label(self) -> &'static str {
        match self {
            PadConnection::Usb => "USB",
            PadConnection::Bluetooth => "Bluetooth",
            PadConnection::Wireless => "Wireless",
            PadConnection::Unknown => "Unknown",
            PadConnection::PhoneUsb => "USB",
            PadConnection::PhoneBluetooth => "Bluetooth",
        }
    }

    pub fn is_phone(self) -> bool {
        matches!(self, PadConnection::PhoneUsb | PadConnection::PhoneBluetooth)
    }
}

/// One connected pad as the registry knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadIdentity {
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub family: PadFamily,
    pub connection: PadConnection,
    pub source: PadSource,
}

impl PadIdentity {
    /// `vendor:product` key used by per-device binding overrides. Unknown ids
    /// use `0:0`, which the override store treats as "any device".
    pub fn key(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor, self.product)
    }

    /// Display line for the device list: name, family, connection origin.
    pub fn detail(&self) -> String {
        format!(
            "{} · {} · {}",
            self.family.label(),
            self.connection.label(),
            self.source.label()
        )
    }
}

/// Which inputs a device physically has. Every bit is a claim about hardware:
/// the UI draws exactly these and the binder refuses anything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadCaps {
    pub buttons: u32,
    pub axes: u32,
    /// True when the D-pad is reported as a hat/axis pair rather than buttons.
    pub hat: bool,
}

impl Default for PadCaps {
    fn default() -> Self {
        // A conventional pad: face buttons, shoulders, menu, both sticks with
        // clicks, D-pad, two triggers. Used only when a source reports nothing.
        PadCaps {
            buttons: PadCaps::conventional_buttons(),
            axes: PadCaps::conventional_axes(),
            hat: false,
        }
    }
}

impl PadCaps {
    pub const fn conventional_buttons() -> u32 {
        (1 << PadButton::A as u32)
            | (1 << PadButton::B as u32)
            | (1 << PadButton::X as u32)
            | (1 << PadButton::Y as u32)
            | (1 << PadButton::Back as u32)
            | (1 << PadButton::Start as u32)
            | (1 << PadButton::Guide as u32)
            | (1 << PadButton::LeftStick as u32)
            | (1 << PadButton::RightStick as u32)
            | (1 << PadButton::LeftShoulder as u32)
            | (1 << PadButton::RightShoulder as u32)
            | (1 << PadButton::DpadUp as u32)
            | (1 << PadButton::DpadDown as u32)
            | (1 << PadButton::DpadLeft as u32)
            | (1 << PadButton::DpadRight as u32)
    }

    pub const fn conventional_axes() -> u32 {
        (1 << super::schema::PadAxis::LeftX as u32)
            | (1 << super::schema::PadAxis::LeftY as u32)
            | (1 << super::schema::PadAxis::RightX as u32)
            | (1 << super::schema::PadAxis::RightY as u32)
            | (1 << super::schema::PadAxis::LeftTrigger as u32)
            | (1 << super::schema::PadAxis::RightTrigger as u32)
    }

    /// D-pad as four buttons or as a hat, never both.
    pub fn dpad_buttons() -> u32 {
        (1 << PadButton::DpadUp as u32)
            | (1 << PadButton::DpadDown as u32)
            | (1 << PadButton::DpadLeft as u32)
            | (1 << PadButton::DpadRight as u32)
    }

    pub fn has_button(&self, button: PadButton) -> bool {
        self.buttons & (1 << button as u32) != 0
    }

    pub fn has_axis(&self, axis: super::schema::PadAxis) -> bool {
        self.axes & (1 << axis as u32) != 0
    }

    /// Adds the D-pad bits implied by a hat report, so `has_button` answers for
    /// the four directions regardless of representation.
    pub fn with_hat(mut self, hat: bool) -> Self {
        self.hat = hat;
        if hat {
            self.buttons |= PadCaps::dpad_buttons();
        }
        self
    }

    pub fn button_count(&self) -> u32 {
        self.buttons
            .count_ones()
            .min(PAD_BUTTON_COUNT as u32)
    }

    /// Clamp a claimed capability set to what the schema can represent.
    pub fn sanitized(mut self) -> PadCaps {
        self.buttons &= (1u32 << PAD_BUTTON_COUNT) - 1;
        self.axes &= (1u32 << super::schema::PAD_AXIS_COUNT) - 1;
        if self.hat {
            self.buttons |= PadCaps::dpad_buttons();
        }
        self
    }
}

/// Family resolution from hardware ids and capability shape.
///
/// Ids come from the kernel HID tables (Linux) and from XInput/Android device
/// descriptors. Anything unrecognized is `Generic`, and a generic device still
/// gets family-appropriate legends when its capability shape is unambiguous
/// (two triggers + two sticks + a hat is the conventional layout).
pub fn resolve_family(vendor: u16, _product: u16, name: &str, caps: &PadCaps) -> PadFamily {
    match vendor {
        // Microsoft (Xbox 360 / One / Series, XInput and BT LE).
        0x045e => return PadFamily::Xbox,
        // Sony (DualShock 3/4, DualSense, DualSense Edge).
        0x054c => return PadFamily::PlayStation,
        // Nintendo (Switch Pro, Joy-Con pair, NSO pads).
        0x057e => return PadFamily::Switch,
        // 8BitDo and PowerA ship both Xbox-style and Switch-style pads; the
        // name is consulted only among these two ambiguity families.
        0x2dc8 | 0x0f0d => {
            let lower = name.to_ascii_lowercase();
            if lower.contains("switch") || lower.contains("pro") {
                return PadFamily::Switch;
            }
            return PadFamily::Xbox;
        }
        // Valve (Steam Controller, Steam Deck controller): conventional shape.
        0x28de => return PadFamily::Xbox,
        _ => {}
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("xbox") || lower.contains("xinput") {
        return PadFamily::Xbox;
    }
    if lower.contains("dualsense") || lower.contains("dualshock") || lower.contains("playstation") {
        return PadFamily::PlayStation;
    }
    if lower.contains("switch") || lower.contains("joy-con") || lower.contains("joycon") {
        return PadFamily::Switch;
    }
    // Capability shape: a conventional dual-stick pad is drawn as Xbox, which
    // is the universal default the request asks for.
    if caps.has_axis(super::schema::PadAxis::RightX)
        && caps.has_axis(super::schema::PadAxis::LeftTrigger)
        && caps.has_axis(super::schema::PadAxis::RightTrigger)
    {
        PadFamily::Xbox
    } else {
        PadFamily::Generic
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::schema::PadAxis;

    #[test]
    fn identity_by_vendor_id_not_name() {
        let caps = PadCaps::default();
        // A generic name with a Microsoft id is still Xbox.
        assert_eq!(resolve_family(0x045e, 0x0b12, "Wireless Controller", &caps), PadFamily::Xbox);
        assert_eq!(resolve_family(0x054c, 0x0ce6, "Wireless Controller", &caps), PadFamily::PlayStation);
        assert_eq!(resolve_family(0x057e, 0x2009, "Pro Controller", &caps), PadFamily::Switch);
    }

    #[test]
    fn unknown_vendor_falls_back_to_shape_then_generic() {
        let conventional = PadCaps::default();
        assert_eq!(resolve_family(0x1234, 0x0001, "USB Gamepad", &conventional), PadFamily::Xbox);
        let sparse = PadCaps {
            buttons: (1 << PadButton::A as u32) | (1 << PadButton::B as u32),
            axes: 1 << PadAxis::LeftX as u32,
            hat: false,
        };
        assert_eq!(resolve_family(0x1234, 0x0001, "USB Gamepad", &sparse), PadFamily::Generic);
    }

    #[test]
    fn ambiguous_vendors_only_use_the_name_between_two_families() {
        assert_eq!(resolve_family(0x2dc8, 0x0001, "8BitDo Pro 2", &PadCaps::default()), PadFamily::Switch);
        assert_eq!(resolve_family(0x2dc8, 0x0002, "8BitDo Ultimate", &PadCaps::default()), PadFamily::Xbox);
    }

    #[test]
    fn face_legends_follow_the_family() {
        assert_eq!(PadFamily::Xbox.face_glyphs(), ["A", "B", "X", "Y"]);
        assert_eq!(PadFamily::PlayStation.face_glyphs(), ["✕", "○", "□", "△"]);
        // Nintendo swaps the bottom and right legends, it does not move the
        // logical buttons.
        assert_eq!(PadFamily::Switch.face_glyphs(), ["B", "A", "Y", "X"]);
        assert_eq!(PadFamily::Generic.face_glyphs(), ["1", "2", "3", "4"]);
    }

    #[test]
    fn caps_are_authoritative_and_sanitized() {
        let caps = PadCaps {
            buttons: 0xffff_ffff,
            axes: 0xffff_ffff,
            hat: true,
        }
        .sanitized();
        assert_eq!(caps.buttons, (1u32 << PAD_BUTTON_COUNT) - 1);
        assert_eq!(caps.axes, (1u32 << crate::gamepad::schema::PAD_AXIS_COUNT) - 1);
        // A hat always implies the four direction bits.
        let hat_only = PadCaps {
            buttons: 0,
            axes: 0,
            hat: true,
        }
        .sanitized();
        assert!(hat_only.has_button(PadButton::DpadUp));
        assert!(hat_only.has_button(PadButton::DpadLeft));
        assert!(!hat_only.has_button(PadButton::A));
    }

    #[test]
    fn identity_key_is_zero_padded_vendor_product() {
        let id = PadIdentity {
            name: "Pad".into(),
            vendor: 0x045e,
            product: 0x0b12,
            family: PadFamily::Xbox,
            connection: PadConnection::Usb,
            source: PadSource::Pc,
        };
        assert_eq!(id.key(), "045e:0b12");
        assert!(id.detail().contains("Xbox"));
        assert!(id.detail().contains("PC"));
    }
}
