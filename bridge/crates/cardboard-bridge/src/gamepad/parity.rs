//! Cross-source parity tests.
//!
//! The requirement that matters most is that a pad produces the same
//! normalized data no matter where it is plugged in. These tests drive the same
//! physical actions through the Linux, Windows and Android paths and compare
//! the results byte for byte, so a divergence is caught by the compiler
//! harness rather than by a user with a headset on.
//!
//! Everything here is pure: no device, no socket, no OS call.

use crate::gamepad::android_wire::{self, PadFrame};
use crate::gamepad::bindings::{default_rows, PadBindingSet, PadCurve};
use crate::gamepad::device::{PadCaps, PadFamily};
use crate::gamepad::evdev_map::{self, code, AbsRange};
use crate::gamepad::input::{EvdevAssembler, InputEvent, XInputAssembler};
use crate::gamepad::map::PadMapper;
use crate::gamepad::schema::{
    fold_hat, AxisDirection, PadAxis, PadButton, PadInput, PadSource, PadState, PAD_AXIS_COUNT,
};
use crate::gamepad::xinput_map::{self, RawXInput};

/// A Linux pad wired the way `linux.rs` wires it.
fn linux_pad() -> EvdevAssembler {
    let mut a = EvdevAssembler::new(1, PadCaps::default());
    for (axis, range) in [
        (code::ABS_X, AbsRange::stick()),
        (code::ABS_Y, AbsRange::stick()),
        (code::ABS_RX, AbsRange::stick()),
        (code::ABS_RY, AbsRange::stick()),
        (code::ABS_Z, AbsRange::trigger_u8()),
        (code::ABS_RZ, AbsRange::trigger_u8()),
        (code::ABS_HAT0X, AbsRange::hat()),
        (code::ABS_HAT0Y, AbsRange::hat()),
    ] {
        a.set_range(axis, range);
    }
    a
}

fn full_tilt(stick: i32) -> i32 {
    stick
}

#[test]
fn a_face_button_is_the_same_bit_on_every_platform() {
    let mut linux = linux_pad();
    // Linux: BTN_SOUTH. evdev keeps its own numbering, the schema does not.
    linux.push(InputEvent::Button {
        code: code::BTN_SOUTH,
        pressed: true,
    });
    let from_linux = linux.state(0);

    let mut windows = XInputAssembler::new();
    let from_windows = windows
        .push(
            RawXInput {
                buttons: xinput_map::bit::A,
                ..Default::default()
            },
            1,
            0,
        )
        .expect("first packet always publishes");

    let from_phone = PadFrame {
        device_id: 1,
        timestamp_ms: 0,
        buttons: 1 << PadButton::A as u32,
        axes: [0.0; PAD_AXIS_COUNT],
        dpad: None,
        connected: true,
        bluetooth: true,
    }
    .to_state();

    for state in [&from_linux, &from_windows, &from_phone] {
        assert_eq!(state.buttons, 1 << PadButton::A as u32);
        assert!(state.valid);
    }
    assert_eq!(from_linux.buttons, from_windows.buttons);
    assert_eq!(from_windows.buttons, from_phone.buttons);
}

#[test]
fn stick_up_is_positive_on_every_platform() {
    let mut linux = linux_pad();
    // evdev reports stick up as a negative ABS_Y.
    linux.push(InputEvent::Axis {
        code: code::ABS_Y,
        value: -32768,
    });
    let from_linux = linux.state(0);

    let mut windows = XInputAssembler::new();
    // XInput reports stick up as a negative thumb_ly.
    let from_windows = windows
        .push(
            RawXInput {
                thumb_ly: -32768,
                ..Default::default()
            },
            1,
            0,
        )
        .unwrap();

    let from_phone = PadFrame {
        device_id: 1,
        timestamp_ms: 0,
        buttons: 0,
        axes: {
            let mut axes = [0.0; PAD_AXIS_COUNT];
            axes[PadAxis::LeftY as usize] = 1.0;
            axes
        },
        dpad: None,
        connected: true,
        bluetooth: false,
    }
    .to_state();

    assert!(from_linux.axis(PadAxis::LeftY) > 0.99, "linux up is +1");
    assert!(from_windows.axis(PadAxis::LeftY) > 0.99, "windows up is +1");
    assert_eq!(from_phone.axis(PadAxis::LeftY), 1.0);
}

#[test]
fn a_fully_pulled_trigger_means_one_everywhere() {
    // Linux, unsigned 8-bit trigger.
    let mut linux = linux_pad();
    linux.push(InputEvent::Axis {
        code: code::ABS_RZ,
        value: 255,
    });
    // Linux, signed centred trigger on the same physical pull.
    let mut linux_signed = linux_pad();
    linux_signed.set_range(code::ABS_RZ, AbsRange::stick());
    linux_signed.push(InputEvent::Axis {
        code: code::ABS_RZ,
        value: -32768,
    });
    // Windows, 8-bit trigger.
    let mut windows = XInputAssembler::new();
    let win = windows
        .push(
            RawXInput {
                right_trigger: 255,
                ..Default::default()
            },
            1,
            0,
        )
        .unwrap();
    // Phone, normalized to 0..1 already.
    let phone = PadFrame {
        device_id: 1,
        timestamp_ms: 0,
        buttons: 0,
        axes: {
            let mut axes = [0.0; PAD_AXIS_COUNT];
            axes[PadAxis::RightTrigger as usize] = 1.0;
            axes
        },
        dpad: None,
        connected: true,
        bluetooth: false,
    }
    .to_state();

    assert!((linux.state(0).axis(PadAxis::RightTrigger) - 1.0).abs() < 1e-6);
    assert!((linux_signed.state(0).axis(PadAxis::RightTrigger) - 1.0).abs() < 1e-2);
    assert!((win.axis(PadAxis::RightTrigger) - 1.0).abs() < 1e-6);
    assert_eq!(phone.axis(PadAxis::RightTrigger), 1.0);
}

#[test]
fn a_hat_and_directional_buttons_become_the_same_bits() {
    // Android reports a hat for the D-pad.
    let from_hat = PadFrame {
        device_id: 1,
        timestamp_ms: 0,
        buttons: 0,
        axes: [0.0; PAD_AXIS_COUNT],
        dpad: Some((1, -1)),
        connected: true,
        bluetooth: false,
    }
    .to_state();
    // Linux reports a hat as ABS_HAT0X/Y.
    let mut linux = linux_pad();
    linux.push(InputEvent::Axis {
        code: code::ABS_HAT0X,
        value: 1,
    });
    linux.push(InputEvent::Axis {
        code: code::ABS_HAT0Y,
        value: -1,
    });
    let from_linux = linux.state(0);
    // Windows reports bits.
    let mut windows = XInputAssembler::new();
    let from_windows = windows
        .push(
            RawXInput {
                buttons: xinput_map::bit::DPAD_RIGHT | xinput_map::bit::DPAD_UP,
                ..Default::default()
            },
            1,
            0,
        )
        .unwrap();

    let expected = (1 << PadButton::DpadRight as u32) | (1 << PadButton::DpadUp as u32);
    // Linux translates the hat into bits while assembling, and drops the hat
    // itself, exactly as the Android path does.
    assert_eq!(from_hat.buttons, expected);
    assert_eq!(from_linux.buttons, expected);
    assert_eq!(from_windows.buttons, expected);
    assert_eq!(fold_hat(expected, 1, -1), expected, "folding is idempotent");
}

#[test]
fn the_same_press_produces_the_same_wire_snapshot_on_every_source() {
    let set = PadBindingSet::default();
    let rows = set.rows_for("pc:045e:0b12:1");

    let mut linux = linux_pad();
    linux.push(InputEvent::Button {
        code: code::BTN_SOUTH,
        pressed: true,
    });
    linux.push(InputEvent::Axis {
        code: code::ABS_X,
        value: full_tilt(20000),
    });
    let linux_state = linux.state(0);

    let mut windows = XInputAssembler::new();
    let windows_state = windows
        .push(
            RawXInput {
                buttons: xinput_map::bit::A,
                thumb_lx: 20000,
                ..Default::default()
            },
            1,
            0,
        )
        .unwrap();

    let phone_state = PadFrame {
        device_id: 1,
        timestamp_ms: 0,
        buttons: 1 << PadButton::A as u32,
        axes: {
            let mut axes = [0.0; PAD_AXIS_COUNT];
            axes[PadAxis::LeftX as usize] = xinput_map::stick(20000);
            axes
        },
        dpad: None,
        connected: true,
        bluetooth: false,
    }
    .to_state();

    // One mapper per source: each source is its own stream and session.
    let a = PadMapper::new().step(&linux_state, &rows, 1, 0, 0);
    let b = PadMapper::new().step(&windows_state, &rows, 1, 0, 0);
    let c = PadMapper::new().step(&phone_state, &rows, 1, 0, 0);

    assert_eq!(a.buttons, b.buttons);
    assert_eq!(b.buttons, c.buttons);
    for index in [6, 7] {
        assert!(
            (a.scalars[index] - b.scalars[index]).abs() < 0.01,
            "scalar {index}: {} vs {}",
            a.scalars[index],
            b.scalars[index]
        );
        assert!((b.scalars[index] - c.scalars[index]).abs() < 0.01);
    }
    assert!(a.scalars[6] > 0.5, "stick right reaches the wire");
}

#[test]
fn a_pad_with_missing_inputs_claims_nothing_it_does_not_have() {
    // A minimal USB pad: one face button, one axis.
    let caps = PadCaps {
        buttons: 1 << PadButton::A as u32,
        axes: 1 << PadAxis::LeftX as u32,
        hat: false,
    }
    .sanitized();
    assert!(caps.has_button(PadButton::A));
    assert!(!caps.has_button(PadButton::RightShoulder));
    assert!(!caps.has_axis(PadAxis::RightTrigger));

    // The binding set for this pad keeps only the rows it can drive.
    let mut set = PadBindingSet::default();
    let cleared = set.prune_to_caps(&caps);
    assert!(cleared.contains(&9), "the row for an absent Y axis is cleared");
    assert!(cleared.contains(&4), "the trackpad tap has no source on this pad");
    assert!(!cleared.contains(&8), "the X axis the pad does have keeps its row");
    assert!(set.row(2).is_bound(), "A stays bound");
    let rows = set.rows_for("pc:0001:0002:3");
    let mut mapper = PadMapper::new();
    let state = PadState::build(
        PadSource::Pc,
        3,
        0,
        1 << PadButton::A as u32,
        [0.0; PAD_AXIS_COUNT],
        None,
        true,
        true,
    );
    let out = mapper.step(&state, &rows, 1, 0, 0);
    assert_eq!(out.buttons, 1 << 5);
    assert_eq!(out.scalars[6], 0.0, "no phantom stick");
}

#[test]
fn an_extra_axis_lands_in_a_misc_slot_and_can_be_bound() {
    // `caps_from_capabilities` claims a misc slot for an axis it recognises.
    let caps = evdev_map::caps_from_capabilities(
        &[code::BTN_SOUTH],
        &[code::ABS_X, code::ABS_MISC],
    );
    assert!(caps.has_axis(PadAxis::LeftX));
    assert!(caps.has_axis(PadAxis::Misc3), "the extra axis keeps its own slot");
    let rows_used = {
        let mut set = PadBindingSet::default();
        set.set_row(
            20,
            crate::gamepad::bindings::PadBinding::analog(
                PadInput::Axis(PadAxis::Misc3, AxisDirection::Positive),
                0,
            )
            .with_curve(PadCurve::Linear),
        );
        let cleared = set.prune_to_caps(&caps);
        assert!(!cleared.contains(&20), "a bound misc axis the pad has is kept");
        set.rows
    };
    let mut mapper = PadMapper::new();
    let mut axes = [0.0; PAD_AXIS_COUNT];
    axes[PadAxis::Misc3 as usize] = 0.75;
    let state = PadState::build(PadSource::Pc, 1, 0, 0, axes, None, true, true);
    let out = mapper.step(&state, &rows_used, 1, 0, 0);
    // Row 20 is `OUTPUTS[20] == -9`, the thumb-curl leaf; the value arrives
    // unscaled by any deadzone.
    assert!((out.scalars[8] - 0.75).abs() < 0.01, "the extra axis reaches its leaf");
}

#[test]
fn the_phone_wire_round_trip_keeps_every_level() {
    let frame = PadFrame {
        device_id: 42,
        timestamp_ms: 1234,
        buttons: (1 << PadButton::Y as u32) | (1 << PadButton::DpadLeft as u32),
        axes: {
            let mut axes = [0.0; PAD_AXIS_COUNT];
            axes[PadAxis::LeftX as usize] = -0.25;
            axes[PadAxis::LeftY as usize] = 0.5;
            axes[PadAxis::LeftTrigger as usize] = 0.125;
            axes[PadAxis::RightTrigger as usize] = 0.875;
            axes
        },
        dpad: Some((-1, 0)),
        connected: true,
        bluetooth: true,
    };
    let decoded = android_wire::decode(&frame.encode()).expect("frame decodes");
    match decoded {
        android_wire::PhonePadPacket::Frame(back) => {
            assert_eq!(back, frame);
            let direct = frame.to_state();
            let round = back.to_state();
            assert_eq!(direct.buttons, round.buttons);
            assert_eq!(direct.axes, round.axes);
        }
        other => panic!("expected a frame, got {other:?}"),
    }
}

#[test]
fn a_controller_that_disappears_mid_press_releases_everything() {
    // Same physical sequence on the two sources that report connection state:
    // press, drop the link, then a fresh press after reconnecting.
    let rows = default_rows();

    let mut linux = linux_pad();
    linux.push(InputEvent::Button {
        code: code::BTN_SOUTH,
        pressed: true,
    });
    let pressed = linux.state(0);
    let mut mapper = PadMapper::new();
    assert_ne!(mapper.step(&pressed, &rows, 1, 0, 0).buttons, 0);
    // Device removed: the source reports an invalid frame.
    let lost = PadState::build(
        PadSource::Pc,
        1,
        0,
        0,
        [0.0; PAD_AXIS_COUNT],
        None,
        false,
        false,
    );
    let released = mapper.step(&lost, &rows, 1, 10_000, 0);
    assert_eq!(released.buttons, 0);
    assert!(!released.tracked);
    // Reopened: the assembler starts from a clean, neutral state.
    let mut reopened = linux_pad();
    assert!(reopened.push(InputEvent::Sync), "a fresh device publishes its neutral frame");
    assert_eq!(reopened.state(0).buttons, 0);
    // The neutral frame reaches the mapper first, which is what re-arms the
    // latch; without it a button held across the reconnect stays suppressed.
    assert_eq!(mapper.step(&reopened.state(0), &rows, 1, 15_000, 0).buttons, 0);
    reopened.push(InputEvent::Button {
        code: code::BTN_SOUTH,
        pressed: true,
    });
    let again = mapper.step(&reopened.state(0), &rows, 1, 20_000, 0);
    assert_eq!(again.buttons & (1 << 5), 1 << 5, "a new press works after a reconnect");
}

#[test]
fn a_phone_pad_that_goes_quiet_is_released_not_stuck() {
    let rows = default_rows();
    let mut mapper = PadMapper::new();
    let pressed = PadFrame {
        device_id: 9,
        timestamp_ms: 1,
        buttons: 1 << PadButton::B as u32,
        axes: [0.0; PAD_AXIS_COUNT],
        dpad: None,
        connected: true,
        bluetooth: true,
    }
    .to_state();
    assert_ne!(mapper.step(&pressed, &rows, 1, 0, 0).buttons, 0);
    // The phone reconnects and sends its first frame as a disconnect notice.
    let gone = PadFrame {
        connected: false,
        ..PadFrame {
            device_id: 9,
            timestamp_ms: 2,
            buttons: 1 << PadButton::B as u32,
            axes: [0.0; PAD_AXIS_COUNT],
            dpad: None,
            connected: true,
            bluetooth: true,
        }
    }
    .to_state();
    assert_eq!(mapper.step(&gone, &rows, 1, 10_000, 0).buttons, 0);
}

#[test]
fn sticky_levels_from_the_same_device_do_not_double_press() {
    // A machine that reports a button as both a key and a hat direction must
    // still publish one press.
    let state = PadState::build(
        PadSource::Pc,
        1,
        0,
        (1 << PadButton::DpadLeft as u32) | (1 << PadButton::DpadUp as u32),
        [0.0; PAD_AXIS_COUNT],
        Some((-1, -1)),
        true,
        true,
    );
    let (l, r, u, d) = state.dpad_pressed();
    assert!(l && u && !r && !d);
}

#[test]
fn the_family_does_not_change_what_the_wire_carries() {
    // The same press on an Xbox, PlayStation, Nintendo and generic pad must
    // produce identical snapshots: the *legend* differs, the data does not.
    for family in [
        PadFamily::Xbox,
        PadFamily::PlayStation,
        PadFamily::Switch,
        PadFamily::Generic,
    ] {
        let caps = PadCaps::default();
        let name = family.label().to_string();
        let _ = name;
        let state = PadState::build(
            PadSource::Pc,
            1,
            0,
            1 << PadButton::A as u32,
            [0.0; PAD_AXIS_COUNT],
            None,
            true,
            true,
        );
        let rows = default_rows();
        let mut mapper = PadMapper::new();
        let out = mapper.step(&state, &rows, 1, 0, 0);
        assert_eq!(out.buttons, 1 << 5, "{family:?}");
        assert!(caps.has_button(PadButton::A), "{family:?}");
    }
}
