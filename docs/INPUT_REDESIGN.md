# Input capability redesign

Status: **implemented; CI-verified, hardware pending**. Every slice below is
delivered on the PR branch: additive 0x14 transport, shared binding evaluator,
corrected Partial/Full skeletons, the structural Full single-interface
invariant (unconditional; the old suppression flag was removed), the Controls
capability UI with skeleton-locked rows and the app-agnostic ownership
tooltip (EN/PT-BR, both themes), and the neutral preset lifecycle (schema v3)
with legacy migration. GitHub CI (Bridge Tests incl. Slint runtime
and rendered-evidence assertions, Build Driver Windows Debug/Release, Linux
Driver, Build Android App) is the only verification performed — **no headset,
phone, camera or SteamVR hardware was used**. Behavior contracts remain in
[ARCHITECTURE.md](../ARCHITECTURE.md) §9 and byte contracts in
[PROTOCOL.md](../PROTOCOL.md); the maintainer hardware checklist at the bottom
is what remains unproven.

## Scope and verified starting point

- `gestures.rs` persists mode, mirror and 12 bindings per hand locally. There
  is no evaluator or controller-state transport.
- `controls_page.slint` exposes three modes without runtime behavior.
- `HandDriver.cpp` creates a Full skeleton under a knuckles identity, with
  no boolean/scalar input components. `DeviceProvider.cpp` keeps devices
  registered for the session and disconnects them using their poses.
- `ovr_bones.rs` uses Valve-derived bind tables, parent-relative transforms,
  and the legacy packet's root as a device-pose envelope. `HandDriver` extracts
  that envelope and resets the actual SteamVR root to identity.
- `hand_slots.rs` already stabilizes handedness and filters landmarks. Preserve
  slot ownership; do not change filter tuning without regression evidence.

Work is restricted to bridge input/controls, skeleton conversion, driver input
and settings, additive protocol handling and their tests. Android camera,
video and telemetry hot paths, VideoEncoder, VulkanCompose and SHM are out of
scope. Integrating the evaluator needs a small call at the existing bridge
landmark-consumer boundary, not a camera-pipeline rewrite.

## Capabilities, not modes

One shared binding set is always evaluated, independently of publication
capabilities. Mirror chooses the left binding definitions for both hands;
recognition state is always separate for each hand.

| Curl sensing | Full tracking | Active device per hand | Finger publication |
|---|---|---|---|
| off | off | buttons-only controller | none |
| on | off | curl controller | five curl scalars, inferred touches, Partial skeleton |
| off | on | dedicated hand | measured Full skeleton |
| on | on | dedicated hand | measured Full skeleton plus curl information |

Curl sensing is **Index-style capacitive finger sensing**, not full tracking.
Camera-derived curls/touches are emulated capacitive inputs, not physical
capacitive measurements. Partial animation is generated from curls, never
advertised as measured joint poses. Full wins skeletal ownership, not the
stored capability toggles. Switching Full off restores the chosen curl setting.

### Device lifetime and ownership

Register three permanent device variants per side lazily on the first valid
input: buttons-only, curl/Partial, and hand/Full (at most six tracked devices).
Their serials and component sets are stable and their tracking levels never
change. Pure controller needs its own variant: retaining a dormant Partial
skeleton would still advertise finger capability when both toggles are off.
Do not remove/re-add an existing device or accumulate serials per toggle.

Controller variants use a Cardboard++ controller identity/profile with
`compatibility_mode_controller_type: "knuckles"`, not a claim to be Valve
hardware. The hand has its own `cardboardplusplus_hand` identity and profile,
without knuckles compatibility emulation. Set manufacturer, tracking system,
model, serial, role and profile properties consistently.

On the SteamVR frame thread, release and neutralize the outgoing device,
publish its `poseIsValid=false, deviceIsConnected=false`, then activate the
incoming device. Never have two valid/connected variants for the same hand in
a frame. The selected variant stays connected but pose-invalid during a brief
tracking loss; stale/disconnected transport neutralizes all inputs. Returning
from a loss or changing ownership requires gestures to release before they can
produce a new press. Device registration failure is reported, not silently
replaced by simultaneous publication on another variant.

The hand's default bindings expose only dashboard/system, pose and skeleton.
Its optional user-authored synthesized inputs must not be bound by default in
VRChat. It must not impersonate Index even when users opt into those inputs.

### Double-activation policy (structural invariant)

Full single-interface ownership is structural, not an option: while Full finger
tracking is active for a hand, that hand's skeleton is its only gesture-derived
input interface. The driver suppresses every gesture-derived non-system action
on the Full hand — not just click booleans but trigger/grip/axis scalar actions
that an application could threshold into a grab/click. System click, pose, the
skeleton and the finger-curl scalars remain. The inactive controller publishes
only neutral values. The policy is enforced in the driver (after transport
validation, before any OpenVR update) as well as in the bridge preview, so
malformed/stale bridge state cannot bypass it, and **no setting, preset or UI
toggle can re-enable the conflicting interface while Full is on** — the
former `input.app_derives_gestures` flag was removed from the schema, the
store and the UI (VRChat driver guide: never expose two interfaces that both
produce clicks/grabs at the same time). Turning Full off re-enables binding
driven buttons/axes immediately; saved bindings are kept verbatim.

Boolean values are states, not repeated one-frame pulses: publish only rising
and falling transitions. A held pinch yields one press followed by one release.
SteamVR remains responsible for application-specific action conversion/chords;
our gesture clicks are explicit user bindings, not hidden hard-coded conversion.

## Runtime and persistence

`stable landmarks -> gesture features -> binding evaluator -> resolved state`

Features contain five curls and four thumb-to-fingertip pinch strengths,
normalized to [0,1], with confidence/validity. The evaluator retains the current
four-AND plus one-OR condition model, extends pinch selection and thumb curl,
and adds separate on/off thresholds, debounce and analog source mappings.
Pinch conditions are thumb-tip-to-fingertip DISTANCES in centimetres,
measured honestly: both tips' image rays are back-projected at the frame's
filtered wrist depth (the model's hand-centred world gap is only a validity
probe and a fallback when no depth exists), so the evaluated number is real
geometry rather than the model's uncalibrated shape scale. They trip while
the tips are closer than the threshold; release adds `hysteresis` percent
(0-50) of the trip distance, so the jitter band scales with the configured
distance instead of a fixed tenth. Curl conditions are 0-100% strengths with
a smoothstep response that snaps noise to 0% and deliberate poses to 100%.
Validate off <= on, finite numbers and deadzones < 1. Analog outputs use
normalized, deadzone-remapped values, with signed ranges only for X/Y.
A false/unbound main clause group cannot accidentally become an always-true
empty conjunction. Loss, binding edits and ownership changes release latched
outputs and clear debounce. Do not share hysteresis memory between targets,
clauses or hands. Live UI shows observed features, evaluated state and any
policy suppression separately.

Driver settings v2 owns `input.capacitive_sensing`, `input.full_tracking` and
`input.preset` (identifier, not a stream preset). They are live, persisted
settings with no SteamVR restart requirement. Bridge edits use existing TCP
42075 set/state/changed flows. Do not pretend an unacknowledged change is
effective while the driver is disconnected.

Binding definitions and portable input presets live beside
`gesture_bindings.json` in the bridge data directory, with versioned JSON,
atomic replacement, validated import and names independent of filesystem paths.
Built-ins are immutable templates; saving makes a user copy. Support load,
save, rename, delete, import/export, undo and reset-to-loaded-preset. Live
application is distinct from explicit preset Save.

Migration preserves all 12 legacy target bindings by semantic target IDs,
mirror and thresholds, leaves the source file intact, and maps legacy mode
0 -> neither capability, 1 -> curls only, 2 -> Full only. The old mode never
persists in the new schema. Missing/invalid files do not crash startup;
malformed imports must not overwrite working bindings. Warn that migrated
bindings become operational rather than silently enabling unexpected clicks.

Built-ins are **neutral input styles** named for what they do; app
compatibility (VRChat / ALVR / OpenGloves) is internal metadata and technical
documentation, never a primary label, the default identity, or the tooltip.
Code-defined entries are marked with a drawn lock icon in the menu, never a
text suffix; user presets stay editable and deletable. Capability states
(both finger toggles off, curls-only) are owned by the Controls toggles, never
the preset menu. The shipped default/Reset fallback is **Full hand tracking**
(`full_hand`; documented choice: the default must be the general-purpose
full-skeleton profile, and with the structural single-interface invariant it
is safe by construction rather than by a flag). Legacy identities migrate
without data loss: `vrchat_safe`/`vrchat` -> `full_hand` (identical content),
`default`/`alvr`/`alvr_style` -> `gesture_controller`, `opengloves` ->
`glove_index`, `controller_only` -> `custom` capability state (library schema
bumped to v3; the removed suppression flag is ignored during deserialization
and retired "— built-in" display suffixes are stripped from saved names).

- **Full hand tracking (`full_hand`, shipped default):** Full skeleton on;
  bindings limited to what apps do not derive from the skeleton — left pinky
  pinch -> system click and finger-curl passthrough telemetry. No synthesized
  gameplay booleans or action scalars exist at all (structural invariant).
  Serves full-skeleton apps such as VRChat. Corrupt/missing store files and
  Reset fall back to this preset verbatim, keeping restart/live parity.
- **Gesture controller (`gesture_controller`):** Partial emulation, curls on,
  Full off, clicks on; index pinch -> trigger, middle/ring/pinky combined
  curl -> grip, ring pinch -> A/X, middle pinch -> B/Y, left pinky pinch ->
  system/menu; analog index curl -> trigger value, combined middle/ring/pinky
  curl -> grip force/value. Mirrors the ALVR hand-tracking controller map.
  Menu is left-only even with mirroring (explicit side restriction).
- **Glove / Index compatible (`glove_index`):** curls on, Full off, full
  knuckles-compatible leaf set with Partial animation for glove-expecting
  apps (OpenGloves-class drivers); same shared editor and explicit gestures.

## Additive transport proposal

Reserve sensor-channel tag **0x14**, controller state version **1**, on existing
UDP 42074. This is not phone telemetry 0x14 on 42071. Do not change any existing
tag, port, 0x13 skeleton packet, or shared-memory layout.

Use explicit little-endian serialization, not C/Rust struct layout. Each
per-hand datagram carries version, byte length, session identifier, monotonically
increasing sequence, sample age, hand/validity flags, a boolean bit mask and
fixed-order scalar values (including five curls). Pin exact offsets, counts,
reserved bits and scalar ranges in CardboardWire.h and PROTOCOL.md in the wire
implementation commit, with Rust/C++ golden byte vectors. Sample age includes
bridge processing time; the receiver adds local arrival age to compute a
nonpositive OpenVR `fTimeOffset`, without comparing unrelated clock epochs.

Every datagram is a complete latest-value snapshot. Reject invalid lengths,
versions, hand IDs, reserved bits, NaN/Inf, out-of-range values, duplicate or
out-of-order sequences. A new sender session resets ordering only after the
old session expires; delayed packets cannot resurrect a disconnected gesture.
Input timeout releases all booleans and zeros all action scalars even if
skeleton packets continue arriving. An input packet never refreshes skeleton
freshness. Existing 0x13 stays the pose/skeleton source for both controller and
hand devices; convert its root envelope to device pose exactly once.

The existing sensor receiver skips unknown tags (currently with a log). Replay
old gyro/rotation/skeleton datagrams interleaved with 0x14 through the legacy
parser to prove byte-for-byte compatibility and no legacy state changes from
unknown tags. Also replay legacy packets through the extended receiver.
No Android sender or telemetry hot-path change is needed for a bridge-only tag.

## Components, skeleton and UI validation

- Create/update every Index boolean/scalar leaf listed by Valve, all five
  `/input/finger/*` curls, and explicit optional paths in the profile. Scalar
  types are Absolute; axes use NormalizedTwoSided, force/value/curls use
  NormalizedOneSided. Do not claim physical haptics or invent grip/click as an
  Index leaf. A test manifest must agree with both component calls and JSON.
- Full skeleton tests cover palm/fist/point/thumbs-up/four pinches, both sides,
  toward/away views, and 0/45/90/135/180-degree rotations on every axis. Include
  adjacent-frame sweeps, degenerate points and occlusion/low confidence.
- Validate finite transforms, unit/continuous quaternions, fixed bone lengths,
  joint/splay limits, monotonic curls and reflection symmetry. Root is identity
  at the SteamVR API boundary; legacy wire root remains a pose envelope.
- Compose parent-relative transforms independently and compare model joints.
  Use Valve-derived bind tables with documented provenance; verify against the
  actual `vr_glove_*_skeleton.glb` when available. Tip transforms have no local
  animation. Aux bones follow the last knuckle in root space, not the tip.
  Lock any reproduced angle glitch into a named regression fixture before
  changing the algorithm. Compare grip-limit tables to the generated fist.
- Keep the knuckles SVG/hover-token anchor. Add locked-on Bindings info and
  independent capability rows, every target's two-way row/part selection,
  per-hand curl bars and live firing indication. While Full is on, the
  structural-ownership rows render disabled (grayed, blue info icon, tooltip,
  "inactive — skeleton owns input" badge) instead of suppression badges.
  Extend i18n EN + PT.
  Warn on overlapping gestures and Full + synthesized gameplay inputs.

## Delivery gates

Each numbered slice is a separate commit, pushed on the working branch. Wait
for Bridge Tests (Windows + Linux), Build Driver, Linux Driver and Build Android
App before proceeding. Workflows only auto-trigger on master/PR today; use
explicit workflow_dispatch on this branch or a PR, not workflow trigger edits.

1. This design and source audit. — **delivered**
2. Wire extension, real component creation, device ownership and mock tests. — **delivered**
3. Bridge evaluation, hysteresis/debounce and transport tests. — **delivered**
4. Skeleton regression fixtures, numerical/coordinate/continuity corrections. — **delivered**
5. Capability UI, two-way highlighting, live state, i18n and harness coverage. — **delivered** (rendered evidence: `controls-rendered-evidence` artifact + luminance assertions in Bridge Tests)
6. Neutral preset lifecycle, lock-marked built-ins and legacy migration. — **delivered**
7. Ownership/conflict integration tests and authoritative status documentation. — **delivered (this update)**

If CI is unavailable or fails, report the run/log evidence and stop at that
gate rather than describing untested code as complete. Hardware install/launch
is a maintainer gate, not something these mock tests prove.

### Maintainer hardware checklist (after implementation)

- SteamVR binding UI shows all components on each platform.
- VRChat Accurate Hands: both hands, all fingers, palm/dorsal/edge views,
  rotations, pinches and full fist; no wrist snaps or premature grip clamp.
- The full-hand preset produces no duplicate clicks, grabs, jumps or menu
  actions with any app (the single-interface invariant holds regardless of
  preset).
- The gesture-controller preset drives buttons and analog values in a normal
  game; held gestures
  do not repeat, release and tracking loss clear them.
- Toggle both capabilities independently at runtime: only one device per hand
  owns input, correct fidelity, no stuck buttons or SteamVR restart.
- Save/load/rename/delete/import/export presets on Windows and Linux; verify
  migration, undo, mirror and persistence after bridge/driver reconnect.

## Design references

Read alongside the repo sources; VRChat's driver guide is authoritative for
VRChat behavior, rather than older controller-emulation advice.

- [VRChat driver guide](https://creators.vrchat.com/platforms/pc/steamvr-drivers/)
- [SteamVR skeletal input](https://github.com/ValveSoftware/openvr/wiki/SteamVR-Skeletal-Input)
- [Hand skeleton](https://github.com/ValveSoftware/openvr/wiki/Hand-Skeleton)
- [Skeletal driver API](https://github.com/ValveSoftware/openvr/wiki/Creating-a-Skeletal-Input-Driver)
- [Input components](https://github.com/ValveSoftware/openvr/wiki/IVRDriverInput-Overview)
- [Input profiles](https://github.com/ValveSoftware/openvr/wiki/Input-Profiles)
- [VRChat Input 2.0](https://docs.vrchat.com/docs/steamvr-input-20)
- [VRChat FAQ](https://docs.vrchat.com/docs/input-20-faq)
- [ALVR gesture map / Only touch](https://github.com/alvr-org/ALVR/wiki/Hand-tracking-controller-bindings)
- [OpenGloves component creation](https://github.com/LucidVR/opengloves-driver/blob/develop/driver/src/device/drivers/knuckle_device_driver.cpp)
- [OpenGloves profile](https://github.com/LucidVR/opengloves-driver/blob/develop/driver/opengloves/resources/input/opengloves_profile.json)
