# Bridge settings and controller reliability

## Scope and evidence

This change fixes production Rust/Slint code. The automated hand tests are
**synthetic**, not physical-device testing. The JSON replay is procedural,
contains no camera recordings or personal data, and states its provenance.
Nothing here claims human comfort, MediaPipe accuracy, or headset latency has
been measured on a device. See the hardware checklist below.

## Root causes

### Shared dropdown lifetime, not a controlled/uncontrolled widget problem

`Dropdown` dismissed its `PopupWindow`, then read `i`, `it` and `root` from the
popup repeater to dispatch the selection. Dismissal destroys the popup's row
context. The compiled UI could therefore dispatch default/stale values (numeric
source IDs became None; preset/quality IDs became empty). The Slint 1.17 Python
interpreter diagnoses this as `accessing deleted parent (issue #6426)` and aborts.
Simply copying `it` before closing is **not enough**: looking up `root` after
closing still traverses the destroyed parent.

Selections now enter a function on the **surviving owner** while the popup is
alive. That function validates/snapshots the choice, dismisses the popup, and
emits the value from its own context. No popup-row expression runs after
dismissal. The separate resolution popup had the same lifetime bug and uses
its surviving button owner. The keyboard helpers do not dismiss popups and did
not exercise the failure. The existing tests only used those helpers.

Affected shared-widget users: all condition/analog-source selectors, controller
presets, audio capture devices, audio quality/bitrate, and the new clutch picker.
The entire UI was searched for `PopupWindow`, `.close()`, selection callbacks,
and backend model replacement. Schema-backed segmented controls are a different
path and are retained.

### Other synchronization failures

* Driver settings are asynchronous. Previously an edit immediately re-rendered
  the *old* driver value; an older acknowledgement could appear while a newer
  selection was queued. There is now a per-setting, revisioned UI-intent overlay
  separate from authoritative requested/effective state. Only completion of the
  matching revision retires it. Old acknowledgements, refreshes, unrelated edits,
  errors, disconnects and same-value repeated edits cannot clear newer intent.
* The settings-row fingerprint omitted schema changes. It now includes the
  complete row, including bounds/options/support. Updates with stable row IDs
  update `VecModel` rows in place rather than destroying all row editors.
* Numeric schema controls bound their displayed text straight to backend values.
  They now edit their own draft; only a change in their own backend text resets
  it. An effective-only/unrelated row refresh does not lose a bitrate draft.
* An open gesture editor was seeded on row selection/Undo, but not on profile
  changes. Every snapshot now synchronizes it with the selected row of the
  currently active store, including its analog options.
* Audio UI/REST updates used independent read/merge/save/publish sequences.
  Concurrent partial updates could each overwrite the other's fields. A shared
  transaction mutex now serializes that whole sequence (including AppCore
  clones), without holding the main state lock during disk IO.
* The periodic input-profile sync imported the local projection every time
  runtime differed, silently undoing direct settings/profile imports. It now
  publishes new local intent only, retaining its publication marker across
  reconnects. An explicit Apply revision still allows reapplying the same preset.
  Pending UI edits postpone that sync rather than racing it.
* Intent revision assignment and channel enqueue now share the state lock, so
  concurrent callers cannot enqueue older revisions after newer ones.
* Preset Apply/Save As could report success after failing to persist the applied
  store. Apply, binding edits and Undo now persist before publishing; a failed
  Undo does not consume history. Save As reports the explicit
  partial outcome if saving/deleting the library succeeds but persisting the
  applied store fails. Library import/delete also stage their mutation until
  the library file is safely persisted. Disk errors remain visible; they are
  not disguised as successful selection or silently ignored.

### Profile ownership and compatibility

The existing design is preserved: modifying a named preset creates an autosaved
`custom` draft. **Save As** commits that draft to the named library (the same name
can deliberately replace a custom preset). Built-ins remain protected. Switching
to another profile reloads that profile's complete bindings and joystick options;
an editor cannot carry the previous profile's options into it. GestureStore is
the existing authority for driver input capability/preset synchronization.

No wire/SHM contract or dependency changed. Existing source IDs 9/10 now mean
clutched joystick X/Y rather than thumb-on-palm X/Y. Existing axis bindings remain
usable without remapping. Old serialized profiles missing `joystick` acquire
validated defaults through serde; current profiles persist the new options in
both the applied store and preset library. Unknown source/configuration values
are not accepted as joystick settings. Unsupported schema enum choices retain
the driver's reason and cannot be selected; non-finite numeric input is rejected.

## Hand processing

### Pinch

The existing production metric already used **thumb tip to selected fingertip**
(4↔8/12/16/20). It is retained, not replaced with a palm or joint-proximity proxy:

`strength = clamp(1 - tip_distance / (0.65 * palm_width), 0, 1)`

Palm width is the 3D index-to-pinky MCP distance, so uniform hand size/distance
changes and rigid orientation changes cancel out. Binding thresholds, release
hysteresis and debounce remain independent per clause/row. At the default 70%
threshold and 15-point hysteresis, activation is at 0.195 palm widths and release
below strength 55% (distance above 0.2925 widths): about 15.6/23.4 mm for an 80 mm
palm. These are joint-center distances, not skin contact distances.

Conservative segment validity checks reject effectively coincident or wildly
long segments for the affected source. A collapsed fingertip disables that
finger's pinch, not unrelated finger curls. Non-finite observations fail closed.

### Comfortable curl

The old source summed PIP and DIP bends and divided by 180°. A default 70%
condition required 126° combined bend, making an independently bent finger with
an extended last segment hard to activate.

The four fingers now use MCP→PIP versus PIP→DIP orientation only. A 10° near-
straight allowance rejects small angular noise; 80° PIP bend reaches full
response. Thus 70% activates at 59° PIP and releases at 48.5° with the default
margin. A 60° partial hook with a straight DIP activates without curling other
fingers. The thumb retains its anatomically different two-joint calculation.
All calculations are 3D angle/distance based, not camera-facing projections.

A separate evaluator bug permitted `threshold - hysteresis == 0`. Because the
comparison was `value >= threshold`, zero then never released an active clause.
The release threshold is now floored above zero (one percentage point).

## Joystick research and selected interaction

References consulted:

1. **VRChat official Controls — Hand tracking**:
   https://wiki.vrchat.com/wiki/Controls#Hand_tracking
   Documents a pinch, a sphere at activation, displacement from that original
   position to move/turn, and release to stop. This establishes a practical
   one-hand locomotion interaction rather than an invented palm-sliding pose.
2. **Florian Isikci, “Hand Tracking in WebXR: Designing Games for the Controllers
   You Were Born With” (June 9, 2026)**:
   https://dmnshd.gg/blog/webxr-hand-tracking
   Describes the floating pinch joystick shipped in Shed Racer/Maze Challenge:
   pinch anywhere, capture an anchor, hold and translate to steer/accelerate,
   release to neutral. Explicitly distinguishes emulator validation from feel
   in a headset, and warns about occlusion and weaker ring/pinky pinches.
3. **Ultraleap, Hand poses**:
   https://docs.ultraleap.com/xr-guidelines/Interactions/hand_poses.html
   Recommends distinctive poses, sparing use and clear feedback. Existing live
   controller diagrams/axis values show the evaluated result in the Bridge.
4. **Slint issue #6426** (selection lifetime investigation):
   https://github.com/slint-ui/slint/issues/6426

Chosen interaction: **floating pinch-clutch + relative palm-center displacement**.
It adapts the established interaction to a single phone camera, not a claim of
VRChat's underlying tracking quality or exact implementation.

* First open the selected pinch for 60 ms (roughly two 30 Hz frames), then pinch
  firmly and hold for 100 ms. Merely acquiring a hand already pinched cannot
  activate it. A brief accidental pinch cannot start locomotion.
* Capture the palm center and projected palm span at activation. Move the whole
  hand left/right/up/down in camera coordinates. Each new clutch establishes a
  new neutral at the current comfortable position; there is no drifting origin.
* Palm center averages wrist + four MCPs, not the thumb tip. Finger articulation
  therefore contributes much less false displacement. X is corrected using the
  actual JPEG aspect ratio. MediaPipe world landmarks are hand-centered, so
  using them for translation would produce a joystick that never moves.
* Travel is normalized by the captured palm span: max(projected MCP width,
  projected wrist-to-middle-MCP length). Freezing scale avoids gain pumping
  during a clutch and the two spans reduce edge-on width collapse. Default
  full travel is one palm span, configurable 50–200%.
* Radial deadzone (12%, configurable 0–50%), radial saturation and radial
  per-binding deadzone preserve cardinal/diagonal directions. Existing per-row
  deadzone/gain remain functional; their deadzone is an additional remap, so
  default row 10% plus joystick 12% yields ~20.8% total neutral travel.
* First-order smoothing uses actual elapsed time, default 30 ms (0–100 ms).
  At a 30 ms update, a full step reaches 50%; release/loss bypass smoothing and
  neutralize immediately. Centering in the deadzone also returns exact zero.
* Clutch activation uses strength ≥70%; it holds until strength <50% (tip
  distances 0.195/0.325 palm widths). This wider release band tolerates pinch
  jitter without having to squeeze harder continuously. Hold is configurable
  50–300 ms.
* A configured joystick reserves **only its selected pinch** on that hand;
  it cannot simultaneously click another action. The default is ring pinch,
  unused by the existing glove/Index button map, preserving its index A/trigger
  and middle B controls. The researched middle/index choices are also available
  if those pinches are reassigned. Other fingers/rows/hands retain independent
  evaluation. The UI explicitly describes this reservation.
* Missing/non-finite/low-confidence hands release, reset the anchor and require
  open-to-rearm. Gaps ≥350 ms and configuration/profile changes also disarm.
  Existing driver snapshot expiry independently neutralizes a stalled camera.

Bridge UI: Controller → **Pinch-clutch joystick** disclosure; row analog sources
**Clutch joystick X/Y**. `glove_index` already maps these to stick X/Y. Full hand
tracking still uses the existing driver ownership policy: turn Full off to use
synthesized axes. No controls were hidden to mask this policy.

## Automated coverage

* Real mouse clicks on the production Slint dropdown, not just invoking
  callbacks or keyboard helpers: controller sources, trigger conditions,
  controller profiles, audio bitrate, audio device (including empty system-
  default ID), clutch. Also resolution popup commits and a typed numeric
  bitrate surviving a backend refresh. The original commit is replayed in a
  subprocess to reproduce the deleted-parent failure; fixed crashes are never
  accepted.
* Production settings TCP supervisor/client/fold/snapshot tests: older ack,
  rapid same/different-field edits, reconnect, lost ack, explicit rejection,
  requested/effective divergence, and revision retirement.
* AppCore profile CRUD/restart tests, joystick settings/profile persistence,
  pre-joystick profile compatibility, persistence failure, invalid settings,
  and concurrent audio bitrate/unrelated-field merge plus disk reload.
* Synthetic landmarks: all selected pinch pairs, individual comfortable PIP
  curls with straight DIP, sizes, rigid orientations, jitter/hysteresis,
  occluded segments, low confidence, loss/recovery, all joystick cardinal and
  diagonal directions, exact deadzone boundaries, smoothing response, clutch
  dwell/release/recenter, configuration-change disarm and button isolation.
* Sanitized procedural JSON replay through **HandSlots → Observation → Evaluator
  → controller packet encoding**, the same stages used by the camera loop.
* Existing CI: Slint runtime/design/localization/contrast checks and rendered
  Controls evidence; Windows/Linux Bridge suites including repeated socket
  rebind runs and existing audio integrations; driver and Android workflows.

### Executed validation (2026-12-06)

- Production Rust changes through `cb1b1c9`: Linux job
  [145919582194](https://github.com/gabrielbosse1/cardboardplusplus/actions/runs/47598046494/job/145919582194)
  **passed**, including two full back-to-back workspace suite runs, sidecar
  rebind, Cargo check, and real PulseAudio integration. Focused results:
  **22 evaluator tests**, **1 production pipeline replay**, and **12 settings
  TCP regressions**, all passing. PulseAudio: **1 downlink + 2 mic-uplink +
  6 virtual-source tests**, all passing.
- The same Rust implementation (`cb1b1c9`): Windows job
  [145919582414](https://github.com/gabrielbosse1/cardboardplusplus/actions/runs/47598046494/job/145919582414)
  **passed** the sidecar rebind guard and **two full back-to-back workspace
  suite runs**. Later implementation changes affect only UI/capture/CI code.
- Final UI code `28e1998`: pinned Slint 1.17 job
  [145922991659](https://github.com/gabrielbosse1/cardboardplusplus/actions/runs/47599115484/job/145922991659)
  **passed**: runtime/design/EN/PT/contrast checks, the original popup crash
  reproduced in a subprocess, **6 fixed real-mouse dropdown categories +
  resolution commit + numeric bitrate typing/refresh**, and **7 Controls
  renders**, including expanded joystick controls in EN/PT. Black/white,
  900×600 / 1180×760, Full ownership and bottom-of-page scroll are covered.
  Render thumbnails were inspected: collapsed controls no longer reserve a
  large blank area, and expanded joystick settings remain reachable.
- Local extracted-dependency harness compiling actual `input_eval.rs`, actual
  HandSlots, codec and procedural replay: **41 passed, 0 failed**. This harness
  is not full Cargo coverage and is not substituted for the CI result above.
- Local full-app Slint compilation also passed with compiler **1.19.1**; pinned
  1.17 runtime validation is the CI result, not this newer compiler.

Additional platform CI status, including unfinished jobs, is recorded in the
PR. These revision-specific passes are not a claim that every current-head
workflow is green. A compilation pass alone is not gesture or UI validation.

## Popup lifetime follow-up

At `ac9709c`, the fully materialized `ChoiceItem` (id/label/detail/enabled)
remains on the surviving Dropdown owner across dismissal. Resolution snapshots
its preset and old width/height before closing; its stable outer wrapper dispatches
both settings edits. No popup/repeater data is read after dismissal, and replacing
the entire settings model inside the width callback cannot strand the height edit.

Pinned Slint **1.17.1b2** Python runtime CI
[job 146085838156](https://github.com/gabrielbosse1/cardboardplusplus/actions/runs/47650703871/job/146085838156)
**passed**:

- **6 categories × 8 mouse cycles = 48 cycles**, selecting every fixture ID,
  reselecting, dismissing twice without a commit, and reopening. IDs include an
  empty system-default device ID and a Unicode/punctuated custom-profile ID.
- Exact full payload checked before and after synchronous replacement/reordering
  of the choice model, plus another delayed refresh. Selection is asserted by
  **ID**, not a potentially stale index.
- **4 Resolution cycles**, alternating presets while every settings callback
  replaces/reorders the entire rows model and replaces the presets model.
- **2 numeric draft scenarios**: unrelated rows/metadata refresh and effective-only
  refresh, with real mouse focus, keyboard typing and Set commits.
- Original `0a76bef` Dropdown **and** Resolution popup each reproduced the exact
  deleted-parent #6426 abort in separate baseline subprocesses. The fixed run
  never accepts a crash as success.
- Existing runtime/design/localization/contrast checks and Controls renders.

## Remaining physical-device validation

Not performed in this sandbox:

- Phone camera + real MediaPipe output under front/back/edge-on views, lighting,
  partial occlusion, fast motion and different hands. Inferred plausible joints
  cannot be distinguished from correct joints without per-joint confidence.
- Comfortable partial ring/pinky curls and repeated long holds for actual users;
  adjust defaults only from those measurements, not by relabeling synthetic
  tests as usability evidence.
- Ring-clutch recognition versus middle/index alternatives, accidental activation
  rate, and pose conflicts in real gameplay; reassign pinch bindings deliberately.
- Camera/head motion: this is camera-relative, not positional world tracking.
  Large head movement while clutched can move the axes. Release/reclutch before
  moving the camera/head substantially. A world-locked joystick would need a
  positional reference that this pipeline does not provide.
- Stationary axis RMS noise, neutral drift, travel symmetry/diagonal reach,
  release-to-neutral latency and end-to-end app/controller latency on device.
- SteamVR input debugger and an actual locomotion application; confirm camera
  loss/sidecar death/network loss stops movement and no button remains held.
- Visual feedback is in the Bridge diagram/live axis state; no new in-headset
  anchor visualization or haptics is claimed.
