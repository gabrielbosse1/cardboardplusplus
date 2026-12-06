# Input Redesign Follow-up — Human-Test Failure Diagnosis

Follow-up to merged PR #32. Four human-hardware-test failures are reproduced and
root-caused below. The original PR was CI-green but the physical-hardware pass
surfaced real defects. This note records evidence and the fix plan per slice.
No hardware was available in the repair sandbox; every fix is verified by
`cargo test`, C++ mock-SteamVR tests, the Slint UI-runtime harness (Xvfb),
rendered screenshots, and GitHub CI. See the final report for the verification
matrix.

## A. Wrong SteamVR device / render model + orientation

### A.1 Device identity / render model (gamepad fallback)

**Evidence** — `driver_cardboardplusplus/src/HandDriver.cpp` `Activate()`:

```cpp
VRProperties()->SetStringProperty(props, Prop_ControllerType_String,
    full ? "cardboardplusplus_hand" : "cardboardplusplus_controller");
...
if (!full) VRProperties()->SetStringProperty(props, Prop_RenderModelName_String,
    m_handId == 0 ? "{indexcontroller}/rendermodels/valve_controller_knu_1_0_left"
                  : "{indexcontroller}/rendermodels/valve_controller_knu_1_0_right");
```

For the **Full** variant (`full == true`) `Prop_RenderModelName_String` is **never
set**. SteamVR then falls back to its built-in default render model, which the
human sees as a Steam Controller / gamepad. `driver_cardboardplusplus/resources/game_controller.svg`
is an unused Inkscape template (not referenced by any manifest/profile), so it is
not the source of the model — the absence of any render-model property is.

**Fix** — assign the Knuckles render model to the Full variant too, and assert in
mock-driver tests that no hand device falls back to a gamepad, that the controller
type / input profile / render model are present and valid, and that left/right roles
are correct.

### A.2 "Points DOWN when it should point UP" (orientation)

**Evidence** — `bridge/crates/cardboard-bridge/src/ovr_bones.rs` `apply_head_pose`:

```rust
let q = quat_mul(head_quat, pitch_q);
bones[BONE_ROOT].position = quat_rot_vec(q, bones[BONE_ROOT].position);
bones[BONE_ROOT].orientation = q;   // = head quaternion only
```

The wrist/palm orientation (the palm-roll delta) lives in **bone 1** (`frames[BONE_WRIST]`),
which is parent-relative to the identity root. The driver
(`HandDriver.cpp::RunFrame`) copies `root.rot` into the **device/grip pose** and
forces bone 0 to identity before `UpdateSkeletonComponent`. SteamVR draws the
Knuckles **render model at the grip pose**, so the model is oriented by the *head*
quaternion, not the *wrist*. The skeleton itself is correct (grip ∘ wrist-delta),
but the render model ignores the wrist delta and therefore points along the head
axis — i.e. down while the hand points up.

**Fix**: `DriverPose_t` is the Index controller's `/pose/raw` frame (`-Z` forward,
`+Y` up, `+X` right), whereas the glTF `vr_glove` bind tables in `ovr_bones.rs`
have `BONE_WRIST` pointing along `+Z`. In OpenVR, `/pose/raw` places `BONE_WRIST`
at Valve's bind transform `T_raw_wrist = (RAW_WRIST_POS_*, RAW_WRIST_QUAT_*)`
(`[-/+0.034038, 0.036503, 0.164722]`, `[0.0551466, 0.0786082, +/-0.9202793, -/+0.3792963]`).
Compose `/pose/raw` from the tracking-space wrist transform and keep `bone[1]` at
`T_raw_wrist`, while recomposing root-parented `bones[26..30]` (`BONE_AUX_*`) in
`/pose/raw` space:

```
T_world_wrist = T_head_pitch * T_cam_wrist
T_world_raw   = T_world_wrist * T_raw_wrist^-1   // stored in wire bone 0
bone1         = T_raw_wrist                      // matches OpenHandPose.h / GripLimit.h
bones[26..30] = FK_raw(bones[1..25])[distal_knuckles]
```

Locked by canonical neutral-grip, flat-forward, pronation/supination, left/right
YZ-mirror, curl-invariance, and `Buttons`/`Curl`/`Full` parity tests across Rust
and C++.

## B. Presets missing / unusable

**Evidence** — `core.rs::input_presets_ui()` always prepends the three built-ins
(`full_hand`, `gesture_controller`, `glove_index`); `main.rs::push_input_state`
repopulates `BridgeState.input-preset-options` every 50 ms; `controls_page.slint`
overrides `item-text` to translate ids and `picked` applies by id. i18n keys
(`input-preset-full-hand` …) exist. Logically the dropdown is populated, so the
human-visible "empty/unusable" is a runtime defect (most likely the `Dropdown`'s
`active` gating, a translation miss, or a crash in the item-text path) that must be
caught by a UI-runtime test that drives the dropdown and asserts ≥3 built-ins are
visible and selectable. Slice 4 hardens the whole CRUD/import/export/migration
lifecycle with these tests.

## C. Curl / pinch / detectors broken

**Evidence** — `src/input_eval.rs::Observation::from_landmarks` already consumes
**world** landmarks and uses `atan2(|cross|,dot)` angle math plus a normalized
pinch distance. The brief requires the detectors be pure, standard-geometry
functions over the full landmark set with hysteresis/deadzone/smoothing/confidence
gating and fixture + replay coverage. Slice 3 refactors the detectors into pure,
unit-testable functions, adds synthetic + recorded fixtures (open/fist/per-pinch/
point/thumbs-up/jitter/left-right/palm/dorsal/edge-on/low-confidence/missing) and
exposes live per-finger curl + pinch indicators in the Controls tab.

## D. Controls tab UI broken / unpolished

**Evidence** — `controls_page.slint` `ControlsPage inherits ScrollView` with
`viewport-height: body.preferred-height`. Verified via the CI render-capture job at
900×600 and 1180×760 (EN/PT, both themes). Slice 6 ensures full scroll reach,
Preview/Camera style parity, settings-state reactivity (Slice 5), and the
Full-ownership disabled rows + blue info icon with neutral copy.

## Single-interface ownership invariant

`ControllerInput.h::ApplyHandInputPolicy` suppresses all gesture-derived booleans
and action scalars while Full is active (system click + 5 curl scalars survive).
Mock-driver tests prove no double click/grab and no stuck inputs on handoff.
