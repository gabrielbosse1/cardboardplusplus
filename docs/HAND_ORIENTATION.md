# Rigid hand orientation: investigation and implementation

## Scope and coordinate path

The hand orientation source is the **world-landmark array**, not image-space
landmarks. The current sidecar runs MediaPipe's hand landmark model directly
(or the MediaPipe Tasks hand landmarker fallback), returns 21 landmarks, and
rotates the direct-model world output by the tracked ROI rotation in its
`WorldLandmarkProjection` step. These are model-estimated, hand-centred
coordinates in a camera-oriented basis; they are neither an absolute camera
pose nor an independent per-landmark confidence distribution. The sidecar
currently transmits only a hand-level handedness score. Image landmarks are
used by the existing wrist position/depth path and are not used to resolve
palm orientation.

Bridge-to-driver orientation path:

1. `net/mediapipe.rs` reads the fixed 21×(x,y,z) image and world arrays.
2. `HandSlots::update` assigns a stable left/right slot and applies the existing
   per-joint One-Euro filter to the world landmarks (nominal 30 Hz timestep).
   The new orientation estimator consumes that filtered array, but only its
   wrist/MCP subset.
3. `hand_orientation.rs` returns a full palm-frame quaternion in MediaPipe
   world axes plus a geometric conditioning score. `HandSlots` filters this
   quaternion on SO(3), preserving the last orientation when the palm fit is
   degenerate or missing.
4. `ovr_bones.rs` converts landmark coordinates by `(x,y,z) -> (x,-y,-z)`.
   This is a proper 180-degree rotation about X, not a reflection. The palm
   quaternion is converted by the corresponding quaternion and compared with
   the matching left/right Valve bind-palm frame. The result drives the wrist
   and metacarpal stub basis. Distal joint landmarks still build the finger
   skeleton but are not inputs to the rigid frame.
5. `apply_head_pose` composes the latest phone head quaternion on the left of
   the (currently zero-degree) camera pitch correction. It computes the raw
   controller/device pose as `T_tracking_wrist * inverse(T_raw_wrist)`; the
   bind wrist offset/orientation is then installed exactly once. Mount
   calibration composes `P * q * R_offset`, and the bridge keeps quaternion
   sign continuity after that final composition.
6. The bridge sends the established 31-bone `0x13` packet. Driver
   `HmdDriver` parses it without changing frames or estimating orientation.
   `HandDriver` uses root pose for OpenVR `DriverPose_t`; Full submits local
   skeleton bones with the device transform already represented at root.
   Buttons/Curl retain their existing ownership, bind, and composition rules.

No wire format, position/depth calculation, calibration value, or driver-side
axis conversion was changed.

## What the previous algorithm did and why it was sensitive

Before this change, `HandSlots` made a Newell normal from the ordered ring
`[wrist, index MCP, middle MCP, ring MCP, pinky MCP]`, and used the thumb CMC
relative to wrist to choose the normal hemisphere. It smoothed that normal
separately. `ovr_bones.rs` paired it with the single wrist-to-middle-MCP vector
to construct the wrist frame. The resulting quaternion was not Euler-filtered
and the root quaternion sign was already made continuous. This matters: the
main problem was **not** Euler wraparound in the root path, nor were fingertips
directly used to calculate the root quaternion.

The weak points were instead geometric and temporal:

- A polygon normal lets every MCP contribute with geometry-dependent leverage;
  a single displaced MCP can tilt the fitted plane. The thumb CMC selected the
  hemisphere and is itself a moving thumb landmark.
- The entire second axis came from one MCP. It makes the frame sensitive to
  that joint's movement/noise and couples the inferred palm axis to MCP
  articulation/spread.
- The normal was filtered independently from the middle-MCP axis. Their
  filtered pair need not be a mutually orthogonal, single-frame observation of
  one rigid rotation. This can make a valid frame feel coupled or lagged.
- The existing joint filter runs before orientation and uses a fixed nominal
  timestep. A low-motion filtered joint can lag a fast turn; filtering a normal
  again then adds another orientation lag.
- The old plane became poorly conditioned when the MCP ring approached a line.
  Holding a normal prevented a visible flip, but did not quantify whether a
  full three-axis frame was observable.

Pure distal curling was not a direct input to that old root equation. If a
curl changes root orientation on real frames, the indirect cause is the
landmark model also moving one or more wrist/MCP predictions, or its temporal
filter—not a need to smooth fingertips. The new estimator makes the rigid
subset explicit and robust to a single proximal outlier.

Neither this algorithm nor the replacement computes yaw/pitch/roll as internal
Euler angles. Those names describe components of a chosen display convention,
not independently observable measurements. The estimator produces a
quaternion; the existing calibration UI's Euler offsets are downstream
user-defined rotations, not the hand pose solver.

## Candidate methods and selection

- **Single cross product / anatomical fixed plane:** inexpensive, but one
  vector pair can become nearly parallel and amplifies landmark errors. A
  hardcoded plane also bakes one hand shape into all users.
- **Weighted Kabsch / orthogonal Procrustes against a fixed palm template:**
  mathematically appropriate when a stable calibrated reference shape is
  available. Here MediaPipe's inferred palm geometry is hand-size and
  population dependent, the points are not measured on a rigid plate, and MCP
  splay/palm arch vary. A single fixed template would trade motion noise for
  systematic user-specific pose bias. No user calibration dataset exists.
  Scale is not needed for a frame and must not be mixed into the depth path.
- **RANSAC:** only five useful palm points are available and they are
  correlated, so minimal subsets are weak and consensus is unstable with
  occlusion. It adds no useful independent observation here.
- **Selected: robust palm-frame fit.** Fit a plane to wrist + four MCPs with
  anatomy-based base weights and two fixed-size Huber IRLS reweightings, then
  derive the central longitudinal axis from the weighted MCP centroid and the
  transverse direction from the weighted MCP-row principal axis. This uses
  all available palm constraints, rejects leverage from a single outlier, does
  not fit fingers or scale, and makes degeneracy measurable. It is a direct
  anatomical frame, not a full-hand rigid template fit.

The base weights are geometric leverage priors (wrist 1, index 1, middle
1.25, ring 1, pinky 0.25), not learned confidence values. Middle is the
central, relatively stable anchor; pinky MCP is relatively mobile. A 12 mm
Huber knee is a robust residual scale, not a claim that every hand is planar
within 12 mm. With only five correlated joints, the resulting confidence is a
conditioning score, not a statistical confidence interval.

## Frame definition, landmarks, and observability

Inputs are MediaPipe world landmarks in meters/model units. The estimator uses
only these indices:

| Index | Landmark | Role |
|---:|---|---|
| 0 | Wrist | Origin for the palm longitudinal direction; participates in the plane fit. |
| 5 | Index MCP | Plane constraint and knuckle-row direction/sign. |
| 9 | Middle MCP | Highest MCP weight; central palm reference. |
| 13 | Ring MCP | Plane constraint and stable index-to-ring sign reference. |
| 17 | Pinky MCP | Plane constraint with deliberately low weight. |

Thumb CMC/MCP, all PIP/DIP joints, and all tips are excluded from the palm
plane fit. Their landmarks remain untouched for finger tracking and gestures,
but the PIP/DIP joints of the four long fingers DO participate in the
flexion-hinge vote fusion described below: each bent chain votes a flexion
axis (the cross of its consecutive phalanges) and a palm normal recovered
through the wrist→middle-MCP reference. Votes are admitted only when they
agree with the palm frame (or the vote consensus when the palm fit failed)
in both axis and normal; an opposing sign is inadmissible, so a pinch cannot
flip the frame to the opposite side. A vote whose axis is nearly parallel to
the wrist→middle reference is rejected: its normal (the cross product) would
be ill-conditioned and its sign arbitrary. When the palm fit fails outright
and at least 0.8 of summed vote weight survives, the fingers-only frame is
emitted; otherwise the estimator returns None and the filter holds its prior.

The weighted MCP centroid minus wrist defines canonical `+Z` (wrist toward
knuckles). A weighted plane fit defines the normal; its sign is fixed from the
MCP row's anatomical order (index-to-ring), never the articulating thumb. The
normal and longitudinal vector define transverse `+X`; right-handed
orthogonalization defines `+Y` as the fitted palm normal. The estimator returns
a unit quaternion mapping this canonical palm frame to the MediaPipe landmark
basis. It contains no translation or scale. Left/right uses the appropriate
Valve bind table; the ordered MCP landmarks define the anatomical sign in both
cases.

The plane fit is a weighted covariance/PCA fit. Two Huber reweightings reduce
an isolated point's leverage. The fit is rejected when the in-plane covariance
is near-collinear, the wrist-to-centroid axis is short relative to the MCP-row
spread, the MCP row has negligible spread, or the required axes cannot be
normalized. Its
confidence combines planarity, the ratio of the smaller in-plane eigenvalue to
the larger one, and MCP-row anisotropy. It falls as geometry loses
conditioning and is not presented as a probability.

The model's world landmarks provide learned 3D hand shape and camera-oriented
coordinates, so in favorable views a palm frame is observable. From one
monocular image, absolute metric scale and arbitrary depth remain ambiguous;
occluded palm-side orientation can be model-prior dependent, and the learned
world landmarks are not independent physical measurements. If the palm
landmarks collapse or disagree, the estimator holds its last valid frame; on
first sighting it uses the known neutral bind frame rather than inferring pose
from fingers. No system can recover a unique unseen palm orientation from an
actually underdetermined observation.

## Quaternion composition and filtering

The complete frame is filtered as a unit quaternion with shortest-arc slerp.
Quaternion sign is chosen by the dot product with the previous sample (`q` and
`-q` are the same rotation); there are no independent Euler axes, wraparound,
or yaw singularity in this filter. The filter uses the same nominal 30 Hz
sample interval as the existing joint filter and confidence-aware One-Euro
logic:

- source MCP points already passed through the existing 0.7 Hz joint filter,
  but the palm plane fit amplifies correlated point noise into a few degrees
  of orientation error that the conditioning score cannot see (a noisy palm
  is still well-conditioned). The quaternion stage therefore rests at a low
  0.5 Hz cutoff: a still hand is filtered hard (~0.32 s constant), and the
  speed term below opens the gain for real turns;
- angular speed is estimated from quaternion geodesic distance and smoothed at
  0.15 Hz; the cutoff rises by 0.30 Hz per rad/s;
- the actual interpolation fraction is reduced as geometric confidence falls.
  A fast, well-conditioned rotation therefore opens the filter instead of
  being rejected by an arbitrary per-frame angle clamp;
- invalid geometry or confidence below 0.05 does not replace the prior
  orientation. The camera loop's existing missing-hand hold/driver expiry
  remains unchanged.

For the first-order coefficient `a = 1/(1 + 1/(2π f dt))`, the 0.5 Hz rest
cutoff corresponds to roughly 0.32 s continuous-time constant at 30 Hz. The
input-joint filter remains in series, so actual total latency is greater and
must be measured on-device. The speed-adaptive branch reduces lag on genuine
rapid turns. These are principled starting values aligned with the already
filtered source geometry, not claims of measured hardware optimum.

## Validation added

Synthetic tests cover:

- independent pure rotations about X/Y/Z and compound rotations, comparing
  recovered SO(3) quaternions to known inputs;
- distal finger curl/spread/pinch perturbations while the palm subset is held
  fixed (exactly zero change by construction), including thumb motion;
- pinky MCP perturbation and a single large pinky outlier, with bounded
  unintended rotation;
- collinear/invalid palm geometry rejection;
- quaternion antipodes/sign changes and shortest-path filtering;
- confidence-dependent gain and increased gain for high angular velocity;
- bind-frame identity, MediaPipe↔OpenVR conversion, multiplication order, and
  finger-articulation isolation at the actual Valve wrist bone;
- a comparative legacy-vs-new pinky-MCP perturbation test;
- the synthetic rig scenarios in `hand_synth.rs`: still-hand stability under
  noise, pinch without frame flip or step, palm-away pinch (the field report:
  a middle-finger pinch with the palm facing away must not emit a 180° flip),
  whole-hand rotation tracking, curl monotonicity and rest stability, and
  depth-anchor stability.

These are deterministic mathematical/synthetic tests. They do not establish
real-camera error, actual fps-dependent latency, or performance through
occlusion. The existing controller/depth tests and wire/driver tests remain
necessary to run in a Rust/C++/Android build environment.

## References and assumptions

- MediaPipe Hands describes 21 image landmarks and hand-centred world
  landmarks: <https://mediapipe.readthedocs.io/en/latest/solutions/hands.html>.
  The shipped sidecar's direct-model `WorldLandmarkProjection` code and current
  fallback Tasks implementation are the concrete transformations used here.
- Kabsch, W. (1976), “A solution for the best rotation to relate two sets of
  vectors,” *Acta Crystallographica A* 32, 922–923. This is the rigid
  least-squares alternative considered; a reference template would be needed
  for its use here.
- Horn, B. K. P. (1987), “Closed-form solution of absolute orientation using
  unit quaternions,” *Journal of the Optical Society of America A* 4(4),
  629–642. Relevant to rigid point-set alignment; not used as an excuse to fit
  articulated points.
- The existing depth investigation (`docs/HAND_DEPTH.md`) documents the
  sidecar's model-scale and camera-intrinsic limitations, including why these
  landmarks are not calibrated metric measurements.

No hardware test or real-world accuracy claim is made.
