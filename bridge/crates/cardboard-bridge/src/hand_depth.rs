//! Approximate wrist depth from existing MediaPipe image and model landmarks.
//!
//! The model's learned hand size and the legacy camera FOV are *priors*, not
//! measurements. No value returned here should be called calibrated depth.
//! Palm pairs give candidate depths; anatomical reach bounds, finger-curl
//! plausibility, a full-hand reprojection check and a model-scale plausibility
//! check decide whether one is kept.
use crate::net::mediapipe::Landmark;

/// A wrist seen by the head-mounted camera cannot be farther than a fully
/// extended arm: shoulder-to-wrist is about 0.60 m for an adult mean and about
/// 0.68 m at the 95th percentile, the head sits about 0.18 m above the shoulder
/// joint, and the hand adds a little more reach, so 0.80 m bounds the estimate
/// with margin. Closer than 0.12 m the hand is blurred or clipped by the lens.
pub const MIN_WRIST_DEPTH: f32 = 0.12;
pub const MAX_WRIST_DEPTH: f32 = 0.80;

/// sin(20 deg): the most a finger joint may bend against the frame's natural
/// curl direction before its MCP is distrusted. Anatomically the limit is a
/// few degrees, but MediaPipe's world shape carries 10-15 deg of per-joint
/// noise on real frames, so a 5 deg gate would veto normal hands.
const SIN_CURL_TOLERANCE: f32 = 0.342;

/// Intrinsics normalized to the actual inference JPEG dimensions. The default
/// preserves the pre-existing bridge FOV/principal-point assumptions.
#[derive(Clone, Copy)]
pub struct Intrinsics { pub fx: f32, pub fy: f32, pub cx: f32, pub cy: f32 }
impl Intrinsics {
    pub const LEGACY: Self = Self { fx: 1.0 / (2.0 * 0.839), fy: 1.0 / (2.0 * 0.58), cx: 0.5, cy: 0.55 };
    fn valid(self) -> bool {
        [self.fx, self.fy, self.cx, self.cy].iter().all(|x| x.is_finite()) && self.fx > 0.0 && self.fy > 0.0
    }
    pub fn wrist_openvr(self, wrist: Landmark, depth: f32) -> [f32; 3] {
        [(wrist.x - self.cx) * depth / self.fx, -(wrist.y - self.cy) * depth / self.fy, -depth]
    }
}

fn sub(a: Landmark, b: Landmark) -> [f32; 3] { [a.x - b.x, a.y - b.y, a.z - b.z] }
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Finger chains (MCP, PIP, DIP, TIP). The thumb is skipped: its joints have a
/// different kinematics and naturally extend past straight.
const FINGERS: [(usize, usize, usize, usize); 4] =
    [(5, 6, 7, 8), (9, 10, 11, 12), (13, 14, 15, 16), (17, 18, 19, 20)];

/// Palm landmarks used as depth evidence: the wrist and the four MCPs. They
/// move least with articulation. The ring MCP is included so that one
/// distrusted or edge-on knuckle still leaves enough pairs for a majority.
const PALM_IDS: [usize; 5] = [0, 5, 9, 13, 17];

/// Largest median reprojection residual (normalized image units) at which a
/// depth is still reported. A real frame sits near 0.04-0.07; far above that
/// the image and the model shape describe different hands, so no depth is
/// better than a confident wrong one.
const MAX_MEDIAN_RESIDUAL: f32 = 0.15;

/// Largest palm-only median residual that still counts as a real hand. The
/// palm is rigid, so a real hand keeps this small in any finger pose; a
/// detector false positive cannot explain its own palm at a reachable depth.
const MAX_PALM_RESIDUAL: f32 = 0.12;

/// Band for the model-scale consistency check (see `model_scale_plausible`).
/// A real frame's world palm width sits within roughly half a decade of the
/// palm width the image implies at the candidate depth. The band is wide on
/// purpose: it only rejects frames where the hand is physically large yet
/// appears tiny (or the reverse), which is the signature of a collapsed
/// model shape or a detector false positive — the frames that make the depth
/// teleport.
const MODEL_SCALE_RATIO: (f32, f32) = (0.30, 3.5);

/// Anthropometric bounds on the model's rigid geometry (meters): palm width
/// (index-to-pinky MCP), palm length (wrist to middle MCP), and every rigid
/// bone segment. World landmarks are a learned prior whose per-frame scale
/// jitters far outside human range; because scale and depth are interchangeable
/// in the reprojection fit, an impossible shape would produce a confident wrong
/// depth. A shape outside these bounds yields no measurement, so the filter
/// keeps the last good depth instead. Bounds are deliberately wider than any
/// recorded live frame while still rejecting collapsed or exploded geometry.
const MIN_PALM_WIDTH: f32 = 0.015;
const MAX_PALM_WIDTH: f32 = 0.16;
const MIN_PALM_LENGTH: f32 = 0.03;
const MAX_PALM_LENGTH: f32 = 0.16;
/// Segment bounds in absolute meters and as a ratio of the palm width. The
/// absolute floor also drops collapsed (occluded) joints whose landmarks
/// coincide; the relative bounds catch a palm row that collapsed or exploded
/// against otherwise normal finger bones.
const MIN_SEGMENT_M: f32 = 0.004;
const MAX_SEGMENT_M: f32 = 0.12;
const MIN_SEGMENT_RATIO: f32 = 0.05;
const MAX_SEGMENT_RATIO: f32 = 3.0;
/// Rigid bone segments of the four finger chains (the thumb chain is left
/// out: it self-occludes constantly and MediaPipe interpolates it when
/// hidden, so it is size evidence of last resort, not a gate). Finger bone
/// lengths do not change with curl, so they are valid size evidence in any
/// pose, unlike wrist-to-tip distances which fold into the palm in a fist.
const RIGID_SEGMENTS: [(usize, usize); 12] = [
    (5, 6), (6, 7), (7, 8),
    (9, 10), (10, 11), (11, 12),
    (13, 14), (14, 15), (15, 16),
    (17, 18), (18, 19), (19, 20),
];
/// Finger bones that must be plausible. A single collapsed chain (a fingertip
/// parked on the previous joint while occluded, a fist) is a routine model
/// artifact that must not cost the palm its depth; a hand whose bones have
/// mostly vanished has no usable shape prior at all.
const MIN_PLAUSIBLE_SEGMENTS: usize = 9;

/// True when the world shape's rigid dimensions are within human range.
/// Checked before any pair votes, so an impossible shape can never seed or
/// refine a depth.
fn plausible_shape(world: &[Landmark; 21]) -> bool {
    let dist = |a: usize, b: usize| {
        let (p, q) = (world[a], world[b]);
        [(p.x - q.x), (p.y - q.y), (p.z - q.z)]
            .iter()
            .map(|v| v * v)
            .sum::<f32>()
            .sqrt()
    };
    let width = dist(5, 17);
    let length = dist(0, 9);
    if !(MIN_PALM_WIDTH..=MAX_PALM_WIDTH).contains(&width)
        || !(MIN_PALM_LENGTH..=MAX_PALM_LENGTH).contains(&length)
    {
        return false;
    }
    let ratio_ok = |len: f32| {
        len >= MIN_SEGMENT_M
            && len <= MAX_SEGMENT_M
            && len >= MIN_SEGMENT_RATIO * width
            && len <= MAX_SEGMENT_RATIO * width
    };
    let plausible = RIGID_SEGMENTS
        .iter()
        .filter(|&&(a, b)| {
            let len = dist(a, b);
            len.is_finite() && ratio_ok(len)
        })
        .count();
    plausible >= MIN_PLAUSIBLE_SEGMENTS
}

/// Huber scale bounds for the full-hand fit, in normalized image units. The
/// scale comes from the frame's own median residual: a clean frame keeps every
/// landmark quadratic, an inconsistent one downweights the minority instead of
/// letting it drag the depth.
const MIN_HUBER_SCALE: f32 = 0.01;
const MAX_HUBER_SCALE: f32 = 0.04;

/// Marks the MCP of each finger whose model shape hyperextends at PIP or DIP.
///
/// A real finger bends only one way, so the signed bend `dot(cross(f, u), row)`
/// has the same sign for every finger of a hand in one frame, whichever hand it
/// is or how it is turned. Both hands therefore agree with the frame's majority
/// sign; a joint bending the other way by more than 5 degrees is impossible
/// geometry and its MCP is not trusted for depth. Frames with no clear majority
/// flag nothing.
fn hyperextended_mcps(world: &[Landmark; 21]) -> [bool; 21] {
    let mut bad = [false; 21];
    let row = sub(world[17], world[5]);
    let row_len = dot(row, row).sqrt();
    if row_len < 1e-9 { return bad; }
    let row = [row[0] / row_len, row[1] / row_len, row[2] / row_len];
    let mut bends = [(0usize, 0f32); 8];
    let mut n = 0;
    for (mcp, pip, dip, tip) in FINGERS {
        for (a, b, c) in [(mcp, pip, dip), (pip, dip, tip)] {
            let f = sub(world[b], world[a]);
            let u = sub(world[c], world[b]);
            let norm = (dot(f, f) * dot(u, u)).sqrt();
            if norm < 1e-12 { continue; }
            bends[n] = (mcp, dot(cross(f, u), row) / norm);
            n += 1;
        }
    }
    // The frame's natural curl sign is the median bend's sign: a single
    // impossible finger must not outvote a whole normal hand.
    let mut all: Vec<f32> = bends[..n].iter().map(|b| b.1).collect();
    all.sort_unstable_by(|a, b| a.total_cmp(b));
    let majority = match all.get(all.len() / 2) {
        Some(m) if *m > 0.0 => 1.0,
        Some(m) if *m < 0.0 => -1.0,
        _ => return bad,
    };
    for &(mcp, s) in &bends[..n] {
        if s * majority < -SIN_CURL_TOLERANCE { bad[mcp] = true; }
    }
    bad
}

/// Infer the wrist's optical-axis depth by fitting perspective projections of
/// the palm. World landmarks are a learned, hand-centered 3D shape, not a
/// per-user measurement. Their z differences correct foreshortening and
/// perspective; using image-landmark z as absolute depth would be incorrect.
/// Palm pairs give a weighted median; the depth is then refined by minimizing
/// the full-hand reprojection residual and bounded by human reach. Fingers
/// participate only through that residual, so articulation helps the fit
/// instead of biasing it.
///
/// After the fit, a model-scale check rejects frames whose world palm width
/// cannot be reconciled with the image palm span at the candidate depth (the
/// hand-sized-but-image-tiny signature of a collapsing model shape), and a
/// cross-finger anatomy check rejects internally inconsistent hand shapes.
/// A rejected frame reports None, which makes the depth filter hold the last
/// good depth instead of teleporting the anchor.
pub fn estimate(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics) -> Option<f32> {
    if !plausible_shape(world) { return None; }
    let z0 = palm_depth(image, world, k)?;
    let z = refine(image, world, k, z0);
    // The pair median only seeds the fit; the robust full-hand optimum decides.
    // Disagreement between them is expected when one landmark group is wrong,
    // so the residual below, not the distance from the seed, is the test.
    if median_reprojection_error(image, world, k, z) > MAX_MEDIAN_RESIDUAL { return None; }
    if !model_scale_plausible(image, world, k, z) { return None; }
    if let Some(shape) = crate::hand_geometry::measure(world) {
        if !shape.plausible { return None; }
    }
    Some(z)
}

/// True when the frame's model-space hand size is consistent with its image
/// space at depth `z`. The world palm vector (index MCP to pinky MCP) is
/// projected through the pinhole model at depth `z` and its image span is
/// compared with the observed image span. This is foreshortening-aware: a
/// palm turned edge-on projects short in x but stretches in y, and the
/// projection reproduces both. A frame whose world hand is physically large
/// while its image span stays tiny can only be consistent at a far depth;
/// that is the signature of a collapsing model shape or a false positive,
/// and trusting its depth makes the wrist teleport. When either side is
/// degenerate the check is skipped: a partial frame must not lose its depth.
fn model_scale_plausible(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics, z: f32) -> bool {
    // A clipped or non-finite palm endpoint is dropped from the pair set in
    // palm_depth for the same reason: the span it produces is meaningless.
    let clipped = |p: &Landmark| !p.x.is_finite() || !p.y.is_finite() || p.x <= 0.01 || p.x >= 0.99 || p.y <= 0.01 || p.y >= 0.99;
    if clipped(&image[5]) || clipped(&image[17]) { return true; }
    let observed = {
        let dx = image[17].x - image[5].x;
        let dy = image[17].y - image[5].y;
        (dx * dx + dy * dy).sqrt()
    };
    let world_palm = sub(world[17], world[5]);
    if !(observed.is_finite() && world_palm.iter().all(|v| v.is_finite())) || observed < 1e-4 {
        return true;
    }
    // Project both MCP endpoints through the pinhole at their own depths,
    // anchored at the wrist image position (the same convention the
    // reprojection checks use). The hand is small against the reach, so the
    // wrist-depth approximation z is the reference.
    let r0 = [(image[0].x - k.cx) / k.fx, (image[0].y - k.cy) / k.fy];
    let proj = |p: &Landmark| -> Option<[f32; 2]> {
        let zc = z + p.z - world[0].z;
        if zc <= 0.05 { return None; }
        Some([k.cx + k.fx * (r0[0] + (p.x - world[0].x)) / zc,
              k.cy + k.fy * (r0[1] + (p.y - world[0].y)) / zc])
    };
    let (Some(a), Some(b)) = (proj(&world[5]), proj(&world[17])) else { return true; };
    let predicted = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
    if !predicted.is_finite() || predicted < 1e-4 { return true; }
    let ratio = observed / predicted;
    (MODEL_SCALE_RATIO.0..=MODEL_SCALE_RATIO.1).contains(&ratio)
}

/// Palm-only depth with a palm reprojection check.
///
/// This is the "is this hand real" test: the palm is the rigid part, so a real
/// hand keeps it consistent in any finger pose (a pinch included), while a
/// detector false positive cannot explain its own palm at a reachable depth.
/// It is deliberately independent of the articulated fingers.
pub fn palm_depth(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics) -> Option<f32> {
    if !k.valid() { return None; }
    let suspect = hyperextended_mcps(world);
    if ![image[0].x, image[0].y, world[0].x, world[0].y, world[0].z].iter().all(|v| v.is_finite()) {
        return None;
    }
    // A clipped or non-finite MCP is not a trustworthy size measurement, so
    // it is dropped from the pair set rather than vetoing the frame. A hand
    // entering from the image edge is normal, and the wrist is the anchor ray
    // even when it is just outside the image (MediaPipe extrapolates it);
    // the palm residual below judges whether the result is usable.
    let mut ids = [0usize; 5];
    let mut n_ids = 1;
    for id in PALM_IDS[1..].iter().copied() {
        let p = image[id]; let w = world[id];
        if suspect[id] || ![p.x, p.y, w.x, w.y, w.z].iter().all(|v| v.is_finite()) { continue; }
        if p.x <= 0.01 || p.x >= 0.99 || p.y <= 0.01 || p.y >= 0.99 { continue; }
        ids[n_ids] = id; n_ids += 1;
    }
    let wrist = world[0];
    let mut candidates = [(0.0f32, 0.0f32); 10];
    let mut count = 0;
    for a in 0..n_ids { for b in a + 1..n_ids {
        let i = ids[a]; let j = ids[b];
        let dx = world[i].x - world[j].x;
        let dy = world[i].y - world[j].y;
        let dz = world[i].z - world[j].z;
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        // Reject near-edge-on segments; dividing by a tiny projection is unstable.
        if !(0.015..=0.16).contains(&len) || (dx * dx + dy * dy).sqrt() < 0.35 * len { continue; }
        let ri = [(image[i].x - k.cx) / k.fx, (image[i].y - k.cy) / k.fy];
        let rj = [(image[j].x - k.cx) / k.fx, (image[j].y - k.cy) / k.fy];
        let dr = [ri[0] - rj[0], ri[1] - rj[1]];
        let dz_i = world[i].z - wrist.z; let dz_j = world[j].z - wrist.z;
        let d = [dx - ri[0] * dz_i + rj[0] * dz_j, dy - ri[1] * dz_i + rj[1] * dz_j];
        let denom = dr[0] * dr[0] + dr[1] * dr[1];
        if denom < 0.000025 { continue; }
        let z = (dr[0] * d[0] + dr[1] * d[1]) / denom;
        if z.is_finite() {
            // The reach bound is a hard limit, not a rejection reason: clamp
            // first, then judge the geometry at the clamped depth.
            let z = z.clamp(MIN_WRIST_DEPTH, MAX_WRIST_DEPTH);
            let err = ((d[0] - z * dr[0]).powi(2) + (d[1] - z * dr[1]).powi(2)).sqrt();
            if err < 0.3 * len {
                // A pair's depth variance grows with the inverse square of its
                // image separation, so |dr|^2 is its information weight.
                candidates[count] = (z, denom);
                count += 1;
            }
        }
    }}
    let z0 = consensus(&mut candidates[..count])?;
    if palm_residual(image, world, k, z0, &ids[..n_ids]) > MAX_PALM_RESIDUAL { return None; }
    Some(z0)
}

/// Median reprojection error over the given landmark ids at depth `z`.
fn palm_residual(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics, z: f32, ids: &[usize]) -> f32 {
    let r = [(image[0].x - k.cx) / k.fx, (image[0].y - k.cy) / k.fy];
    let w0 = world[0];
    let mut errs: Vec<f32> = ids.iter().filter_map(|&i| {
        let off = sub(world[i], w0);
        let zc = z + off[2];
        if zc <= 0.05 { return None; }
        let u = k.cx + k.fx * (r[0] * z + off[0]) / zc;
        let v = k.cy + k.fy * (r[1] * z + off[1]) / zc;
        let e = ((u - image[i].x).powi(2) + (v - image[i].y).powi(2)).sqrt();
        e.is_finite().then_some(e)
    }).collect();
    if errs.is_empty() { return f32::INFINITY; }
    errs.sort_unstable_by(|a, b| a.total_cmp(b));
    errs[errs.len() / 2]
}

/// Robust full-hand fit of the wrist depth.
///
/// Minimizes a Huber loss over the 21 reprojection residuals. Every landmark is
/// allowed to vote, because the fingers carry most of the depth information
/// (their lateral offsets are what foreshortening changes), but a landmark the
/// model got wrong only contributes linearly instead of dragging the optimum.
/// The scale is the frame's own median residual at the palm seed, clamped: a
/// clean frame stays fully quadratic, an inconsistent one is treated as such.
///
/// A coarse scan of the reach makes the result independent of the seed, then a
/// golden-section search resolves the minimum. The loss is not convex in `z`
/// (each landmark's error is a hyperbola), so the scan is what keeps a wrong
/// seed from selecting the wrong basin.
fn refine(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics, z0: f32) -> f32 {
    let scale = median_reprojection_error(image, world, k, z0).clamp(MIN_HUBER_SCALE, MAX_HUBER_SCALE);
    const STEPS: usize = 24;
    let span = MAX_WRIST_DEPTH - MIN_WRIST_DEPTH;
    let step = span / STEPS as f32;
    let mut best = (f32::INFINITY, z0);
    for n in 0..=STEPS {
        let z = MIN_WRIST_DEPTH + span * n as f32 / STEPS as f32;
        let e = huber_loss(image, world, k, z, scale);
        if e < best.0 { best = (e, z); }
    }
    // Golden section on [best - step, best + step] inside the reach.
    let (mut lo, mut hi) = ((best.1 - step).max(MIN_WRIST_DEPTH), (best.1 + step).min(MAX_WRIST_DEPTH));
    let phi = (5.0f32.sqrt() - 1.0) / 2.0;
    let mut c = hi - phi * (hi - lo);
    let mut d = lo + phi * (hi - lo);
    let mut fc = huber_loss(image, world, k, c, scale);
    let mut fd = huber_loss(image, world, k, d, scale);
    for _ in 0..24 {
        if fc < fd {
            hi = d; d = c; fd = fc;
            c = hi - phi * (hi - lo);
            fc = huber_loss(image, world, k, c, scale);
        } else {
            lo = c; c = d; fc = fd;
            d = lo + phi * (hi - lo);
            fd = huber_loss(image, world, k, d, scale);
        }
    }
    let z = 0.5 * (lo + hi);
    if best.0.is_finite() && huber_loss(image, world, k, z, scale) < best.0 { z } else { best.1 }
}

/// Huber loss of the full-hand reprojection residuals at depth `z`.
fn huber_loss(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics, z: f32, scale: f32) -> f32 {
    let r = [(image[0].x - k.cx) / k.fx, (image[0].y - k.cy) / k.fy];
    let w0 = world[0];
    let mut sum = 0.0;
    for i in 0..21 {
        let off = sub(world[i], w0);
        let zc = z + off[2];
        if zc <= 0.05 { return f32::INFINITY; }
        let u = k.cx + k.fx * (r[0] * z + off[0]) / zc;
        let v = k.cy + k.fy * (r[1] * z + off[1]) / zc;
        let e = ((u - image[i].x).powi(2) + (v - image[i].y).powi(2)).sqrt();
        if !e.is_finite() { return f32::INFINITY; }
        let a = e / scale;
        sum += if a <= 1.0 { 0.5 * a * a } else { a - 0.5 };
    }
    sum
}

/// Weighted median with a support test. Pair weights are their image-space
/// information, so a short segment seen nearly edge-on cannot decide the
/// depth. A strict weighted majority is essential: when the palm's landmarks
/// disagree in two groups, one corrupted group can agree with itself while the
/// other agrees on the true depth. Do not choose either when evidence splits
/// evenly.
fn consensus(candidates: &mut [(f32, f32)]) -> Option<f32> {
    if candidates.len() < 3 { return None; }
    candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let total: f32 = candidates.iter().map(|c| c.1).sum();
    if !(total > 0.0) { return None; }
    let mut acc = 0.0;
    let mut median = candidates[candidates.len() - 1].0;
    for &(z, w) in candidates.iter() {
        acc += w;
        if acc >= 0.5 * total { median = z; break; }
    }
    let support: f32 = candidates.iter().filter(|c| (c.0 - median).abs() <= 0.25 * median).map(|c| c.1).sum();
    if support <= 0.5 * total { return None; }
    Some(median)
}

/// Median normalized distance between the observed image landmarks and the
/// projection of the model shape at depth `z`. Articulation is allowed: the
/// model is the same frame's shape, so a correct depth predicts the fingers
/// too. A median keeps one occluded or clipped landmark from deciding.
fn median_reprojection_error(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics, z: f32) -> f32 {
    let r = [(image[0].x - k.cx) / k.fx, (image[0].y - k.cy) / k.fy];
    let w0 = world[0];
    let mut errs = [0.0f32; 21];
    let mut n = 0;
    for i in 0..21 {
        let off = sub(world[i], w0);
        let zc = z + off[2];
        if zc <= 0.05 { continue; }
        let u = k.cx + k.fx * (r[0] * z + off[0]) / zc;
        let v = k.cy + k.fy * (r[1] * z + off[1]) / zc;
        let e = ((u - image[i].x).powi(2) + (v - image[i].y).powi(2)).sqrt();
        if e.is_finite() { errs[n] = e; n += 1; }
    }
    if n == 0 { return f32::INFINITY; }
    errs[..n].sort_unstable_by(|a, b| a.total_cmp(b));
    errs[n / 2]
}

/// Aspect-corrected bounding-box area of the hand in normalized image units
/// (x scaled by the frame aspect, matching the ray convention elsewhere).
/// Landmarks outside the frame are skipped: a hand entering from an edge
/// keeps the area of its visible part, while a heavily clipped hand (fewer
/// than 12 of 21 landmarks visible) reports None so its truncated area can
/// never gate a depth decision.
pub fn image_area(image: &[Landmark; 21], aspect: f32) -> Option<f32> {
    if !aspect.is_finite() || aspect <= 0.0 { return None; }
    let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut inside = 0;
    for p in image.iter() {
        if !p.x.is_finite() || !p.y.is_finite() { return None; }
        if p.x < 0.0 || p.x > 1.0 || p.y < 0.0 || p.y > 1.0 { continue; }
        inside += 1;
        let x = aspect * p.x;
        min_x = min_x.min(x); max_x = max_x.max(x);
        min_y = min_y.min(p.y); max_y = max_y.max(p.y);
    }
    if inside < 12 { return None; }
    let area = (max_x - min_x) * (max_y - min_y);
    (area.is_finite() && area > 0.0).then_some(area)
}

/// Whether the observed image area agrees with what a depth jump would
/// demand. The projected hand area scales with `1/Z²`, so a candidate depth
/// implies an area ratio `(Z_ref / Z)²` against the last accepted frame; the
/// observed ratio must land within a factor of [`AREA_SLACK`] of it. Slack
/// absorbs rotation and perspective between frames. A jump with no area
/// opinion (clipped hand, no reference) is not vetoed here: persistence alone
/// still applies. This is what stops a world-shape scale collapse (image
/// unchanged, fitted depth racing to the near bound) from teleporting the
/// controller while a genuine approach, whose image area really does grow,
/// passes.
const AREA_SLACK: f32 = 2.5;
/// A jump this large in relative terms needs corroboration over several
/// frames instead of being followed immediately.
const JUMP_REL: f32 = 0.20;
/// Frames of self-consistent evidence a jump of relative size `rel` needs
/// before it is followed: small jumps one frame, a collapse to the near bound
/// (rel 0.76) six.
fn jump_frames(rel: f32) -> u32 {
    ((rel / 0.15).ceil() as u32).clamp(1, 6)
}

fn area_corroborates(reference: Option<(f32, f32)>, candidate: f32, area: Option<f32>) -> bool {
    let Some((z_ref, a_ref)) = reference.filter(|(z, a)| *z > 0.0 && *a > 0.0) else { return true; };
    let Some(observed_area) = area.filter(|a| *a > 0.0) else { return true; };
    let demanded = (z_ref / candidate).powi(2);
    if (1.0 / 1.6..=1.6).contains(&demanded) { return true; }
    let observed = observed_area / a_ref;
    (observed >= demanded / AREA_SLACK) && (observed <= demanded * AREA_SLACK)
}

/// Per-slot frame-rate independent low-pass, motion gate and jump
/// corroborator.
///
/// A rejected measurement holds the last good depth for [`HOLD_S`] seconds,
/// then eases toward the nominal depth with a slow constant. A momentary
/// estimate failure (a gesture, an edge-on palm) must not move the hand; a
/// hand that stays geometrically invalid for long still cannot freeze the
/// anchor forever.
///
/// A measurement that disagrees with the held value by more than `JUMP_REL`
/// is a jump candidate: it is followed only after [`jump_frames`] consecutive
/// frames agree with each other AND the image area changed the way the jump
/// demands (`area_corroborates`). Until then the filter keeps the older
/// depth, which is what a one-frame shape collapse (palm on a desk, hand
/// occluded by a mouse) must not do to the controller.
#[derive(Default)]
pub struct DepthFilter {
    value: Option<f32>,
    last: Option<f64>,
    last_good: Option<f64>,
    /// Jump under corroboration: (candidate, consecutive agreeing frames).
    pending: Option<(f32, u32)>,
    /// (depth, image area) of the last accepted measurement; the area check
    /// measures candidate jumps against it.
    reference: Option<(f32, f32)>,
}
impl DepthFilter {
    pub fn update(&mut self, measurement: Option<f32>, now: f64, area: Option<f32>) -> f32 {
        const FALLBACK: f32 = 0.50;
        const HOLD_S: f64 = 1.5;
        const TAU_INVALID: f32 = 1.2;
        let measurement = measurement.filter(|z| z.is_finite() && (MIN_WRIST_DEPTH..=MAX_WRIST_DEPTH).contains(z));
        if !now.is_finite() { *self = Self::default(); return FALLBACK; }
        let dt = self.last.map(|t| now - t).unwrap_or(1.0);
        if dt <= 0.0 || dt > 0.4 {
            self.value = None; self.last_good = None;
            self.pending = None; self.reference = None;
        }
        self.last = Some(now);
        if measurement.is_some() { self.last_good = Some(now); }
        // Resolve the measurement against the held value: follow it directly
        // when it is close, hold the older depth while a large disagreement
        // gathers frame-to-frame and image-area corroboration.
        let mut accepted = false;
        let target = match measurement {
            Some(m) => match self.value {
                None => { accepted = true; m }
                Some(cur) => {
                    let rel = (m - cur).abs() / cur.max(1e-6);
                    if rel <= JUMP_REL {
                        self.pending = None;
                        accepted = true;
                        m
                    } else if !area_corroborates(self.reference, m, area) {
                        self.pending = None;
                        cur
                    } else {
                        let streak = match self.pending {
                            Some((p, s)) if (m - p).abs() <= 0.15 * p.max(m) => s + 1,
                            _ => 1,
                        };
                        if streak >= jump_frames(rel) {
                            // Keep the streak alive after acceptance so a
                            // sustained move continues to be followed frame
                            // by frame instead of re-earning corroboration
                            // while the rate limiter creeps toward it.
                            self.pending = Some((m, streak));
                            accepted = true;
                            m
                        } else {
                            self.pending = Some((m, streak));
                            cur
                        }
                    }
                }
            },
            None => {
                self.pending = None;
                if self.last_good.map_or(false, |t| now - t < HOLD_S) { self.value.unwrap_or(FALLBACK) } else { FALLBACK }
            }
        };
        if accepted {
            if let Some(m) = measurement { self.reference = Some((m, area.unwrap_or(0.0))); }
        }
        let next = match self.value {
            None => target,
            Some(old) => {
                let dt = (dt as f32).clamp(0.0, 0.4);
                let limited = if measurement.is_some() && accepted { target.clamp(old - 3.0 * dt, old + 3.0 * dt) } else { target };
                let tau = if measurement.is_some() && accepted { 0.08 } else { TAU_INVALID };
                old + (limited - old) * (1.0 - (-dt / tau).exp())
            }
        };
        let next = next.clamp(MIN_WRIST_DEPTH, MAX_WRIST_DEPTH);
        self.value = Some(next); next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(p: [f32; 3], k: Intrinsics, z: f32, wrist: [f32; 3]) -> (Landmark, Landmark) {
        let world = Landmark { x: p[0], y: p[1], z: p[2] };
        let zc = z + p[2];
        let image = Landmark { x: k.cx + k.fx * (wrist[0] + p[0]) / zc, y: k.cy + k.fy * (wrist[1] + p[1]) / zc, z: 0.0 };
        (image, world)
    }

    /// Local hand shape with an open palm and a slight natural curl.
    fn open_local() -> [[f32; 3]; 21] {
        let mut local = [[0.0f32; 3]; 21];
        let mcp = [[-0.035, -0.065, 0.0], [0.0, -0.075, 0.0], [0.018, -0.072, 0.0], [0.035, -0.055, 0.0]];
        for (f, m) in FINGERS.iter().zip(mcp) {
            local[f.0] = m;
            for (j, (len, curl)) in [(0.030f32, -0.004f32), (0.022, -0.006), (0.018, -0.008)].iter().enumerate() {
                let prev = local[[f.0, f.1, f.2][j]];
                local[[f.1, f.2, f.3][j]] = [prev[0], prev[1] - len, prev[2] + curl];
            }
        }
        local[1] = [-0.030, -0.015, -0.010]; local[2] = [-0.045, -0.030, -0.015];
        local[3] = [-0.055, -0.045, -0.018]; local[4] = [-0.060, -0.060, -0.020];
        local
    }

    /// Folds a finger chain toward the palm: each segment after a joint turns
    /// around the x axis by the given degrees, hinging at that joint.
    fn curl(local: &mut [[f32; 3]; 21], chain: [usize; 4], angles: [f32; 3]) {
        let mut pivot = chain[0];
        for (seg, deg) in angles.iter().enumerate() {
            let a = deg.to_radians();
            let (s, c) = (a.sin(), a.cos());
            let p = local[pivot];
            for j in (chain[seg] + 1)..=chain[3] {
                let d = [local[j][0] - p[0], local[j][1] - p[1], local[j][2] - p[2]];
                local[j] = [p[0] + d[0], p[1] + c * d[1] - s * d[2], p[2] + s * d[1] + c * d[2]];
            }
            pivot = chain[seg];
        }
    }

    /// Projects a local shape exactly: image and world are the same geometry,
    /// so any estimator error here is math, not landmark noise.
    fn render(local: &[[f32; 3]; 21], z: f32, tilt: f32, scale: f32, k: Intrinsics) -> ([Landmark; 21], [Landmark; 21]) {
        let wrist_world = [0.03f32, -0.02, 0.0];
        let (c, s) = (tilt.cos(), tilt.sin());
        let mut image = [Landmark::default(); 21];
        let mut world = image;
        for i in 0..21 {
            let p = [local[i][0] * scale, local[i][1] * scale, local[i][2] * scale];
            let rotated = [p[0] * c + p[2] * s, p[1], -p[0] * s + p[2] * c];
            let (im, w) = project(rotated, k, z, wrist_world);
            image[i] = im; world[i] = w;
        }
        (image, world)
    }

    /// A full 21-landmark hand (open palm, slight natural curl) seen at depth
    /// `z`, optionally tilted about the vertical axis and uniformly scaled.
    fn fixture(z: f32, tilt: f32, scale: f32, k: Intrinsics) -> ([Landmark; 21], [Landmark; 21]) {
        render(&open_local(), z, tilt, scale, k)
    }



    #[test] fn perspective_and_tilt() {
        let k = Intrinsics::LEGACY;
        for z in [0.2, 0.35, 0.5, 0.7] { for tilt in [0.0, 0.6, 1.1, 1.4] {
            let (im, w) = fixture(z, tilt, 1.0, k);
            let out = estimate(&im, &w, k).unwrap();
            assert!((out - z).abs() < 1e-3, "{z} {tilt} {out}");
        }}
    }

    #[test] fn off_axis_projections_and_compound_rotations() {
        let k = Intrinsics { fx: 0.72, fy: 1.08, cx: 0.43, cy: 0.48 };
        for depth in [0.25f32, 0.4, 0.6] { for angle in [-0.65f32, 0.0, 0.65] {
            let (im, w) = fixture(depth, angle, 1.0, k);
            let result = estimate(&im, &w, k).unwrap();
            assert!((result - depth).abs() < 1e-3, "depth {depth}, angle {angle}: {result}");
        }}
    }

    #[test] fn scale_ambiguity_and_intrinsics() {
        let k = Intrinsics { fx: 0.7, fy: 1.1, cx: 0.4, cy: 0.6 };
        let (im, mut w) = fixture(0.4, 0.4, 1.0, k);
        for p in &mut w { p.x *= 1.2; p.y *= 1.2; p.z *= 1.2; }
        assert!((estimate(&im, &w, k).unwrap() - 0.48).abs() < 1e-3);
        let p = k.wrist_openvr(im[0], 0.4);
        assert!((p[2] + 0.4).abs() < 1e-6);
    }

    #[test] fn rejects_bad_data() {
        let k = Intrinsics::LEGACY; let (mut im, w) = fixture(0.5, 0.0, 1.0, k);
        // The wrist is the anchor ray, so a bad one is fatal.
        let wrist = im[0];
        im[0].x = f32::NAN; assert!(estimate(&im, &w, k).is_none());
        im[0] = wrist;
        // A bad or clipped MCP is dropped; the rest of the palm still decides.
        im[5].x = f32::NAN; assert!(estimate(&im, &w, k).is_some());
        im[5].x = 0.0; assert!(estimate(&im, &w, k).is_some());
        assert!(estimate(&im, &w, Intrinsics { fx: 0.0, ..k }).is_none());
    }

    #[test] fn depth_is_bounded_by_human_reach() {
        let k = Intrinsics::LEGACY;
        // A model that claims a hand three times too large would fit a far
        // depth; the reach bound and the reprojection check refuse it.
        for scale in [0.5, 1.0, 3.0] {
            let (im, w) = fixture(0.5, 1.3, scale, k);
            if let Some(z) = estimate(&im, &w, k) {
                assert!((MIN_WRIST_DEPTH..=MAX_WRIST_DEPTH).contains(&z), "scale {scale}: {z}");
            }
        }
        let mut f = DepthFilter::default();
        let mut t = 0.0;
        for m in [0.01f32, 0.2, 0.8, 1.6, f32::NAN, f32::INFINITY] {
            t += 0.05;
            let v = f.update(Some(m), t, None);
            assert!((MIN_WRIST_DEPTH..=MAX_WRIST_DEPTH).contains(&v), "{m} produced {v}");
        }
    }

    #[test] fn hyperextended_finger_is_not_trusted() {
        let k = Intrinsics::LEGACY;
        let (im, mut w) = fixture(0.5, 0.0, 1.0, k);
        assert_eq!(hyperextended_mcps(&w), [false; 21]);
        // Bend the index finger backwards at the PIP joint.
        w[7] = Landmark { x: w[6].x, y: w[6].y - 0.02, z: w[6].z + 0.03 };
        w[8] = Landmark { x: w[7].x, y: w[7].y - 0.018, z: w[7].z + 0.03 };
        let bad = hyperextended_mcps(&w);
        assert!(bad[5], "index MCP should be suspect: {bad:?}");
        assert!(!bad[9] && !bad[17]);
        // With the index MCP dropped the remaining palm can still decide.
        assert!(estimate(&im, &w, k).is_some_and(|z| (0.12..=0.8).contains(&z)));
    }

    #[test] fn folded_fingers_do_not_break_the_fit() {
        // A fist and a pinch are exact shapes here: articulation must not cost
        // depth when the image and the model agree.
        let k = Intrinsics::LEGACY;
        let mut fist = open_local();
        for f in FINGERS { curl(&mut fist, [f.0, f.1, f.2, f.3], [80.0, 100.0, 70.0]); }
        let mut pinch = open_local();
        curl(&mut pinch, [5, 6, 7, 8], [70.0, 90.0, 60.0]);
        curl(&mut pinch, [1, 2, 3, 4], [30.0, 40.0, 30.0]);
        for z in [0.25f32, 0.4, 0.65] {
            for local in [&fist, &pinch] {
                let (im, w) = render(local, z, 0.5, 1.0, k);
                let out = estimate(&im, &w, k).unwrap();
                assert!((out - z).abs() < 1e-3, "{z}: {out}");
            }
        }
    }

    #[test] fn palm_shape_error_does_not_bias_the_depth() {
        // MediaPipe's world palm is not rigid: the MCP triangle can compress or
        // stretch with articulation. The fit must stay near the true depth
        // instead of scaling with the palm.
        let k = Intrinsics::LEGACY;
        let (im, w0) = fixture(0.4, 0.5, 1.0, k);
        for s in [0.9f32, 1.1] {
            let mut w = w0;
            for i in [5, 9, 13, 17] {
                w[i].x = w[0].x + (w[i].x - w[0].x) * s;
                w[i].y = w[0].y + (w[i].y - w[0].y) * s;
                w[i].z = w[0].z + (w[i].z - w[0].z) * s;
            }
            let out = estimate(&im, &w, k).unwrap();
            assert!((out - 0.4).abs() < 0.02, "palm scale {s}: {out}");
        }
        for s in [0.8f32, 1.2] {
            let mut w = w0;
            for i in [5, 9, 13, 17] { w[i].x = w[9].x + (w[i].x - w[9].x) * s; }
            let out = estimate(&im, &w, k).unwrap();
            assert!((out - 0.4).abs() < 0.02, "mcp row {s}: {out}");
        }
    }

    #[test] fn two_distrusted_mcps_still_leave_a_vote() {
        // With the ring MCP in the set, two hyperextended fingers still leave
        // three agreeing palm pairs; the three-MCP set was left with one.
        let k = Intrinsics::LEGACY;
        let (im, mut w) = fixture(0.5, 0.0, 1.0, k);
        for (a, b, c) in [(6usize, 7usize, 8usize), (10, 11, 12)] {
            w[b] = Landmark { x: w[a].x, y: w[a].y - 0.03, z: w[a].z + 0.04 };
            w[c] = Landmark { x: w[b].x, y: w[b].y - 0.03, z: w[b].z + 0.04 };
        }
        let suspect = hyperextended_mcps(&w);
        assert!(suspect[5] && suspect[9], "{suspect:?}");
        let out = estimate(&im, &w, k).expect("the remaining palm must still decide");
        assert!((out - 0.5).abs() < 0.15, "{out}");
    }

    #[test] fn filter_rejects_invalid_samples_and_holds_one_frame_spikes() {
        let mut f = DepthFilter::default();
        assert_eq!(f.update(Some(0.5), 0.0, None), 0.5);
        let x = f.update(Some(0.79), 1.0 / 30.0, None);
        assert_eq!(x, 0.5, "one uncorroborated bad frame must not move depth at all");
        let held = f.update(Some(f32::NAN), 2.0 / 30.0, None);
        assert_eq!(held, x);
        assert_eq!(f.update(Some(f32::INFINITY), 3.0 / 30.0, None), x);
        assert_eq!(f.update(Some(0.05), 4.0 / 30.0, None), x);
        assert_eq!(f.update(Some(0.7), 1.0, None), 0.7, "reacquisition starts fresh");
    }

    #[test] fn filter_holds_then_releases_an_invalid_stretch() {
        let mut f = DepthFilter::default();
        assert_eq!(f.update(Some(0.5), 0.0, None), 0.5);
        assert_eq!(f.update(Some(0.7), 0.45, None), 0.7, "a gap over 0.4 s starts fresh");
        for t in [0.75, 1.05, 1.35, 1.65] {
            assert_eq!(f.update(None, t, None), 0.7, "inside the hold the last good depth is kept");
        }
        for i in 0..20 { f.update(None, 2.05 + i as f64 * 0.3, None); }
        let v = f.value.unwrap();
        assert!(v >= 0.5 && v < 0.68, "after the hold it eases toward nominal, got {v}");
        assert_eq!(f.update(Some(0.3), 10.0, None), 0.3, "a real sample reacquires");
    }

    #[test] fn filter_needs_persistent_evidence_to_follow_a_jump() {
        let mut f = DepthFilter::default();
        f.update(Some(0.5), 0.0, Some(0.10));
        // One collapsed-shape frame (palm on a desk) must not move the controller.
        assert_eq!(f.update(Some(0.15), 1.0 / 30.0, Some(0.10)), 0.5);
        // The normal depth on the next frame cancels the candidate.
        assert_eq!(f.update(Some(0.5), 2.0 / 30.0, Some(0.10)), 0.5);
        // A sustained disagreement whose image area moves accordingly is real
        // and is followed after a few consecutive agreeing frames.
        let mut t = 3.0 / 30.0;
        let mut frames = 0;
        while f.value.unwrap() > 0.2 && frames < 30 {
            f.update(Some(0.15), t, Some(0.10 * (0.5f32 / 0.15).powi(2)));
            t += 1.0 / 30.0;
            frames += 1;
        }
        assert!(frames < 30, "an area-consistent sustained move must be followed");
    }

    #[test] fn area_contradiction_blocks_a_depth_jump() {
        let mut f = DepthFilter::default();
        f.update(Some(0.5), 0.0, Some(0.10));
        // The fitted depth races to the near bound while the hand's image area
        // does not change: this is the world-shape collapse artifact, and it
        // must never move the controller no matter how long it persists.
        for n in 1..=30 {
            let v = f.update(Some(0.15), n as f64 / 30.0, Some(0.10));
            assert!((v - 0.5).abs() < 0.02, "frame {n} moved depth to {v}");
        }
        // When the image area grows by exactly what the near depth demands,
        // the hand really did approach and the move is followed.
        let demanded = 0.10 * (0.5f32 / 0.15).powi(2);
        let mut t = 31.0 / 30.0;
        let mut n = 0;
        while f.value.unwrap() > 0.2 && n < 40 {
            f.update(Some(0.15), t, Some(demanded));
            t += 1.0 / 30.0;
            n += 1;
        }
        assert!(f.value.unwrap() <= 0.2, "an area-consistent approach must be followed");
    }

    #[test] fn implausible_shapes_yield_no_measurement() {
        let k = Intrinsics::LEGACY;
        let (im, w) = fixture(0.5, 0.0, 1.0, k);
        assert!(estimate(&im, &w, k).is_some(), "the recorded-shape fixture must pass");
        let mut small = w;
        for lm in small.iter_mut() { lm.x *= 0.2; lm.y *= 0.2; lm.z *= 0.2; }
        assert!(estimate(&im, &small, k).is_none(), "a collapsed palm must not seed a depth");
        let mut large = w;
        for lm in large.iter_mut() { lm.x *= 3.0; lm.y *= 3.0; lm.z *= 3.0; }
        assert!(estimate(&im, &large, k).is_none(), "an exploded palm must not seed a depth");
        // Two finger chains collapsed onto their MCPs: the shape prior is
        // gone even though the palm row still looks like a palm.
        let mut collapsed = w;
        for i in 6..=8 { collapsed[i] = collapsed[5]; }
        for i in 14..=16 { collapsed[i] = collapsed[13]; }
        assert!(estimate(&im, &collapsed, k).is_none(), "mostly vanished bones must not seed a depth");
    }

    #[test] fn image_area_measures_only_visible_hands() {
        let k = Intrinsics::LEGACY;
        let (im, _w) = fixture(0.5, 0.0, 1.0, k);
        let area = image_area(&im, 1.5).expect("a fully visible hand has an area");
        assert!(area > 0.0);
        let mut below = im;
        for lm in below.iter_mut() { lm.y += 1.0; }
        assert_eq!(image_area(&below, 1.5), None, "a hand fully outside the frame has no area");
        assert_eq!(image_area(&im, 0.0), None, "a nonsense aspect has no area");
    }

    #[test] fn filtering_is_rate_independent_for_static_steps() {
        let mut a = DepthFilter::default(); let mut b = DepthFilter::default();
        a.update(Some(0.5), 0.0, None); b.update(Some(0.5), 0.0, None);
        for n in 1..=30 { a.update(Some(0.55), n as f64 / 30.0, None); }
        for n in 1..=60 { b.update(Some(0.55), n as f64 / 60.0, None); }
        assert!((a.value.unwrap() - b.value.unwrap()).abs() < 0.001);
        let mut c = DepthFilter::default(); c.update(Some(0.5), 0.0, None);
        let one_frame = c.update(Some(0.55), 1.0 / 30.0, None);
        assert!(one_frame > 0.51 && one_frame < 0.55);
    }

    #[test] fn ambiguous_split_consensus_is_rejected() {
        assert_eq!(consensus(&mut [(0.5, 1.0), (0.5, 1.0), (0.5, 1.0), (1.0, 1.0), (1.0, 1.0), (1.0, 1.0)]), None);
        assert_eq!(consensus(&mut [(0.5, 1.0), (0.5, 1.0), (0.5, 1.0), (0.5, 1.0), (1.0, 1.0), (1.0, 1.0)]), Some(0.5));
        assert_eq!(consensus(&mut [(0.5, 1.0), (0.5, 1.0)]), None);
        // One well-conditioned pair outweighs three poorly conditioned ones.
        assert_eq!(consensus(&mut [(0.5, 4.0), (1.0, 1.0), (1.0, 1.0), (1.0, 1.0)]), Some(0.5));
    }

    #[test] fn e2e_fake_palm_fixture() {
        // Same synthetic palm and legacy-intrinsics projection as the e2e
        // fake sidecar, so a failure here is math, not transport.
        let k = Intrinsics::LEGACY;
        let world = [
            [0.,0.,0.], [-0.025,-0.02,0.], [-0.04,-0.035,0.], [-0.052,-0.05,0.], [-0.06,-0.065,0.],
            [-0.035,-0.065,0.01], [-0.035,-0.09,0.01], [-0.035,-0.11,0.01], [-0.035,-0.13,0.01],
            [0.,-0.075,0.012], [0.,-0.105,0.012], [0.,-0.13,0.012], [0.,-0.15,0.012],
            [0.018,-0.07,0.01], [0.018,-0.098,0.01], [0.018,-0.12,0.01], [0.018,-0.14,0.01],
            [0.035,-0.055,0.008], [0.035,-0.078,0.008], [0.035,-0.095,0.008], [0.035,-0.11,0.008],
        ];
        let world: [Landmark; 21] = std::array::from_fn(|i| Landmark { x: world[i][0], y: world[i][1], z: world[i][2] });
        for depth in [0.4f32, 0.8] {
            let x = (0.35 - 0.5) * depth / k.fx;
            let image: [Landmark; 21] = std::array::from_fn(|i| Landmark {
                x: k.cx + k.fx * (x + world[i].x) / (depth + world[i].z),
                y: k.cy + k.fy * world[i].y / (depth + world[i].z),
                z: 0.0,
            });
            let out = estimate(&image, &world, k);
            println!("depth {depth}: {out:?}");
            assert!((out.unwrap() - depth).abs() < 1e-3);
        }
    }

    #[test] fn real_frame_yields_a_bounded_depth() {
        // One recorded frame from a live MediaPipe run on a phone (landmarks
        // only, no image): real output must not be rejected wholesale, and
        // whatever it returns must respect the reach bounds.
        let image: [[f32; 3]; 21] = [
            [0.1151, 0.5908, 0.0000], [0.1710, 0.5798, -0.0124], [0.2403, 0.6068, -0.0192],
            [0.2938, 0.6414, -0.0244], [0.3358, 0.6727, -0.0286], [0.2466, 0.6453, -0.0247],
            [0.3171, 0.7019, -0.0452], [0.3657, 0.7368, -0.0585], [0.4043, 0.7629, -0.0665],
            [0.2386, 0.6750, -0.0283], [0.3079, 0.7329, -0.0468], [0.3578, 0.7705, -0.0585],
            [0.4009, 0.8027, -0.0660], [0.2288, 0.7023, -0.0326], [0.2946, 0.7565, -0.0486],
            [0.3423, 0.7906, -0.0543], [0.3845, 0.8177, -0.0567], [0.2168, 0.7250, -0.0379],
            [0.2708, 0.7690, -0.0512], [0.3105, 0.7967, -0.0533], [0.3453, 0.8193, -0.0529],
        ];
        let world: [[f32; 3]; 21] = [
            [-0.0577, -0.0305, 0.0330], [-0.0316, -0.0323, 0.0306], [-0.0052, -0.0214, 0.0303],
            [0.0220, -0.0126, 0.0214], [0.0434, -0.0037, 0.0160], [0.0045, -0.0090, 0.0061],
            [0.0270, 0.0032, 0.0051], [0.0497, 0.0127, 0.0082], [0.0686, 0.0222, 0.0039],
            [0.0022, -0.0016, 0.0025], [0.0274, 0.0136, -0.0029], [0.0484, 0.0238, -0.0019],
            [0.0715, 0.0372, 0.0040], [-0.0021, 0.0051, -0.0048], [0.0168, 0.0177, -0.0066],
            [0.0376, 0.0281, -0.0068], [0.0592, 0.0376, -0.0031], [-0.0113, 0.0076, -0.0043],
            [0.0039, 0.0171, -0.0075], [0.0222, 0.0295, -0.0091], [0.0422, 0.0378, -0.0086],
        ];
        let im: [Landmark; 21] = std::array::from_fn(|i| Landmark { x: image[i][0], y: image[i][1], z: image[i][2] });
        let w: [Landmark; 21] = std::array::from_fn(|i| Landmark { x: world[i][0], y: world[i][1], z: world[i][2] });
        let z = estimate(&im, &w, Intrinsics::LEGACY).expect("a real hand frame must be accepted");
        assert!((MIN_WRIST_DEPTH..=MAX_WRIST_DEPTH).contains(&z), "{z}");
    }

    #[test] fn edge_clipped_wrist_still_yields_a_depth() {
        // A live frame with the wrist about 7% below the image edge (a hand
        // entering from the bottom). The wrist-MCP pairs agree with small
        // residuals; clipping alone must not discard the whole frame.
        let image: [[f32; 3]; 21] = [
            [0.4494, 1.0699, 0.0000], [0.4440, 1.0147, 0.0011], [0.4660, 0.9549, -0.0003],
            [0.5025, 0.9216, -0.0036], [0.5393, 0.9085, -0.0059], [0.4699, 0.9042, 0.0050],
            [0.5325, 0.8877, -0.0008], [0.5335, 0.9173, -0.0055], [0.5163, 0.9376, -0.0080],
            [0.4939, 0.8994, 0.0010], [0.5543, 0.8886, -0.0036], [0.5500, 0.9226, -0.0065],
            [0.5300, 0.9434, -0.0078], [0.5198, 0.9037, -0.0036], [0.5739, 0.8908, -0.0072],
            [0.5670, 0.9240, -0.0060], [0.5494, 0.9439, -0.0045], [0.5444, 0.9156, -0.0086],
            [0.5853, 0.9037, -0.0095], [0.5773, 0.9321, -0.0062], [0.5621, 0.9514, -0.0033],
        ];
        let world: [[f32; 3]; 21] = [
            [-0.0322, 0.0762, 0.0155], [-0.0320, 0.0541, 0.0280], [-0.0157, 0.0295, 0.0409],
            [0.0022, 0.0077, 0.0389], [0.0155, 0.0010, 0.0328], [-0.0113, -0.0060, 0.0160],
            [0.0090, -0.0054, 0.0233], [0.0154, 0.0016, 0.0360], [0.0082, 0.0118, 0.0412],
            [-0.0034, -0.0056, 0.0029], [0.0190, -0.0096, 0.0069], [0.0210, 0.0070, 0.0243],
            [0.0116, 0.0146, 0.0336], [0.0069, 0.0033, -0.0111], [0.0286, 0.0023, -0.0044],
            [0.0340, 0.0128, 0.0113], [0.0273, 0.0198, 0.0227], [0.0119, 0.0181, -0.0153],
            [0.0319, 0.0128, -0.0096], [0.0358, 0.0213, 0.0036], [0.0317, 0.0252, 0.0050],
        ];
        let im: [Landmark; 21] = std::array::from_fn(|i| Landmark { x: image[i][0], y: image[i][1], z: image[i][2] });
        let w: [Landmark; 21] = std::array::from_fn(|i| Landmark { x: world[i][0], y: world[i][1], z: world[i][2] });
        assert!(palm_depth(&im, &w, Intrinsics::LEGACY).is_some(), "the palm is consistent");
        let z = estimate(&im, &w, Intrinsics::LEGACY).expect("an edge-clipped palm is still a hand");
        assert!((0.25..=0.5).contains(&z), "{z}");
    }

    #[test] fn a_physically_wide_but_image_tiny_hand_is_rejected() {
        // The grab-teleport signature: the model claims a physically wide
        // hand while the image shows a small one. The only depth that makes
        // that consistent is far away, so the depth check must refuse the
        // frame (None), letting the filter hold the last good depth instead.
        let k = Intrinsics::LEGACY;
        let (image, world) = fixture(0.5, 0.0, 1.0, k);
        assert!(estimate(&image, &world, k).is_some(), "baseline must pass");
        // Widen the model shape (world palm and fingers) while keeping the
        // image landmarks: the fit now wants a far depth to reconcile them.
        let mut wide = world;
        for l in wide.iter_mut() { l.x *= 2.5; l.y *= 2.5; l.z *= 2.5; }
        assert!(estimate(&image, &wide, k).is_none(),
            "a hand-wide-but-image-tiny frame must not produce a depth");
    }

    #[test] fn single_bad_landmark_cannot_produce_a_confident_distant_hand() {
        let k = Intrinsics::LEGACY;
        let (image, world) = fixture(0.5, 0.3, 1.0, k);
        for i in [5, 9, 17] { for delta in [-0.10, -0.05, 0.05, 0.10] {
            let mut im = image; im[i].x += delta;
            if let Some(z) = estimate(&im, &world, k) {
                assert!((z - 0.5).abs() < 0.13, "landmark {i} delta {delta} produced {z}");
            }
        }}
    }
}

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use crate::ovr_bones::{self, BONE_ROOT, BONE_WRIST};
    fn rotate(q: [f32; 4], p: [f32; 3]) -> [f32; 3] {
        let [w, x, y, z] = q;
        [ (1. - 2. * (y * y + z * z)) * p[0] + 2. * (x * y - z * w) * p[1] + 2. * (x * z + y * w) * p[2],
          2. * (x * y + z * w) * p[0] + (1. - 2. * (x * x + z * z)) * p[1] + 2. * (y * z - x * w) * p[2],
          2. * (x * z - y * w) * p[0] + 2. * (y * z + x * w) * p[1] + (1. - 2. * (x * x + y * y)) * p[2] ]
    }
    #[test]
    fn wrist_anchor_survives_head_and_raw_pose_composition() {
        let mut image = [Landmark::default(); 21]; let mut world = image;
        image[0] = Landmark { x: 0.6, y: 0.4, z: 0. };
        for i in 0..21 { world[i] = Landmark { x: (i % 5) as f32 * 0.01, y: -((i / 5) as f32) * 0.02, z: 0. }; }
        let mut b = ovr_bones::compute_world_bones(&image, &world, false);
        let anchor = Intrinsics::LEGACY.wrist_openvr(image[0], 0.7);
        b[BONE_ROOT].position = anchor;
        let child_before = b[2..26].to_vec();
        let h = [0.9238795, 0., 0.38268343, 0.];
        ovr_bones::apply_head_pose(&mut b, h, false);
        let offset = rotate(b[0].orientation, b[BONE_WRIST].position);
        let wrist = [b[0].position[0] + offset[0], b[0].position[1] + offset[1], b[0].position[2] + offset[2]];
        let expected = rotate(h, anchor);
        for i in 0..3 { assert!((wrist[i] - expected[i]).abs() < 1e-5); }
        for (before, after) in child_before.iter().zip(&b[2..26]) {
            assert_eq!(before.position, after.position); assert_eq!(before.orientation, after.orientation);
        }
        let bytes = ovr_bones::serialize_bones_udp(0, 123, &b);
        let (_, _, decoded) = ovr_bones::deserialize_bones_udp(&bytes[1..]).unwrap();
        assert_eq!(decoded[0].position, b[0].position);
        assert_eq!(decoded[1].position, b[1].position);
    }
}
