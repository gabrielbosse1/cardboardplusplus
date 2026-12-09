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
   The orientation estimator consumes that filtered array: the wrist/MCP subset
   defines the base palm frame, and the finger chains contribute rotation
   evidence through the flexion-vote fusion described below.
3. `hand_orientation.rs` returns a full palm-frame quaternion in MediaPipe
   world axes plus a geometric conditioning score. `HandSlots` filters this
   quaternion on SO(3), preserving the last orientation when the palm fit is
   degenerate or missing.
4. `ovr_bones.rs` converts landmark coordinates by `(x,y,z) -> (x,-y,-z)`.
   This is a proper 180-degree rotation about X, not a reflection. The palm
   quaternion is converted by the corresponding quaternion and compared with
   the matching left/right Valve bind-palm frame. The result drives the wrist
   and metacarpal stub basis. Distal joint landmarks build the finger skeleton
   and, since the flexion-vote rework, also contribute hinge-axis evidence to
   the rigid frame (they never move the frame directly; they vote).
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
- **Selected: two-source fusion — robust palm-frame fit plus flexion-hinge
  votes from every finger.** The base frame is the robust palm fit: a plane
  through wrist + four MCPs with anatomy-based base weights and two
  fixed-size Huber IRLS reweightings, the central longitudinal axis from the
  weighted MCP centroid, the transverse direction from the weighted MCP-row
  principal axis. On top of it, every finger (thumb excluded — no hinge
  chain) contributes a *rotation vote*: the parity-folded hinge axis of each
  consecutive phalange pair is turned into a candidate frame normal against
  the palm's own forward reference, admitted only when it agrees with the
  palm's lateral/normal directions, and weight-averaged with the base frame.
  Straight fingers vote through their MCP-rooted segments, curled fingers
  through their bent phalanges, so both articulation states are evidence. A
  palm-only frame was insufficient: in a thumb-to-pinky pinch the palm plane
  is nearly unchanged while the hand rotates about the pinch axis, and a
  pinch that occludes the palm tips leaves only the finger chains to say so.
  With zero admissible votes the result is bit-identical to the palm fit, so
  the fusion can only add evidence, never replace geometry that already
  worked.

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
| 9 | Middle MCP | Highest MCP weight; central palm reference; shared forward reference for the votes. |
| 13 | Ring MCP | Plane constraint and stable index-to-ring sign reference. |
| 17 | Pinky MCP | Plane constraint with deliberately low weight. |

These five define the *base* frame. The flexion votes additionally read each
finger's MCP→PIP→DIP→tip chain (indices 1-4, 6-8, 10-12, 14-16, 18-20);
thumb CMC/MCP is not a vote source (it has no hinge chain comparable to the
four fingers). Vote landmarks never move the frame directly and remain
untouched for finger tracking and gestures.

### Flexion-vote fusion

For each finger, consecutive phalange vectors `d1`, `d2` (and `d3` at the tip)
are checked against a segment sanity window (absolute floor 4 mm, relative
bounds 5%-200% of a segment against the palm width, ceiling min(0.07, 2x
palm width)) and a bend angle in [25, 160] degrees; the hinge axis is
`d1 x d2`, folded through the row anchor `p5 - p17` so that the axial
cross-product sign is comparable across hands and mirror images (a raw
cross-product axis flips chirality — comparing it directly against palm
directions silently rejects one hand side). The vote's candidate normal is
`f_ref x axis` with `f_ref` the wrist-to-middle-MCP direction; it is admitted
only when the folded axis agrees with the palm lateral direction (>0.5) and
the candidate normal agrees with the palm normal (>0.5). Weight per vote is
`(bend1/90).min(1) + 0.5 * (bend2/90).min(1)`; votes are averaged with a
base weight of 1.0, and the fused result is only trusted when the total vote
weight reaches 0.8 (finger-only) or when mixed with the palm frame. The
reported confidence blends the vote weight ratio and the mean vote
alignment; the palm frame's conditioning score remains the fallback. Straight
fingers deliberately contribute only through their MCP-rooted segments: a
forward-direction vote was measured to shift the open-hand frame 2.19
degrees off the bind pose (splay/residual curl in the straight chain), which
would appear as a permanent runtime rest offset.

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

- source MCP points already passed through the existing 0.7 Hz joint filter;
  the quaternion stage starts at 1.4 Hz to avoid cascading that same low cutoff
  and adding unnecessary lag;
- angular speed is estimated from quaternion geodesic distance and smoothed at
  0.15 Hz; the cutoff rises by 0.30 Hz per rad/s;
- the actual interpolation fraction is reduced as geometric confidence falls.
  A fast, well-conditioned rotation therefore opens the filter instead of
  being rejected by an arbitrary per-frame angle clamp;
- invalid geometry or confidence below 0.05 does not replace the prior
  orientation. The camera loop's existing missing-hand hold/driver expiry
  remains unchanged.

For the first-order coefficient `a = 1/(1 + 1/(2π f dt))`, the 1.4 Hz rest
cutoff corresponds to roughly 0.11 s continuous-time constant at 30 Hz. The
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
- articulated fixtures: curled-finger chains that must move the frame with
  the curl, mirror-input fixtures asserting `x' = M(x), y' = -M(y), z' = M(z)`
  for the fused frame (the mirrored hand's normal flips through the palm
  plane), curl votes mirroring with the hand, abduction (side-to-side finger
  motion, hinge parallel to the palm plane) producing no rotation evidence,
  and finger chains producing zero votes outside the bend/segment windows.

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
