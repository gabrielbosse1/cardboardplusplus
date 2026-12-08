//! Windows pad source: XInput 1.4.
//!
//! `xinput1_4.dll` ships with Windows 8 and later, so the bridge links against
//! the import library and tolerates a missing DLL at load time (the runtime
//! then reports "no XInput", which the UI shows instead of failing startup).
//!
//! XInput exposes four fixed slots, no hot-plug notification and no identity
//! beyond the slot's capability flags, so a slot is a device and a "reconnect"
//! is a slot that went from `ERROR_DEVICE_NOT_CONNECTED` to connected. True
//! hardware identity (vendor/product) is not available through XInput; pads
//! that need it are still fully usable, they just show as "Xbox controller" on
//! their slot.

#![cfg(target_os = "windows")]

use std::sync::OnceLock;

use super::device::{PadCaps, PadConnection, PadFamily};
use super::input::XInputAssembler;
use super::schema::PadSource;
use super::xinput_map::RawXInput;

/// `XINPUT_STATE`: `dwPacketNumber` then the packed gamepad words.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct XInputState {
    packet_number: u32,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

/// `XINPUT_CAPABILITIES` (only the fields the bridge uses are declared; the
/// struct is passed whole, so the size must match the real 20-byte layout).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct XInputCapabilities {
    type_flags: u8,
    sub_type: u8,
    flags: u16,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
    vibration_left: u16,
    vibration_right: u16,
}

#[link(name = "xinput")]
extern "system" {
    fn XInputGetState(user_index: u32, state: *mut XInputState) -> u32;
    fn XInputGetCapabilities(user_index: u32, flags: u32, caps: *mut XInputCapabilities) -> u32;
}

const ERROR_SUCCESS: u32 = 0;
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;
/// `XINPUT_FLAG_GAMEPAD`: ask for gamepads only, not wheels or arcade sticks
/// (they are still accepted when they report gamepad buttons).
const XINPUT_FLAG_GAMEPAD: u32 = 0x0000_0001;
const SLOTS: u32 = 4;

/// True when the platform can talk to XInput at all.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        // A capabilities query is the cheapest way to prove the DLL resolved
        // and a slot answered; both a missing DLL (link error at load, caught
        // by the loader) and a machine with no pads land in the same branch.
        let mut caps = XInputCapabilities::default();
        let rc = unsafe { XInputGetCapabilities(0, XINPUT_FLAG_GAMEPAD, &mut caps) };
        rc == ERROR_SUCCESS || rc == ERROR_DEVICE_NOT_CONNECTED
    })
}

/// One connected slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XInputSlot {
    pub slot: u32,
    pub caps: PadCaps,
}

impl XInputSlot {
    pub fn device_id(&self) -> u32 {
        // Slot + 1 so a device id is never 0 (0 means "no device").
        self.slot + 1
    }

    pub fn name(&self) -> String {
        format!("Xbox controller (slot {})", self.slot + 1)
    }

    pub fn family(&self) -> PadFamily {
        PadFamily::Xbox
    }

    pub fn connection(&self) -> PadConnection {
        // XInput does not report the transport; a wired pad and a BT pad look
        // identical, so the honest answer is "unknown".
        PadConnection::Unknown
    }
}

/// XInput's `wButtons` bits are a fixed, documented layout, so capabilities are
/// the conventional set plus whatever the pad claims.
fn caps_from(bits: u16) -> PadCaps {
    use super::xinput_map::bit;
    let mut buttons = 0u32;
    for (mask, button) in super::xinput_map::button_for() {
        if bits & mask != 0 {
            buttons |= 1 << button as u32;
        }
    }
    // Always claim the four face buttons and the D-pad: a pad that answers
    // XInput has them even when the capability bitmap is conservative.
    for button in [
        super::schema::PadButton::A,
        super::schema::PadButton::B,
        super::schema::PadButton::X,
        super::schema::PadButton::Y,
        super::schema::PadButton::DpadUp,
        super::schema::PadButton::DpadDown,
        super::schema::PadButton::DpadLeft,
        super::schema::PadButton::DpadRight,
        super::schema::PadButton::Start,
        super::schema::PadButton::Back,
    ] {
        buttons |= 1 << button as u32;
    }
    let _ = bit::A;
    super::schema::PadCaps {
        buttons,
        axes: super::device::PadCaps::conventional_axes(),
        hat: false,
    }
    .sanitized()
}

/// Polls every slot. Returns the slots that answered this tick.
pub fn poll_slots() -> Vec<XInputSlot> {
    let mut out = Vec::new();
    for slot in 0..SLOTS {
        let mut caps = XInputCapabilities::default();
        if unsafe { XInputGetCapabilities(slot, XINPUT_FLAG_GAMEPAD, &mut caps) } != ERROR_SUCCESS {
            continue;
        }
        out.push(XInputSlot {
            slot,
            caps: caps_from(caps.buttons).sanitized(),
        });
    }
    out
}

/// Reads one slot's state.
pub fn read_state(slot: u32) -> Option<RawXInput> {
    let mut state = XInputState::default();
    if unsafe { XInputGetState(slot, &mut state) } != ERROR_SUCCESS {
        return None;
    }
    Some(RawXInput {
        buttons: state.buttons,
        left_trigger: state.left_trigger,
        right_trigger: state.right_trigger,
        thumb_lx: state.thumb_lx,
        thumb_ly: state.thumb_ly,
        thumb_rx: state.thumb_rx,
        thumb_ry: state.thumb_ry,
    })
}

/// Polling source that keeps one assembler per slot.
#[derive(Default)]
pub struct XInputSource {
    assemblers: [Option<XInputAssembler>; 4],
}

impl XInputSource {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads every slot and returns the states that changed. A slot that stops
    /// answering is reported through [`XInputSource::departed`].
    pub fn poll(&mut self, timestamp_us: u64) -> Vec<super::schema::PadState> {
        let mut out = Vec::new();
        for slot in 0..SLOTS {
            match read_state(slot) {
                Some(raw) => {
                    let assembler = self.assemblers[slot as usize].get_or_insert_with(XInputAssembler::new);
                    if let Some(state) = assembler.push(raw, slot + 1, timestamp_us) {
                        out.push(state);
                    }
                }
                None => {
                    self.assemblers[slot as usize] = None;
                }
            }
        }
        out
    }

    /// Slots that were present last poll and are gone now, as device ids.
    pub fn departed(&self, present: &[u32]) -> Vec<u32> {
        let mut gone = Vec::new();
        for slot in 0..SLOTS {
            let id = slot + 1;
            if present.contains(&id) {
                continue;
            }
            if self.assemblers[slot as usize].is_some() {
                gone.push(id);
            }
        }
        gone
    }
}

/// Convenience for the runtime: `(device_id, name, family, connection, caps)`.
pub fn describe(slot: &XInputSlot) -> (u32, String, PadFamily, PadConnection, PadCaps) {
    (
        slot.device_id(),
        slot.name(),
        slot.family(),
        slot.connection(),
        slot.caps,
    )
}

/// The source name a pad from this backend reports.
pub const SOURCE: PadSource = PadSource::Pc;

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::xinput_map::bit;
    use super::super::schema::PadButton;

    #[test]
    fn capabilities_always_include_the_conventional_face_and_dpad() {
        let caps = caps_from(0);
        for button in [PadButton::A, PadButton::B, PadButton::X, PadButton::Y, PadButton::DpadUp] {
            assert!(caps.has_button(button), "{button:?}");
        }
        assert!(caps.has_axis(super::super::schema::PadAxis::LeftTrigger));
    }

    #[test]
    fn capability_extras_are_kept() {
        let caps = caps_from(bit::LEFT_SHOULDER | bit::RIGHT_THUMB);
        assert!(caps.has_button(PadButton::LeftShoulder));
        assert!(caps.has_button(PadButton::RightStick));
    }

    #[test]
    fn slot_ids_are_never_zero() {
        for slot in 0..4 {
            let s = XInputSlot { slot, caps: PadCaps::default() };
            assert_ne!(s.device_id(), 0);
            assert!(s.name().contains(&(slot + 1).to_string()));
            assert_eq!(s.family(), PadFamily::Xbox);
            assert_eq!(s.connection(), PadConnection::Unknown);
        }
    }

    #[test]
    fn the_slot_struct_is_the_documented_size() {
        assert_eq!(std::mem::size_of::<XInputState>(), 16);
        assert_eq!(std::mem::size_of::<XInputCapabilities>(), 20);
    }

    #[test]
    fn describe_returns_every_field_the_runtime_needs() {
        let slot = XInputSlot { slot: 1, caps: PadCaps::default() };
        let (id, name, family, connection, caps) = describe(&slot);
        assert_eq!(id, 2);
        assert!(name.contains("slot 2"));
        assert_eq!(family, PadFamily::Xbox);
        assert_eq!(connection, PadConnection::Unknown);
        assert!(caps.has_button(PadButton::A));
    }
}
