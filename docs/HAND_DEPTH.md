# Hand depth: implementation and limits

## Status

The bridge now derives an **approximate** optical-axis wrist depth from a
monocular frame, using the MediaPipe model's estimated hand-sized 3-D shape as
its anthropometric prior. This is neither a measured hand dimension nor a
calibrated camera measurement. The existing assumed camera FOV, image center,
head mount and model scale can all be wrong. A small hand is indistinguishable
from a larger hand farther away. Do not interpret the result as physical ground
truth. No claim of real-world accuracy is made. In particular, no physical
camera, headset, or user measurements were available for this change.

No new calibration UI, dataset, network packet or dependencies are introduced.
Existing settings and all controller modes remain unchanged. There is no
user-specific hand-size or camera calibration yet. To revert the estimator,
remove the depth-anchor replacement in `net/camera.rs`; the existing nominal
0.50 m anchor remains in `ovr_bones.rs` for standalone callers and fallback.
In debug logging `[depth]` prints the raw optional estimate and filtered result;
`None` indicates an invalid fit. Neither an accepted fit nor a numeric result
certifies accuracy.

## Actual pipeline and reference frames

1. `CameraUtils` chooses the first back-facing Camera2 camera and a YUV output
   size. `CameraController` drives the `ImageReader` and preview surface.
   `CameraStreamer` scales the YUV planes independently to at most 256×192,
   converts to NV21 and JPEG (quality 38), then sends `[u16 BE sequence][JPEG]`
   to UDP 42072. This path does not apply sensor-orientation rotation or a
   selfie mirror. The separate GL `SurfaceTexture` preview transform is *not*
   the JPEG preprocessing transform. Camera2/HAL cropping, zoom, focus,
   distortion correction, and actual sensor orientation can vary by device.
2. Bridge `net/camera.rs` drops stale frames, uses bounded latest-wins queues,
   and sends JPEGs to the local TCP 42073 Python sidecar. It decodes JPEG to RGB.
   The split TFLite pipeline letterboxes the detector, rotates/crops and
   letterboxes a landmark ROI, then undoes those ROI transforms when returning
   image landmarks; it rotates world X/Y back to image axes. The MediaPipe
   Tasks fallback returns the same two landmark representations. No new
   inference is run. Images have normalized x by JPEG width and y by height;
   image z is wrist-relative, *not* camera distance. Model world landmarks
   are hand-centered, camera-oriented, model-estimated meters, not absolute
   camera coordinates or ground-truth bone lengths. The sidecar's `score` is
   handedness confidence, not per-landmark positional confidence. Detection
   and presence thresholds also gate the split pipeline; no per-joint
   confidence is transported.
3. `hand_slots.rs` associates and filters left/right hands, smooths wrist x/y,
   world joints and palm direction, and rejects nonfinite detections. The
   estimator uses the matched detection's **same-frame raw** image/world pairs
   to avoid mixing differently filtered observations; the already-smoothed
   wrist image position is used for the final ray. Gesture evaluation continues
   to use the existing filtered joints.
4. `hand_depth.rs` fits the camera-space wrist Z from wrist and the four MCPs
   (0, 5, 9, 13, 17). It uses the model's *current* shape and scale, not a
   measured individual or a population-specific fixed length. Pairs near
   edge-on, degenerate or inconsistent are rejected. A clipped or non-finite
   MCP is dropped from the pair set instead of discarding the frame, and a
   wrist just outside the image still anchors the ray: a hand entering from
   the edge is normal, and the palm residual judges the result. The ring MCP
   keeps a majority available when one knuckle is distrusted or seen edge-on.
   Wrist and MCPs are generally less articulated than fingertips, but MCPs
   still move with palm cupping, can be occluded, and world orientation can be
   wrong.
5. Image/camera axes are +x right, +y down, +z away. The existing mapping
   `(x, y, z) -> (x, -y, -z)` gives OpenVR-style +x right, +y up, -z forward.
   `net/camera.rs` replaces only bone 0's wrist anchor. The old ray assumes
   `fx/W=1/(2*0.839)`, `fy/H=1/(2*0.58)`, `cx/W=0.5`, `cy/H=0.55`.
   The last is an old visual trim, not a measured principal point or a valid
   physical replacement for a camera-to-head translation. Independent normalized
   focal lengths account for the JPEG axes and non-square resizing **only if**
   they actually describe the resulting JPEG; these legacy values need not.
6. `hand_orientation.rs` independently estimates a rigid palm quaternion from
   wrist+MCP geometry and filters it on SO(3); its contract, degeneracy score,
   assumptions and synthetic tests are documented in `HAND_ORIENTATION.md`.
   `ovr_bones.rs` uses that frame for the wrist and reconstructed metacarpal
   stubs, while distal world landmarks continue to drive finger joints. It
   normalizes phalange lengths to Valve's bind pose, and root-parented auxiliary
   bones follow distal knuckles. The final skeleton is **not** the MediaPipe
   landmark set. The shape used for depth is deliberately the
   pre-normalization MediaPipe shape, not the driver skeleton's standardized
   lengths.
7. `apply_head_pose` applies the latest relayed phone head quaternion (wxyz)
   and the existing zero-degree pitch, then composes
   `T_tracking_raw = T_tracking_wrist * inverse(T_raw_wrist)`. The Index
   bind wrist transform is installed as bone 1 and auxiliaries are recomposed.
   Thus the anatomical wrist lands at the estimated anchor, while the root is
   the controller `/pose/raw` position, not the wrist. The bridge assumes
   `T_head_camera` is identity after the axis flip: **camera position relative
   to the head is unknown and not applied**, as is sensor-to-head rotation.
   The head quaternion is latest received, not synchronized to camera exposure.
   The live HMD pose currently has zero translation (Linux disconnected fallback
   is 1.6 m); there is no 6-DoF HMD position in this pipeline. Proper future
   geometry is `p_tracking = t_tracking_head + R_tracking_head *
   (t_head_camera + R_head_camera * p_camera)`, with corresponding rotations
   applied to the skeleton. Do not add the camera offset again downstream.
8. The bridge sends parent-relative 31-bone `0x13` UDP packets on 42074.
   `HmdDriver` stores them with stale/out-of-order handling. `HandDriver`
   composes the device transform from root and wrist. Full keeps the root;
   controller variants undo/reapply the bind wrist transform. Full and Buttons
   submit the received local bones with root reset to identity; Curl builds a
   partial bind/fist skeleton from input curls. Both motion ranges are
   submitted. The driver does not multiply all joints by the new depth and does
   not re-estimate it. Existing `/pose/raw` and controller correction are not
   applied twice.

## Model

For JPEG-normalized intrinsics `(fx, fy, cx, cy)`, define the undistorted
camera ray `r_i=((u_i-cx)/fx, (v_i-cy)/fy)` and model offsets
`(dx_i,dy_i,dz_i)=world_i-world_wrist`. Assuming the estimated model shape is
in the camera basis and shares the user's physical scale, perspective gives

```
(dx_i - dx_j, dy_i - dy_j)
    = (r_i - r_j) Z + r_i dz_i - r_j dz_j
Z_ij = dot(r_i-r_j, dxy_i-dxy_j-r_i dz_i+r_j dz_j) / |r_i-r_j|²
p_camera = (r_wrist.x*Z, r_wrist.y*Z, Z)
```

This eliminates unknown wrist X/Y, uses per-axis normalized focal lengths,
accounts for relative depth/foreshortening predicted by the model, and reduces
to `Z=f*W/w` for a transverse segment at equal depth. Lens distortion is not
removed. Up to ten non-independent palm pairs are evaluated; each pair is
weighted by its image-space information `|r_i-r_j|²`, so a short segment seen
nearly edge-on cannot decide. The weighted median is accepted only with at
least three geometrically plausible pairs and a strict majority of the total
weight agreeing with it. An even split is rejected, rather than letting one
corrupted landmark determine the result. This is a heuristic consistency
check, **not** a confidence interval or proof of accuracy. The model could be
consistently wrong. Wrist and MCP pairs are not statistically independent. No sex, age, or population classification is
inferred. The position is in meters only conditional on the model's own
metric-scale prior and assumed camera geometry. For a true/model length ratio
of 1.2 the estimated depth is biased by approximately 20%; for a focal length
ratio of 1.2 the estimated depth also scales approximately 20%. Because
MediaPipe world scale is itself a prediction, variability is not quantified.

Three further guards bound the estimate:

- **Finger plausibility.** A finger joint's signed bend relative to the palm
  row has one sign for every finger of a hand in a frame, whichever hand or
  orientation it is. A finger bending more than 20 degrees against the frame's
  (median) natural direction is impossible geometry, so its MCP is excluded
  from the pair set. An anatomical limit is only a few degrees, but the model's
  world shape carries 10-15 degrees of per-joint noise on real frames.
- **Reprojection refinement and check.** The weighted median is only a seed:
  the final depth minimizes a Huber loss over the reprojection residuals of
  all 21 landmarks, fingers included (the model is the same frame's shape, so
  articulation helps instead of biasing the fit). The loss scale is the
  frame's own median residual clamped to 0.01-0.04, so an inconsistent
  landmark contributes linearly instead of dragging the optimum. A coarse
  scan of the reach followed by a golden-section search makes the result
  independent of the seed; there is no distance-from-seed veto, because the
  seed and the full-hand fit are expected to disagree when one landmark group
  is wrong. The final median residual must be at most 0.15 (normalized image
  units). A real frame through the assumed FOV sits near 0.04-0.07; the
  threshold rejects gross disagreement, not the known FOV/scale approximation
  error.
- **Human reach.** The depth is clamped to 0.12-0.80 m. Adult
  shoulder-to-wrist is about 0.60 m (about 0.68 m at the 95th percentile), the
  head sits about 0.18 m above the shoulder joint, so a fully extended arm
  reaches roughly 0.65 m from a head-mounted camera; 0.80 m bounds it with
  margin instead of trusting a projection that shrinks toward edge-on.

The temporal filter uses elapsed monotonic time, a 80 ms time constant for
valid samples, a 3 m/s per-update innovation limit, and the same 0.12-0.80 m
reach gate. Invalid geometry holds the last good value for 1.5 s, then
approaches the legacy 0.50 m with a 1.2 s time constant; a gap over 400 ms
resets the filter on reacquisition. A gesture or an edge-on palm must not
move the hand anchor, so the hold outlasts a typical pose excursion; the
slower release still prevents freezing on an invalid but tracked hand. These
are engineering safeguards, not measured physiological limits or validated
performance figures. Whole-hand tracking loss continues using the driver's
existing expiry behavior.

Two further gates decide whether a frame's fit is allowed to move the
filter at all (they reject the measurement; they never invent one):

- **Shape plausibility.** A measurement is discarded unless the world shape
  it came from is a plausible hand: palm width in 0.015-0.16 m, wrist to
  middle MCP in 0.03-0.16 m, at least 9 of the 12 rigid finger segments in a
  per-segment window (absolute floor 4 mm so a collapsed/occluded joint
  cannot count, ceiling min(0.12, 3x palm width) so an exploded palm row
  cannot), and the wrist-to-MCP / palm-width ratio in 0.05-3. These bounds
  were checked against the recorded live frames before being fixed; an
  implausible shape previously produced a single-frame depth spike that
  teleported the controller toward the head.
- **Image-area corroboration and jump hold.** The hand's aspect-corrected
  image bounding box (at least 12 of 21 landmarks inside the frame) is the
  independent size cue: a candidate depth more than 2.5x away from the
  area-implied size is vetoed unless the area itself is unreliable (outside
  a 1/1.6-1.6 window around the current size, where edge-on foreshortening
  legitimately shrinks the box). A candidate that survives the veto but
  differs by more than 20% from the current value must stay
  self-consistent (within 15%) for `clamp(ceil(rel/0.15), 1..6)` frames
  before it is accepted, and accepted jumps are rate-limited to 3 m/s. A
  transient bad estimate therefore holds the previous depth instead of
  following it.

The filter's `update` takes the measurement, the monotonic timestamp and the
image area together, and advances exactly once per tracked hand per frame.
Both consumers of depth read the same result for that frame: the skeleton's
wrist anchor in `net/camera.rs` and the metric pinch evaluation in
`input_eval::Observation::from_frame`, which back-projects both pinch tips'
own image rays at that filtered depth (plus each tip's world-z offset) to
measure the thumb-to-fingertip gap in real centimetres. When no valid depth
exists the pinch falls back to the world-landmark gap and the anchor uses
the nominal 0.50 m. The per-frame sharing matters: running the filter twice
per frame would double its hold/jump state machine.

## Anthropometry and sources

* [MediaPipe Hands](https://mediapipe.readthedocs.io/en/latest/solutions/hands.html):
  21 landmarks; image x/y normalization, wrist-relative image z and
  hand-centered world coordinates described as meters. Not an absolute pose.
* [Rogers et al., 2008](https://pubmed.ncbi.nlm.nih.gov/18357538/): 100 right
  hands, 66 surface landmarks, four postures, 25th/50th/75th models. Supports
  anatomical/posture variability, not a numeric prior for MediaPipe joint
  centers.
* [Adult Egyptian, Gulf Arab and Malaysian hand study](https://pmc.ncbi.nlm.nih.gov/articles/PMC12457649/):
  300 medical students aged 21–27; hand breadth is outer index-to-little MCP
  **surface** breadth, not the center-to-center 5→17 MediaPipe span. Group and
  sex averages differ. It is not representative of all users, children, or
  every population. We do **not** assign its breadth directly to landmarks.
* [Mueller et al., CVPR 2018](https://handtracker.mpi-inf.mpg.de/projects/GANeratedHands/content/GANeratedHands_CVPR2018.pdf):
  monocular global hand fitting retains a scale ambiguity and requires a metric
  bone length for metric accuracy. Per-user personalization is useful.
* [OpenCV calibration and projection](https://docs.opencv.org/5.0/main_modules/calib.html):
  pinhole intrinsics, distortion and scaling of intrinsics when images resize.
* [Android CameraCharacteristics](https://developer.android.com/reference/android/hardware/camera2/CameraCharacteristics)
  and [CaptureResult](https://developer.android.com/reference/android/hardware/camera2/CaptureResult):
  intrinsic calibration, sensor arrays, per-frame crop and lens metadata exist
  on some devices. The current JPEG wire does not send them. Correctly mapping
  metadata through sensor active/pre-correction arrays, actual crop, distortion,
  focus, stabilization, scaling and orientation is required before claiming a
  calibrated focal length. It cannot safely be inferred from JPEG dimensions.
* [OpenVR Driver API](https://github.com/ValveSoftware/openvr/blob/master/docs/Driver_API_Documentation.md):
  driver poses, tracking coordinates and skeletal input; repository code and
  its checked-in Valve bind tables determine the actual local composition here.

No ANSUR or other dataset was downloaded or embedded; no dataset license is
relied upon. The studies' measured surface definitions are not interchangeable
with MediaPipe inferred joint centers, so a fabricated universal wrist-to-MCP
mean was deliberately avoided. The only active size prior is MediaPipe's learned
world shape; it may fail particularly for children or hands outside its training
population. User calibration (e.g. known distance plus validated camera
intrinsics, or an actual corresponding landmark distance) would materially
improve scale, but needs a persistent settings integration and hardware-backed
validation; it is not implemented in this change.

## Validation and remaining work

Unit tests use controlled synthetic perspective projections, tilt, scale
ambiguity, invalid geometry, filtering, headset rotation, wire serialization,
and reconstruction of the wrist under `/pose/raw`. These test mathematical
consistency only. Existing driver protocol/controller tests exercise the local
skeleton and device-pose contracts. They are not a camera-to-SteamVR hardware
test. No recorded-sample accuracy study or physical validation has been done.
Before relying on the result: capture synchronized ground-truth distances and
rotations over multiple phones, lighting, users/hand sizes and occlusions;
measure bias, jitter, latency, reacquisition and dropout; determine sensor
orientation, camera crop/intrinsics/distortion and the camera-to-head transform;
verify rendered SteamVR bone positions in all three controller modes. Add a
persisted opt-in calibration in existing settings only after its definitions
and migration are tested. See the change's test report for actual commands and
environment limitations.

### Checks run in this environment

* `scripts/test-hand-depth-standalone.sh`: **146 passed, 0 failed, 0
  skipped**. This compiles the real Rust depth/orientation/slot/bone,
  gesture-binding and input-evaluator modules without Cargo: `gestures` and
  `controller_input` are compiled from copies with their test modules
  removed (those exercise serde persistence, which needs crates.io), and
  minimal serde/serde_json shims stand in for the derives — nothing under
  test serializes at runtime. Small mock landmark types stand in for the
  sidecar wire types; this is not a built bridge or live transport. Rust
  compiler was provisioned separately because this image did not include
  one. The pipeline test exercises Rust skeleton packet serialization and
  wrist reconstruction, not a running SteamVR process.
* `g++ -std=c++17 -O2 -Idriver_cardboardplusplus/include
  -Idriver_cardboardplusplus/tests driver_cardboardplusplus/tests/test_wire_protocol.cpp ...`:
  **passed**, including controller/Full `/pose/raw` and skeleton checks.
* `scripts/run-android-native-tests.sh`: **8 suites passed** (video/Opus,
  not camera calibration); existing bundled Opus compiler warnings occurred.
* At the initial PR commit `c600f55`, GitHub Actions passed the full bridge
  suites on Windows and Linux, Android lint/unit/replay/APK and emulator jobs,
  and the Windows and Linux driver builds and tests. These are CI results, not
  local hardware tests. Follow-up tests add a fake-phone JPEG → real bridge →
  fake sidecar → driver UDP regression at two synthetic distances, checking
  wrist reconstruction and local finger translations. Check the current PR
  run for the results of those additional tests.
* Local bridge `cargo test --offline -p cardboard-bridge --lib hand_depth` was
  **blocked**: the Cargo cache lacks the `windows` crate; this environment
  cannot fetch the crates.io registry. Local Gradle tests were **blocked** by
  missing Java; a local full driver build was **blocked** by missing SteamVR
  and CMake. No physical device was available.
