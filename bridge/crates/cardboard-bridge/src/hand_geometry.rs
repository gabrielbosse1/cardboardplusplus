//! Anatomy-derived measurements from MediaPipe world landmarks, shared by the
//! depth estimator and the gesture evaluator.
//!
//! World landmarks are a learned, hand-centered shape in model meters; their
//! absolute scale drifts with pose, distance and occlusion, but RATIOS inside
//! one hand are stable. Everything here is expressed in palm-width units
//! (index-MCP to pinky-MCP distance) so results are scale-free per frame.
//! Nothing in this module is calibrated metric depth; it only rejects or
//! weights measurements that contradict human hand anatomy.
use crate::net::mediapipe::Landmark;

/// The four long-finger chains (MCP, PIP, DIP, TIP). The thumb is excluded
/// from segment statistics: its chain has different kinematics.
pub const FINGERS: [(usize, usize, usize, usize); 4] =
    [(5, 6, 7, 8), (9, 10, 11, 12), (13, 14, 15, 16), (17, 18, 19, 20)];

/// Accepted band for the frame's median finger span (MCP to TIP) in
/// palm-width units. Real hands sit near 1; a fully fisted hand folds toward
/// the lower edge. Textbook anatomy medians are deliberately NOT used:
/// MediaPipe's world shape is hand-centric and its absolute ratios drift
/// from human proportions, so only cross-finger agreement is checked.
const MEDIAN_SPAN_BAND: (f32, f32) = (0.30, 4.0);

/// A finger agrees with the frame's median span when its own span is within
/// this fraction of the median. A collapsed or half-detected shape stretches
/// or shrinks individual fingers instead of the whole hand.
const AGREEMENT_TOLERANCE: f32 = 0.5;

/// Minimum fingers with a measurable span before the frame's hand shape can
/// count as plausible. Fewer than this leaves too little to judge agreement.
const MIN_MEASURABLE: usize = 3;

fn sub(a: Landmark, b: Landmark) -> [f32; 3] { [a.x - b.x, a.y - b.y, a.z - b.z] }

fn length(v: [f32; 3]) -> f32 { (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt() }

/// Per-frame anatomy measurements, all scale-free except `palm_width_m`.
#[derive(Debug, Clone, Copy)]
pub struct HandShape {
    /// Index-MCP to pinky-MCP distance in model meters.
    pub palm_width_m: f32,
    /// The four finger spans (MCP to TIP) agree with each other at a common
    /// scale. False means the frame's hand shape is internally inconsistent
    /// (false positive, severe occlusion, or a collapsed model shape), and
    /// any measurement derived from it is distrusted.
    pub plausible: bool,
    /// Number of fingers whose span agrees with the frame's median (0..4).
    pub finger_support: usize,
    /// Per-finger PIP flexion in degrees: the bend at the PIP joint, the
    /// angle between the proximal phalanx (MCP to PIP) and the middle
    /// phalanx (PIP to DIP). A straight finger reads near 0, a right-angle
    /// fold near 90. `f32::NAN` when a segment is degenerate or the finger
    /// was not counted.
    pub curl_deg: [f32; 4],
}

/// Measure the hand shape. Returns None only when the palm width itself is
/// degenerate (coincident or non-finite MCPs); an internally inconsistent
/// shape is reported as `plausible: false` so callers choose their own policy.
pub fn measure(world: &[Landmark; 21]) -> Option<HandShape> {
    let a = sub(world[17], world[5]);
    let palm_width_m = length(a);
    if !palm_width_m.is_finite() || palm_width_m < 0.005 { return None; }
    // Each finger's straight MCP-to-TIP span in palm-width units. The median
    // is the frame's own common scale; individual fingers are judged against
    // it, never against absolute anatomy.
    let mut spans = [f32::NAN; 4];
    let mut valid = 0usize;
    for (fi, &(mcp, _, _, tip)) in FINGERS.iter().enumerate() {
        let s = length(sub(world[tip], world[mcp])) / palm_width_m;
        if s.is_finite() && s > 0.0 { spans[fi] = s; valid += 1; }
    }
    let mut plausible = false;
    let mut finger_support = 0usize;
    if valid >= MIN_MEASURABLE {
        let mut sorted: Vec<f32> = spans.iter().copied().filter(|s| s.is_finite()).collect();
        sorted.sort_unstable_by(|x, y| x.total_cmp(y));
        let median = sorted[sorted.len() / 2];
        if (MEDIAN_SPAN_BAND.0..=MEDIAN_SPAN_BAND.1).contains(&median) {
            // Every measurable finger must agree with the frame's common
            // scale: a single stretched or collapsed finger is a broken
            // shape, not a minority vote. Fingers with no measurable span
            // (fully collapsed) are not counted against the frame.
            let measurable = spans.iter().filter(|s| s.is_finite()).count();
            let agreeing = spans.iter().filter(|s| {
                s.is_finite() && (*s - median).abs() <= AGREEMENT_TOLERANCE * median
            }).count();
            finger_support = agreeing;
            plausible = measurable > 0 && agreeing == measurable;
        }
    }
    let mut curl_deg = [f32::NAN; 4];
    for (fi, &(mcp, pip, dip, _)) in FINGERS.iter().enumerate() {
        let meta = sub(world[pip], world[mcp]);
        let prox = sub(world[dip], world[pip]);
        let (lm, lp) = (length(meta), length(prox));
        if !(lm.is_finite() && lp.is_finite()) || lm < 1e-6 || lp < 1e-6 { continue; }
        // PIP flexion: proximal phalanx (MCP to PIP) against middle phalanx
        // (PIP to DIP). Straight chains are collinear and read 0; the angle
        // opens as the joint folds.
        let cos = (meta[0] * prox[0] + meta[1] * prox[1] + meta[2] * prox[2]) / (lm * lp);
        curl_deg[fi] = cos.clamp(-1.0, 1.0).acos().to_degrees();
    }
    Some(HandShape { palm_width_m, plausible, finger_support, curl_deg })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hand() -> [Landmark; 21] {
        // Non-collinear palm, straight fingers, every finger the same length.
        let mut p = [Landmark::default(); 21];
        p[0] = Landmark { x: 0.0, y: 0.0, z: 0.0 };
        p[5] = Landmark { x: -0.04, y: 0.07, z: 0.0 };
        p[9] = Landmark { x: -0.013, y: 0.075, z: 0.0 };
        p[13] = Landmark { x: 0.014, y: 0.072, z: 0.0 };
        p[17] = Landmark { x: 0.045, y: 0.055, z: 0.0 };
        for &(mcp, pip, dip, tip) in &FINGERS {
            let base = p[mcp];
            p[pip] = Landmark { x: base.x, y: base.y + 0.036, z: base.z };
            p[dip] = Landmark { x: base.x, y: base.y + 0.061, z: base.z };
            p[tip] = Landmark { x: base.x, y: base.y + 0.081, z: base.z };
        }
        p
    }

    #[test] fn open_hand_is_plausible_and_straight() {
        let s = measure(&hand()).unwrap();
        assert!(s.plausible, "support {}", s.finger_support);
        for c in s.curl_deg {
            assert!(c.abs() < 5.0, "straight finger curled {c}");
        }
        assert!((s.palm_width_m - 0.085).abs() < 0.01);
    }

    #[test] fn finger_bent_at_pip_reads_high_curl() {
        // A hand built from known spans: palm width 0.085, every finger a
        // straight 0.09 (MCP to TIP). Fold the index finger 90 degrees at
        // the PIP joint (middle phalanx turns from +y to +z). Its span
        // drops to sqrt(0.055^2 + 0.03^2) ~ 0.063, far below the median
        // 0.09: the stretched-finger rule must fail, and the PIP angle must
        // read near 90.
        let mut p = [Landmark::default(); 21];
        p[0] = Landmark { x: 0.0, y: 0.0, z: 0.0 };
        p[5] = Landmark { x: -0.04, y: 0.07, z: 0.0 };
        p[9] = Landmark { x: -0.013, y: 0.075, z: 0.0 };
        p[13] = Landmark { x: 0.014, y: 0.072, z: 0.0 };
        p[17] = Landmark { x: 0.045, y: 0.055, z: 0.0 };
        for &(mcp, pip, dip, tip) in &FINGERS {
            let b = p[mcp];
            p[pip] = Landmark { x: b.x, y: b.y + 0.03, z: b.z };
            p[dip] = Landmark { x: b.x, y: b.y + 0.06, z: b.z };
            p[tip] = Landmark { x: b.x, y: b.y + 0.09, z: b.z };
        }
        let pip = p[6]; let dip = p[7]; let tip = p[8];
        let (dy, dz) = (dip.y - pip.y, dip.z - pip.z);
        let (dx, dz2) = (tip.x - dip.x, tip.z - dip.z);
        p[7] = Landmark { x: pip.x, y: pip.y - dy, z: pip.z };
        p[8] = Landmark { x: p[7].x + dx, y: p[7].y - dz, z: p[7].z + dz2 };
        let s = measure(&p).unwrap();
        assert!(!s.plausible, "a span-shrinking fold must break agreement");
        assert!(s.curl_deg[0] > 60.0, "PIP fold should read high, got {}", s.curl_deg[0]);
        for c in &s.curl_deg[1..] { assert!(c.abs() < 5.0); }
    }

    #[test] fn metacarpal_fold_alone_is_not_pip_curl() {
        // Rotating the whole chain about the MCP (a metacarpal-MCP fold)
        // keeps the three phalanges collinear: PIP flexion stays near zero
        // even though the finger points somewhere else.
        let mut p = hand();
        let (sx, cz) = (p[6].x - p[5].x, p[6].z - p[5].z);
        let (ax, ay) = (p[5].x, p[5].y);
        // 90-degree rotation about the MCP, in the chain's plane: +y becomes
        // +z, +z becomes -y.
        let rot = |dy: f32, dz: f32| (ax + sx + dz, ay - dz, cz - dy);
        for id in [6, 7, 8] {
            let (dy, dz) = (p[id].y - p[5].y, p[id].z - p[5].z);
            let (nx, ny, nz) = rot(dy, dz);
            p[id] = Landmark { x: nx, y: ny, z: nz };
        }
        let s = measure(&p).unwrap();
        assert!(s.plausible);
        assert!(s.curl_deg[0].abs() < 15.0,
            "collinear chain must read straight, got {}", s.curl_deg[0]);
    }

    #[test] fn one_stretched_finger_breaks_agreement() {
        // A collapsed model shape stretches one finger far beyond the
        // others: the frame loses plausibility even though three fingers
        // look normal.
        let mut p = hand();
        p[10] = Landmark { x: p[9].x, y: p[9].y + 0.30, z: p[9].z };
        p[11] = Landmark { x: p[9].x, y: p[9].y + 0.60, z: p[9].z };
        p[12] = Landmark { x: p[9].x, y: p[9].y + 0.90, z: p[9].z };
        let s = measure(&p).unwrap();
        assert!(!s.plausible, "a stretched finger must fail agreement");
        assert_eq!(s.finger_support, 3);
    }

    #[test] fn collapsed_finger_keeps_three_votes() {
        // One finger fully collapsed (every joint on its MCP) leaves three
        // measurable, agreeing fingers: still plausible, one vote fewer.
        let mut q = hand();
        q[6] = q[5]; q[7] = q[5]; q[8] = q[5];
        let s = measure(&q).unwrap();
        assert!(s.plausible);
        assert_eq!(s.finger_support, 3);
        // Two collapsed fingers leave only two measurable: below the minimum
        // the frame cannot be judged, so it is not plausible and no finger
        // carries a support vote.
        let mut r = hand();
        for &(mcp, pip, dip, tip) in &FINGERS[..2] {
            r[pip] = r[mcp]; r[dip] = r[mcp]; r[tip] = r[mcp];
        }
        let s = measure(&r).unwrap();
        assert!(!s.plausible);
        assert_eq!(s.finger_support, 0);
    }

    #[test] fn degenerate_palm_returns_none() {
        let mut p = hand();
        p[17] = p[5];
        assert!(measure(&p).is_none());
    }

    #[test] fn uniform_scaling_is_scale_invariant() {
        let base = hand();
        let s1 = measure(&base).unwrap();
        let scaled: [Landmark; 21] =
            base.map(|l| Landmark { x: l.x * 1.3, y: l.y * 1.3, z: l.z * 1.3 });
        let s2 = measure(&scaled).unwrap();
        assert_eq!(s1.plausible, s2.plausible);
        for i in 0..4 {
            assert!((s1.curl_deg[i] - s2.curl_deg[i]).abs() < 0.5,
                "curl {i} changed under uniform scale");
        }
    }
}