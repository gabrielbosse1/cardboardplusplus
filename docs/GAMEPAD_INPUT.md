# Unified physical gamepad input

Status: **implemented in the bridge, the driver, the UI sources and the Android
sources; pure-logic and static verification only, hardware pending**. Nothing
here was validated on a real Xbox, PlayStation, Switch or generic controller,
nothing was validated against a running SteamVR runtime or a physical phone, and
the `.slint` sources were never compiled (no Slint toolchain here). What is verified is listed in
[Verification](#10-verification) and what only hardware can prove is listed in
[Remaining work](#11-remaining-work-requiring-physical-controllers).

Behaviour contracts for the existing hand pipeline stay in
[INPUT_REDESIGN.md](INPUT_REDESIGN.md); the byte layout of the input snapshot is
in [PROTOCOL.md](../PROTOCOL.md). This document owns the gamepad mode.

---

## 1. What already exists (analysis)

Read before designing anything; every statement below is checked against code.

| Area | Where | What it does today |
|---|---|---|
| Emulated controller | `driver_cardboardplusplus/src/HandDriver.cpp`, `include/HandInputComponents.h` | Three permanent variants per hand (buttons / curl / full). Every variant reports a **Knuckles render model** and a `cardboardplusplus_controller` profile with `compatibility_mode_controller_type: "knuckles"`. Booleans and scalars are created from the fixed tables `kInputBooleanPaths[12]` and `kInputScalarPaths[13]`. |
| Controller snapshots | `include/ControllerInput.h`, `src/HmdDriver.cpp` (0x14 on UDP 42074) | Validates/caches 80-byte latest-value snapshots with session/sequence ordering, 350 ms expiry, neutralization on `tracked=false`. |
| Binding evaluation | `bridge/src/input_eval.rs` | Turns hand observations into a `ControllerInput`. Owns hysteresis, debounce, edge/rearm, analog deadzone/gain, the pinch-clutch joystick. |
| Binding persistence | `bridge/src/gestures.rs` | `gesture_bindings.json` schema v3, presets library (`input_presets.json`), undo, mirror, migration. |
| Controls UI | `ui/controls_page.slint` + `src/main.rs` callbacks | Knuckles image diagram, 25 rows per hand, gesture condition editor, capability toggles, presets. |
| Bridge UI state | `ui/state.slint` (`BridgeState`) | One global of `in-out` properties plus callbacks; Rust wires every callback in `src/main.rs`. |
| Settings | `driver/include/DriverSettings.h`, `src/DriverSettings.cpp` | Driver-owned schema (id/label EN+PT/type/bounds/apply mode/options), TCP 42075 protocol v2, atomic persistence. `input.capacitive_sensing`, `input.full_tracking`, `input.preset`. |
| Phone telemetry | `android/.../telemetry/TelemetrySender.java` → UDP 42071 → `bridge/src/net/telemetry.rs` | Tag-prefixed LE frames (0x10 gyro, 0x12 rotation, …). No controller input. |
| Android activity | `android/.../VrActivity.java` | Owns `TelemetrySender`, `CameraController`, `VideoManager`. No key/motion dispatch. |

There is **no** desktop gamepad polling and **no** controller input from the
phone. `ARCHITECTURE.md` §8 lists both as not implemented; the older
`docs/PROJECT_VISION.md` sketch proposed emulating *Meta Quest* controllers,
which is superseded here: the emulated device stays Knuckles.

### Why the emulated device stays Knuckles

`HandInputComponents.h` already exposes the full Index leaf set
(`/input/trigger/value/click`, `/input/grip/value/force`, `/input/a|b/click`,
`/input/thumbstick/x|y/click/touch`, `/input/trackpad/x|y/force/touch`,
five `/input/finger/*` scalars) under a knuckles compatibility profile, and
every app binding written for Index works against it. A gamepad-only device
would need its own profile, its own bindings and an app-by-app re-bind, which
is exactly what the request forbids. So: **one identity, one component set,
two producers** (camera gestures, physical pad).

---

## 2. Architecture

```
                    ┌──────────────────────────────────────────┐
 phone gamepad ──►  │ Android: GamepadSource (InputDevice)      │
 (BT / USB)         │  → AndroidGamepadMapper → PadState        │
                    │  → telemetry tag 0x16 (UDP 42071)         │
                    └──────────────────┬───────────────────────┘
                                       │
 PC gamepad ──►  Linux evdev / Windows XInput  ─┐
 (USB / BT)      scan device + profiles        │
                                               ▼
                           ┌─────────────────────────────────────┐
                           │ bridge: gamepad module              │
                           │  device   discovery, identity, caps │
                           │  layout   button/axis naming        │
                           │  normalize ranges → PadState        │
                           │  watch    Xbox/PS/Switch/generic    │
                           │  bindings PadBindingSet (persisted) │
                           │  map      PadState → ControllerInput│
                           │  ui_model Slint rows/tokens         │
                           └───────────────┬─────────────────────┘
                                           │ 0x14 UDP 42074 (existing codec)
                                           ▼
                           ┌─────────────────────────────────────┐
                           │ driver: HandDriver (Buttons variant)│
                           │  same Knuckles components, same     │
                           │  transition/rearm publication       │
                           └─────────────────────────────────────┘
```

Separation the request asks for:

| Layer | Module | Knows about |
|---|---|---|
| OS input | `gamepad/linux.rs`, `gamepad/windows.rs`, `TelemetrySender` (Java), `GamepadActivityReceiver` | device enumeration and raw samples only |
| Normalized schema | `gamepad/schema.rs` (`PadState`) | buttons/axes + enums, nothing OS-specific |
| Device model | `gamepad/device.rs` (`PadIdentity`, `PadCaps`, `PadSpec`) | identity and capabilities |
| Layout | `gamepad/layout.rs` | how a spec's inputs are named and drawn |
| Translation | `gamepad/map.rs` (+ `bindings.rs`) | Knuckles leaf semantics |
| UI | `gamepad/ui_model.rs` + `ui/gamepad_page.slint` | rows, tokens, strings |
| Driver | unchanged `HandInputComponents`/`ControllerInput` | the 0x14 snapshot |

The UI never sees an OS handle; the OS layer never sees a Knuckles path.

### Why these APIs

| Platform | Chosen | Rejected and why |
|---|---|---|
| Linux | **evdev** (`/dev/input/event*`), parsed with a small pure table | SDL2/GameController: a C dependency plus licence and packaging weight for a bridge that must keep its single-binary install; it also hides the raw report we need to show users. `/dev/joystick` (legacy JS API): absent on modern systems. `jstest`/`evtest` subprocesses: no stable parsing, no identity. |
| Windows | **XInput 1.4** (`xinput1_4.dll`, loaded at runtime) | Raw HID parse: works but re-implements every report format. DirectInput 8: still needs a mapping UI per device and has no modern Xbox support. XInput covers Xbox-compatible pads with a stable, documented layout; non-XInput pads stay on the Android path or appear as generic devices on Linux. |
| Android | **`InputDevice` / `KeyEvent` / `MotionEvent`** dispatch | SDL/`GameController` on Android needs a native port of the desktop stack; `InputManager.getInputDeviceIds()` + the framework’s own `AXIS_*`/`KEYCODE_*` normalization is already the platform contract and needs no permission beyond `VIBRATE`-free input. |

No new crate and no new Android dependency is introduced. The Linux backend
reads the kernel’s `input_event` structure with `std::fs::File` and
`std::io::Read`; the Windows backend declares `XInputGetState` through
`#[link(name = "xinput")]` (the DLL ships with Windows, and the function is
resolved at load time like the existing WASAPI calls).

**Device identification never trusts a name.** Capabilities come from the
evdev capability bitmaps (Linux), from the XInput layout (fixed),
from `InputDevice.getSources()`/`getMotionRanges()` (Android) and from
`PadSpec` overrides keyed by vendor/product **ids**. Names are display strings
only.

---

## 3. Unified normalized schema (`PadState`)

`bridge/crates/cardboard-bridge/src/gamepad/schema.rs`; mirrored on Android by
`gamepad/PadState.java` with the same enums and the same wire order.

```rust
pub enum PadButton {      // 0..=18, stable wire ids
    A, B, X, Y,             // face buttons, *logical* (layout decides the label)
    Back, Start, Guide,     // menu / view / share / system
    LeftStick, RightStick,  // stick clicks (L3/R3)
    LeftShoulder, RightShoulder,
    DpadUp, DpadDown, DpadLeft, DpadRight,
    Misc1, Misc2, Misc3, Misc4,
}
pub enum PadAxis { LeftX, LeftY, RightX, RightY, LeftTrigger, RightTrigger, Misc1..Misc4 }
pub struct PadState {
    pub device_id: u32,          // source-assigned, stable per connection
    pub timestamp_us: u64,       // source clock; the bridge measures age
    pub buttons: u32,            // bit per PadButton
    pub axes: [f32; 10],         // -1..1 sticks, 0..1 triggers, 0 if absent
    pub dpad: Option<(i8, i8)>,  // hat when the device reports one
    pub connected: bool,
    pub valid: bool,
}
```

Rules, all implemented in one place (`normalize`):

1. Sticks are `[-1, 1]` with **Y up** (evdev and XInput both report Y down, so
   the source inverts once and only once; the flag lives in the source's axis
   descriptor, never in the mapper).
2. Triggers are `[0, 1]`. Devices with a signed trigger axis
   (`ABS_Z ∈ [-32768, 32767]`, or Android `AXIS_BRAKE` on some pads) are
   converted with `(v + 1) / 2`; devices reporting `[0, 255]` or `[0, 1023]`
   are scaled by their declared maximum, not by an assumed one.
3. Range scaling uses the axis’s declared `absinfo.minimum/maximum`; a
   missing or degenerate range falls back to the profile default and is marked
   `assumed_range` so the UI can say so.
4. A separate D-pad hat (`ABS_HAT0X/Y`) and D-pad buttons both land on the same
   four `PadButton` ids, so bindings never depend on the physical
   representation.
5. `valid=false` (source saw a disconnect) forces `buttons=0`, `axes=0`
   before anything downstream sees it; this is the “no stuck buttons” rule at
   the top of the pipeline.
6. Button ids are logical: a Switch pad’s physical “B” (bottom) is
   `PadButton::B`, which the *layout* labels “B” for Xbox and “○” for
   PlayStation. Bindings always reference the logical id, so switching an Xbox
   pad for a PlayStation pad keeps the physical position meaning it had.

---

## 4. Device model and layout definitions

```rust
pub enum PadFamily { Xbox, PlayStation, Switch, Generic }
pub struct PadIdentity { pub id: u32, pub name: String, pub vendor: u16,
                         pub product: u16, pub connection: PadConnection }
pub enum PadConnection { Usb, Bluetooth, Wireless, Unknown, PhoneUsb, PhoneBluetooth }
pub struct PadCaps { pub buttons: u32, pub axes: u32, pub hat: bool }
pub struct PadSpec { pub family: PadFamily, pub caps: PadCaps, pub labels: PadLabels }
```

* `PadSpec` is resolved from `(family_hint, vendor, product, caps)`; the table
  lives in `gamepad/layout.rs` (`spec_for_vendor_product` and the family
  heuristics). Unknown hardware gets `PadFamily::Generic` with **exactly the
  capabilities it reported**, so the UI can never draw a button the device
  does not have.
* `PadLabels` maps logical face buttons to physical legends
  (`A/B/X/Y`, `✕/○/□/△`, `B/A/Y/X`).
* The visual layout is data: `layout::regions(family)` returns the
  normalized rectangle of every drawn control, used by the Slint component to
  place hotspot `TouchArea`s and by the tests to assert “no region for a
  capability the device lacks”.

---

## 5. Bindings and translation to Knuckles

### Mode switch (settings)

`Settings → Controls → Controller mode` is a **driver-owned setting**,
`input.controller_mode`, enum `hand_tracking` | `gamepad`, Hot, default
`hand_tracking`. Because it is a driver setting it travels the existing TCP
42075 path, is persisted in `driver_settings.json` next to the other input
settings, and needs no new protocol.

The *bindings* and the *active device* stay bridge-owned, exactly like
`gesture_bindings.json` is today:

| File | Contents |
|---|---|
| `driver_settings.json` (`input.controller_mode`) | which mode is active |
| `gesture_bindings.json` | hand-tracking bindings (unchanged) |
| `gamepad_bindings.json` (new) | gamepad binding set + active device id + per-device overrides |

Each store is loaded and saved independently, so switching modes never
rewrites the other mode’s file. Migrating an old build creates
`gamepad_bindings.json` with defaults on first open; nothing in
`gesture_bindings.json` moves.

### What the driver publishes in gamepad mode

`InputCapabilities` gains `gamepad: bool`. `SelectedHandDevice` then resolves
to the **Buttons** variant for both hands (it has every boolean and every
non-curl scalar and no skeleton, which is what a pad can actually fill). The
Full/Curl variants are released first through the existing
`ForEachHandVariantInPublishOrder` order, so no frame has two connected
variants of one hand. Hand data is ignored, not deleted: turning the mode back
restores the previous hand variant without touching its bindings.

### Default translation (`gamepad/map.rs`)

The mapper writes into the existing `ControllerInput` fields; no new wire
field, no new component.

| Physical | Knuckles leaf | Semantics |
|---|---|---|
| Left stick | `/input/thumbstick/x`, `/y` | analog, radial deadzone applied once |
| Left stick click | `/input/thumbstick/click` | boolean |
| Right stick | `/input/trackpad/x`, `/y` | analog (Index trackpad is the second two-axis input) |
| A / Cross | `/input/a/click` | boolean, press/release transitions only |
| B / Circle | `/input/b/click` | boolean |
| X / Square | `/input/trigger/click` | boolean derived from the trigger threshold |
| Y / Triangle | `/input/grip/click` → `/input/grip/touch` + `grip/value` | see below |
| Left trigger (LT/L2/ZL) | `/input/trigger/value` | `0..1`, threshold for `trigger/click` |
| Right trigger (RT/R2/ZR) | `/input/grip/value` and `/input/grip/force` | `0..1` |
| Left shoulder (LB/L1) | `/input/grip/touch` | boolean |
| Right shoulder (RB/R1) | `/input/a/touch` | boolean |
| Back / View | `/input/b/touch` | boolean |
| Start / Options | `/input/system/touch` | boolean |
| Guide / PS / Home | `/input/system/click` | boolean |
| D-pad | `/input/thumbstick/x|y` when no stick, otherwise `/input/trackpad` | digital-to-analog with the configured rate |
| Stick clicks | `/input/thumbstick/click` / `/input/trackpad/...` | boolean |

Finger curls are **not** synthesised from the pad by default: the buttons
variant publishes no `/input/finger/*` components (see
`HandInputComponents::Create`), and a fabricated curl would be a lie about
capacitive sensing. A user can map a trigger or stick to a curl scalar in the
binding UI if an app needs it; the value then goes through the same
`ControllerInput` scalar.

Every mapping above is a *default binding*, not a hard-coded rule: the user can
rebind any row.

### Binding model (`gamepad/bindings.rs`)

```rust
pub struct PadBinding {
    pub input: PadInput,          // None | Button(id) | Axis(id, dir)
    pub deadzone: u8,             // % 0..95, applied once
    pub threshold: u8,            // % for analog -> digital
    pub invert: bool,
    pub gain: i16,                // % -200..200
    pub curve: PadCurve,          // Linear | Smooth | Aggressive
    pub mode: PadMode,            // Digital | Analog
    pub hold_ms: u16,             // press must last this long
    pub release_ms: u16,          // release must last this long
}
pub struct PadBindingSet {
    pub version: u32,             // 1
    pub active_device: u32,       // 0 = first available
    pub overrides: BTreeMap<String /*vendor:product*/, DeviceOverride>,
    pub rows: [PadBinding; PAD_TARGETS],   // one per leaf + hand
}
```

Rules:

* Analog → digital conversion happens at `threshold` with
  `threshold − hysteresis` as the release point, so a stick resting near the
  line cannot chatter.
* `hold_ms`/`release_ms` are the pad equivalents of the evaluator’s debounce.
* **Deadzone is applied once**, inside `map`/`bindings`, never again in the
  driver (the driver only clamps).
* `invert` flips the sign after deadzone, so the deadzone stays symmetric.
* Conflicts are computed, not prevented: two rows bound to the same input are
  reported in `PadBindingSet::conflicts()` and shown in the UI.

### Listen for input

`gamepad::listen::ListenSession` is a pure state machine driven by the same
`PadState` stream:

1. Ignore idle drift: a candidate must leave the *noise floor* (2% of range
   for axes, any press for buttons) **and stay out of it for 120 ms**.
2. Ignore impossible simultaneous inputs: if two or more candidates cross the
   floor within 90 ms of each other, the session asks the user to repeat
   (status `Ambiguous`) instead of guessing.
3. Time out after 8 s with status `TimedOut`, so “listening” can never wedge.
4. A candidate bound to another row returns `AlreadyBound` with the conflicting
   target’s name, and only assigns after an explicit confirm.

Every state is visible in the UI, with EN/PT-BR strings.

---

## 6. Device selection and live values

* `gamepad/device.rs` keeps a registry keyed by `(source, device_id)`, where
  `source` is `Pc` or `Phone`. Both feed the same registry, so “the active
  controller” is one concept. `PadSource` (`pc` / `phone`) is displayed as the
  connection origin.
* When more than one pad is present the first one that reports input becomes
  active, and the device list exposes an explicit choice; the choice is
  persisted as `active_device` (vendor:product plus a slot index, not a raw
  handle that changes per connection).
* Disconnect: the registry marks the device `connected=false`, the mapper emits
  one `tracked=true`-style neutral snapshot (all zeros, `valid=true`) and then
  stops sending, so the driver sees every previously-held button released while
  the cache is still fresh. Reconnect produces a new `session` before any
  input, so the driver re-arms the release-before-press rule.
* Switching the active device **keeps the bindings**: bindings reference logical
  inputs and family labels, not raw codes. Per-device overrides exist for
  unusual hardware and are stored under `overrides[vendor:product]`; selecting a
  different device loads its override if one exists and otherwise leaves the
  user’s binding set untouched. Nothing is silently overwritten.

---

## 7. Phone parity

* Android `GamepadSource` (`android/.../gamepad/GamepadSource.java`) is owned by
  `VrActivity`: `dispatchKeyEvent` and `dispatchGenericMotionEvent` forward to
  it first and only fall through when the event is not a gamepad control, so
  volume and system keys are unaffected. No `InputManager` listener is used;
  a device is registered the first time it reports. `onDeviceRemoved` exists for
  the reconnect path but is not yet called from `VrActivity` (see §11).
* `AndroidGamepadMapper` (pure static methods) maps `KeyEvent` codes to schema
  bits and `MotionEvent` axes to schema axes, normalizing each axis from the
  `InputDevice.MotionRange` the event carries. Two conventions are folded here:
  Android's Y is down-positive (negated), and triggers rest at 0 (mapped to the
  schema's -1 rest, +1 full pull). `L2`/`R2` reported as digital buttons become
  an internal bit above the schema range, are converted to a full trigger value,
  and are stripped before encoding, so the wire mask and the analog trigger can
  never disagree.
* Transport: telemetry tag `0x16` on the existing UDP 42071 phone→bridge
  channel. Version 1 is a 64-byte frame (`GamepadWire`, mirroring
  `gamepad/android_wire.rs`): `tag u8, version u8, len u16, device_id u32,
  timestamp_ms u64, buttons u32, axes 10×f32, dpad_x i8, dpad_y i8, flags u8,
  reserved u8`. Version 2 is a 96-byte descriptor sent once per attach: vendor,
  product, button/axis caps, flags and a 72-byte UTF-8 name. Latest-value, no
  retransmission: a dropped frame is superseded 125 ms later.
* The bridge's `net/telemetry.rs` parses `0x16` into a `PadState` with
  `PadSource::Phone`; from there it takes the identical path as a PC pad.
* Latency: the phone sends at 8 Hz from its own handler thread, matching the
  bridge poll interval, and the bridge does not interpolate. A frame that
  arrives is published on the pad runtime's next 8 ms tick rather than waiting
  for the 100 ms keepalive, because the telemetry thread never sends.
  `timestamp_ms` is the phone clock and is compared only against other phone
  frames, never subtracted from the bridge clock (the same rule the 0x14 age
  field follows).

---

## 8. UI

`ui/gamepad_page.slint` is shown by `ControlsPage` when
`BridgeState.input-controller-mode == 1`. The hand-tracking body is wrapped in a
complementary `if` rather than deleted, so both modes keep their full UI and a
mode switch is a single property write.

* **Mode switch** at the top of Controls: `SegmentedTrack` with Hand / Gamepad,
  wired to `BridgeState.set-controller-mode(int)`. The handler writes the
  `input.controller_mode` driver setting, so the choice survives a restart and
  the driver applies it hot.
* **Banners**: disconnected (one push, as a flag), listen status, the "row was
  cleared" notice and the conflict summary, all as `InlineBanner` rather than
  modals.
* **Device and hand card**: `PadDeviceRow` per discovered pad (name, family,
  connection, source, live/active), plus the target-hand selector.
* **Tester card**: `ControllerView` iterates `BridgeState.pad-regions`, which the
  bridge builds from `PadCaps`. A pad without a right stick has no region to
  draw and none to hover, so the illustration cannot promise an input the
  hardware lacks. Each `PadControl` distinguishes bound (`bound-rows > 0`),
  live (`active`) and selected, and hovering raises `pad-hover` so the tooltip
  reads the same numbers back through `pad-region-for`.
* **Bindings card**: `PadBindingRow` per Knuckles target (the same 25 rows and
  labels as hand mode), with the physical input, live percentage
  (`round(value * 100)`), and inline Listen / Unbind. Conflicts raise a warning
  border on both rows involved and a banner above the table. Selecting a row
  expands an editor in place, on two lines: mode (analog/digital) and response
  curve on the first, deadzone / threshold / gain steppers and invert on the
  second. Every edit goes through `pad-row-options`, which reshapes the row and
  never rebinds it.
* **Listen** is a session banner inside the bindings card: waiting, candidate,
  already-bound (confirm to move), ambiguous, timed out, device lost. The bridge
  sends a state code, not a sentence, so the wording is translated in the page
  and never assembled from English text in Rust.
* Strings are in `ui/i18n.slint` (EN + PT-BR) as one property per key with both
  locales chosen in place, so a missing translation is a missing property and
  not a silent English fallback. Colours come from `ui/tokens.slint` only, so
  both themes work.

---

## 9. Driver changes

* `DriverSettings`: one new Hot enum, `input.controller_mode`. It is validated,
  persisted and broadcast like the others; no schema version bump is needed
  because unknown ids in older files simply keep their default.
* `InputCapabilities` gains `gamepad`; `SelectedHandDevice` maps it to
  `Buttons`; `ApplyHandInputPolicy` leaves the pad’s booleans/scalars untouched
  (the Full suppression only ever applied to the Full variant).
* `HmdDriver` publishes the flag from the settings snapshot it already reads
  per frame.
* `HandInputComponents`, `ControllerInput`, `CardboardWire.h` and the 0x14
  layout are **unchanged**. Existing bindings, the render model and the
  knuckles profile stay exactly as they are.

---

## 10. Verification

Run on this machine (Linux, no Rust crates.io, no Android SDK, no SteamVR):

| Suite | How | Result |
|---|---|---|
| Driver wire + controller-input | `g++ -std=c++17 -I driver_cardboardplusplus/include tests/test_wire_protocol.cpp && ./a.out` | pass (all existing checks, including the 0x14 golden fixture) |
| Driver settings + parity | `g++` per the CI block, `driver_settings_test.cpp`, `parity_test.cpp` | pass |
| Bridge gamepad logic | stand-alone harness crate that compiles the real `gamepad/*.rs` files against vendored `serde`/`serde_json` | pass, 153 tests |
| Bridge `0x16`/0x14 codec | same harness | pass |
| UI wiring | `tests/gamepad_ui.rs`, static checks over the `.slint` sources plus `main.rs` callback registration | pass, 11 tests |
| Android mapper | `GamepadWireTest` written but not run (no JDK/Android SDK here) | see §11 |

What could not run and why: the full bridge workspace (needs crates.io for
`slint`, `tiny_http`, `cpal`, …), which also means **no `.slint` file was ever
compiled** - the UI checks are static and only prove structure, not that the
Slint compiler accepts the page. The Android unit tests (no JDK/Android SDK in
this environment), the SteamVR runtime, and any physical controller also did not
run.

---

## 11. Remaining work requiring physical controllers

1. Confirm the evdev button/axis table against a real Xbox Series, DualSense
   and Switch Pro pad (vendor/product ids in `layout.rs` are from the kernel
   `hid-*.c` tables and are untested here).
2. Confirm `XInputGetState` semantics on Windows for a pad in Bluetooth mode.
3. Verify `VrActivity` dispatch on a phone with a BT pad, including the
   `InputDeviceListener` reconnect path.
4. Call `GamepadSource.onDeviceRemoved` from an `InputManager.InputDeviceListener`
   in `VrActivity`; today a pad unplugged mid-session stays registered until
   `stop()`.
5. Verify the 0x16 datagram rate does not starve the camera uplink on a phone
   that is simultaneously decoding video.
6. SteamVR: confirm the Buttons variant activates, that `a/click` and
   `trigger/value` reach an app binding under the knuckles compatibility
   profile, and that no input stays stuck after a pad disconnect.
7. Tune the default deadzones and hold times per family.
8. Confirm `MotionRange.isVirtual()` filtering against a real pad: on some
   devices it hides a legitimate axis, and the fix would be a per-family
   allowlist instead of the generic check.
