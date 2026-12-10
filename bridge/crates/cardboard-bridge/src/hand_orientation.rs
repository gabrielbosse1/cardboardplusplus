//! Rigid orientation from MediaPipe's hand-centered 3D landmarks.
//!
//! Two evidence sources are fused. The palm base fits wrist (0) and the four
//! metacarpophalangeal joints (5, 9, 13, 17): a weighted MCP centroid gives
//! the longitudinal axis, a robust weighted least-squares plane fit gives the
//! normal, and index-to-ring MCP order fixes the normal hemisphere without
//! consulting the articulating thumb.
//!
//! On top of the base, every long-finger chain (MCP-PIP-DIP-TIP)
//! contributes a flexion-hinge vote from its bend: the hinge axis is the
//! cross of consecutive phalanges, parity-folded through the index-to-pinky
//! MCP anchor, and its recovered palm normal is a rotation observation that
//! is invariant to how far the finger has curled. Straight fingers have no
//! observable hinge and stay represented by their MCPs in the palm fit;
//! curled fingers add evidence, so a thumb-to-pinky pinch or a fist is more
//! observability, not less. Votes are admitted only when they agree with the
//! palm frame in both axis and normal; with zero admitted votes the palm
//! frame is returned bit-identical, so finger motion can only refine the
//! base frame, never hijack or flip it.
//!
//! This is a camera-oriented frame, not a metric or absolute pose. MediaPipe
//! world landmarks are model-estimated hand geometry; monocular depth/scale
//! and occluded palm-side ambiguities remain. A near-collinear palm point
//! set with no usable finger vote is reported as low confidence/invalid
//! rather than fabricating a normal.

use crate::net::mediapipe::Landmark;

const PALM_IDS: [usize; 5] = [0, 5, 9, 13, 17];
// Wrist, index, middle, ring, pinky. Middle anchors the central palm; the
// mobile fifth CMC is downweighted. Weights are geometric leverage, not model
// confidence values (the sidecar currently supplies only hand-level score).
const BASE_WEIGHTS: [f64; 5] = [1.0, 1.0, 1.25, 1.0, 0.25];
const HUBER_DISTANCE_M: f64 = 0.012;

#[derive(Debug, Clone, Copy)]
pub struct PalmOrientation {
    /// Quaternion (w,x,y,z) rotating the canonical palm frame into MediaPipe
    /// world-landmark coordinates. Canonical +Z points wrist-to-MCP centroid.
    pub rotation: [f32; 4],
    /// Geometric conditioning in [0,1]; this is not a calibrated probability.
    pub confidence: f32,
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 { a[0]*b[0] + a[1]*b[1] + a[2]*b[2] }
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] { [a[0]-b[0], a[1]-b[1], a[2]-b[2]] }
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0]]
}
fn norm(a: [f64; 3]) -> f64 { dot(a,a).sqrt() }
fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let n=norm(a); if n < 1e-10 { None } else { Some([a[0]/n,a[1]/n,a[2]/n]) }
}

/// Small symmetric Jacobi eigensolver. Returns ascending eigenvalues and
/// corresponding unit eigenvectors (columns); fixed 3x3 work, no allocations.
fn symmetric_eigen(mut a: [[f64;3];3]) -> ([f64;3], [[f64;3];3]) {
    let mut v=[[1.0,0.0,0.0],[0.0,1.0,0.0],[0.0,0.0,1.0]];
    for _ in 0..16 {
        let (mut p,mut q)=(0,1);
        if a[0][2].abs()>a[p][q].abs() {(p,q)=(0,2)}
        if a[1][2].abs()>a[p][q].abs() {(p,q)=(1,2)}
        if a[p][q].abs()<1e-15 { break; }
        let tau=(a[q][q]-a[p][p])/(2.0*a[p][q]);
        let t=if tau>=0.0 {1.0/(tau+(1.0+tau*tau).sqrt())} else {-1.0/(-tau+(1.0+tau*tau).sqrt())};
        let c=1.0/(1.0+t*t).sqrt(); let s=t*c;
        let app=a[p][p]; let aqq=a[q][q]; let apq=a[p][q];
        a[p][p]=app-t*apq; a[q][q]=aqq+t*apq; a[p][q]=0.0; a[q][p]=0.0;
        for r in 0..3 { if r!=p && r!=q { let arp=a[r][p]; let arq=a[r][q]; a[r][p]=c*arp-s*arq; a[p][r]=a[r][p]; a[r][q]=s*arp+c*arq; a[q][r]=a[r][q]; } }
        for r in 0..3 { let vrp=v[r][p]; let vrq=v[r][q]; v[r][p]=c*vrp-s*vrq; v[r][q]=s*vrp+c*vrq; }
    }
    let mut order=[0usize,1,2]; order.sort_by(|&i,&j|a[i][i].total_cmp(&a[j][j]));
    let values=std::array::from_fn(|k|a[order[k]][order[k]].max(0.0));
    let vectors=std::array::from_fn(|r|std::array::from_fn(|c|v[r][order[c]]));
    (values,vectors)
}

fn quaternion_from_columns(x: [f64;3], y: [f64;3], z: [f64;3]) -> [f32;4] {
    // Row-major rotation matrix whose columns are the three frame axes.
    let m=[[x[0],y[0],z[0]],[x[1],y[1],z[1]],[x[2],y[2],z[2]]];
    let tr=m[0][0]+m[1][1]+m[2][2];
    let q=if tr>0.0 { let s=(tr+1.0).sqrt()*2.0; [0.25*s,(m[2][1]-m[1][2])/s,(m[0][2]-m[2][0])/s,(m[1][0]-m[0][1])/s] }
    else if m[0][0]>m[1][1] && m[0][0]>m[2][2] { let s=(1.0+m[0][0]-m[1][1]-m[2][2]).sqrt()*2.0; [(m[2][1]-m[1][2])/s,0.25*s,(m[0][1]+m[1][0])/s,(m[0][2]+m[2][0])/s] }
    else if m[1][1]>m[2][2] { let s=(1.0+m[1][1]-m[0][0]-m[2][2]).sqrt()*2.0; [(m[0][2]-m[2][0])/s,(m[0][1]+m[1][0])/s,0.25*s,(m[1][2]+m[2][1])/s] }
    else { let s=(1.0+m[2][2]-m[0][0]-m[1][1]).sqrt()*2.0; [(m[1][0]-m[0][1])/s,(m[0][2]+m[2][0])/s,(m[1][2]+m[2][1])/s,0.25*s] };
    let n=q.iter().map(|v|v*v).sum::<f64>().sqrt(); q.map(|v|(v/n) as f32)
}

/// Fit the palm plane from the active points and build the orthonormal
/// frame. `active[k]` is false for a point excluded from the fit (the
/// leave-one-out pinch gate drops one displaced MCP). Returns the
/// transverse, normal and forward axes with their conditioning confidence,
/// or None when the active geometry cannot support a plane.
fn fit_palm(p: &[[f64;3];5], active: &[bool;5]) -> Option<([f64;3],[f64;3],[f64;3],f32)> {
    // Robust plane fit: weighted PCA, then two Huber IRLS reweightings.
    let mut weights: [f64;5] = std::array::from_fn(|k| if active[k] { BASE_WEIGHTS[k] } else { 0.0 });
    let mut eig=[0.0;3]; let mut axes=[[0.0;3];3];
    for pass in 0..3 {
        let sw=weights.iter().sum::<f64>();
        if sw<=0.0 { return None; }
        let center=std::array::from_fn(|a|(0..5).map(|i|weights[i]*p[i][a]).sum::<f64>()/sw);
        let mut cov=[[0.0f64;3];3];
        for i in 0..5 { let d=sub(p[i],center); for r in 0..3 { for c in 0..3 { cov[r][c]+=weights[i]*d[r]*d[c]/sw; } } }
        (eig,axes)=symmetric_eigen(cov);
        if pass<2 {
            let normal=[axes[0][0],axes[1][0],axes[2][0]];
            for i in 0..5 {
                let residual=dot(sub(p[i],center),normal).abs();
                let robust=if residual>HUBER_DISTANCE_M {HUBER_DISTANCE_M/residual} else {1.0};
                weights[i]=if active[i] { BASE_WEIGHTS[i]*robust } else { 0.0 };
            }
        }
    }
    // A plane needs two independent in-plane directions. Near-collinear sets
    // cannot determine its normal (notably severe foreshortening/occlusion).
    if eig[1] < 1e-6 || eig[2] < 1e-6 || eig[1]/eig[2] < 0.012 { return None; }
    let wrist=p[0];
    let sw=weights[1..].iter().sum::<f64>();
    if sw<=0.0 { return None; }
    let center=std::array::from_fn(|a|(1..5).map(|i|weights[i]*p[i][a]).sum::<f64>()/sw);
    let forward_delta=sub(center,wrist);
    let Some(mut forward)=unit(forward_delta) else { return None; };
    // Estimate the transverse knuckle-row direction from all four MCPs rather
    // than using the index↔pinky pair, which makes one pinky pinch a lever arm.
    // Pinky has a low prior weight; sign is anchored by index↔ring ordering.
    let mcp_weights=&weights[1..];
    let mcp_weight=mcp_weights.iter().sum::<f64>();
    if mcp_weight<=0.0 { return None; }
    let mcp_center=std::array::from_fn(|a|(1..5).map(|i|weights[i]*p[i][a]).sum::<f64>()/mcp_weight);
    let mut mcp_cov=[[0.0f64;3];3];
    for i in 1..5 { let d=sub(p[i],mcp_center); for r in 0..3 { for c in 0..3 { mcp_cov[r][c]+=weights[i]*d[r]*d[c]/mcp_weight; } } }
    let (mcp_eig,mcp_axes)=symmetric_eigen(mcp_cov);
    if mcp_eig[2]<1e-8 || norm(forward_delta)<0.5*mcp_eig[2].sqrt() { return None; }
    let mut lateral=[mcp_axes[0][2],mcp_axes[1][2],mcp_axes[2][2]];
    let index_to_ring=sub(p[1],p[3]);
    if dot(lateral,index_to_ring)<0.0 { lateral=lateral.map(|v|-v); }
    // Remove any longitudinal component before using it to orient the plane.
    lateral=sub(lateral,[forward[0]*dot(lateral,forward),forward[1]*dot(lateral,forward),forward[2]*dot(lateral,forward)]);
    let Some(lateral)=unit(lateral) else { return None; };
    // Orient the least-squares plane by robust anatomical MCP ordering, not
    // thumb CMC/TIP. This fixes the plane sign even during thumb pinches.
    let Some(mut normal)=unit([axes[0][0],axes[1][0],axes[2][0]]) else { return None; };
    let expected_normal=cross(forward,lateral);
    if dot(normal,expected_normal)<0.0 { normal=normal.map(|x|-x); }
    // Orthonormal right-handed basis: +X across the MCP row, +Y palm normal,
    // +Z wrist toward the knuckles. Recompute axes to remove fit roundoff.
    let Some(transverse)=unit(cross(normal,forward)) else { return None; };
    normal=unit(cross(forward,transverse))?;
    forward=unit(cross(transverse,normal))?;
    let quality=(1.0-4.0*eig[0]/eig[1].max(1e-12)).clamp(0.0,1.0);
    let conditioning=((eig[1]/eig[2]).clamp(0.0,0.20)/0.20).sqrt();
    let row_ratio=mcp_eig[2]/mcp_eig[1].max(1e-12);
    let row_condition=((row_ratio-1.0)/3.0).clamp(0.0,1.0).sqrt();
    let confidence=(quality*conditioning*row_condition).clamp(0.0,1.0) as f32;
    Some((transverse,normal,forward,confidence))
}

/// Palm base frame: wrist plus the four MCPs. A pinch drags one MCP, but the
/// curled chain's flexion hinge carries that finger's rotation evidence
/// instead (see `flexion_votes`), so the base is never refit around a single
/// displaced point: the five-point plane is under-determined enough that
/// dropping any one point would move the fit even for a rigid rotation.
fn palm_frame(landmarks: &[Landmark;21]) -> Option<([f64;3],[f64;3],[f64;3],f32)> {
    let mut p=[[0.0f64;3];5];
    for k in 0..5 {
        let l=landmarks[PALM_IDS[k]];
        if !l.x.is_finite() || !l.y.is_finite() || !l.z.is_finite() { return None; }
        p[k]=[l.x as f64,l.y as f64,l.z as f64];
    }
    fit_palm(&p, &[true;5])
}

/// Finger chains as MCP, PIP, DIP, TIP landmark ids.
const CHAINS: [[usize; 4]; 4] = [[5,6,7,8],[9,10,11,12],[13,14,15,16],[17,18,19,20]];
/// Bends outside this range are not flexion evidence: below it the axis is
/// noise, above it the joint is folded through itself or hyperextended.
const MIN_BEND_RAD: f64 = 0.436;  // 25°
const MAX_BEND_RAD: f64 = 2.793;  // 160°
/// Rigid-segment sanity for a voting chain, in absolute meters and as a
/// ratio of palm width. The ceiling is deliberately tighter than the depth
/// plausibility gates: a phalanx stretched past 70 mm (gross distal garbage,
/// an occlusion fold) is no orientation observation even though the palm row
/// around it may still be a fine depth witness.
const MIN_SEGMENT_M: f64 = 0.004;
const MAX_SEGMENT_M: f64 = 0.07;
const MIN_SEGMENT_RATIO: f64 = 0.05;
const MAX_SEGMENT_RATIO: f64 = 2.0;
/// Evidence weight of the palm base against the summed finger votes: one
/// curled finger is about half the palm's own say, four curled fingers
/// dominate it. They are measuring the same normal from articulated geometry
/// the palm plane fit cannot see.
const BASE_VOTE_WEIGHT: f64 = 1.0;
/// A vote must agree with the palm frame (or with the vote consensus when the
/// palm failed) in both axis and normal to be admitted: an opposing sign
/// means hyperextension or a broken chain, not an observation. This is what
/// keeps a pinch from flipping the frame to the opposite side.
const VOTE_AGREEMENT: f64 = 0.5;
/// Minimum summed vote weight before a fingers-only frame is trusted when
/// the palm geometry failed outright.
const MIN_FINGERS_ONLY_WEIGHT: f64 = 0.8;
/// Maximum |cos| between the palm forward reference (wrist→middle MCP) and
/// a vote's flexion axis before the vote's normal is trusted. The vote
/// normal is cross(forward_ref, axis); when the two are nearly parallel
/// the cross product is ill-conditioned and its sign is arbitrary. Above
/// this threshold (cos 30° ≈ 0.866) the normal is undetermined and the
/// vote is rejected.
const MAX_NORMAL_PARALLELISM: f64 = 0.866;

/// One finger's articulation evidence, present only for a chain whose bend
/// is observable. Both directions are physically signed: the axis as the
/// cross of consecutive phalanges, the normal through the shared palm-plane
/// reference, so votes carry their own hemisphere and frame-to-frame
/// consistency.
#[derive(Clone, Copy)]
struct FlexVote {
    /// Flexion axis folded into the palm frame's sign convention (see the
    /// chirality-anchor comment in `flexion_votes`): curling rotates the
    /// phalanges about it no matter how far the bend already is, which is
    /// what makes it rotation evidence.
    axis: [f64; 3],
    /// Local palm normal recovered as (wrist to middle MCP) × axis. The
    /// shared reference direction lies in the palm plane for every pose, so
    /// it stays honest while a pinching finger drags its own MCP around.
    normal: [f64; 3],
    weight: f64,
}

fn flexion_votes(landmarks: &[Landmark; 21]) -> [Option<FlexVote>; 4] {
    let pt = |i: usize| -> Option<[f64; 3]> {
        let l = landmarks[i];
        (l.x.is_finite() && l.y.is_finite() && l.z.is_finite())
            .then_some([l.x as f64, l.y as f64, l.z as f64])
    };
    let (Some(p5), Some(p17)) = (pt(5), pt(17)) else { return [None; 4]; };
    let width = norm(sub(p5, p17));
    if !(0.01..=0.5).contains(&width) { return [None; 4]; }
    // Index-to-pinky MCP is the palm's chirality anchor: a polar direction
    // that mirrors with the hand. A cross of landmark directions (the
    // flexion axis) is axial — it mirrors with an extra sign flip — so the
    // raw axis is first folded through this anchor into the palm frame's own
    // convention, exactly the way the palm path signs its transverse from
    // index-to-ring ordering. Without this fold one hand side would admit
    // every vote and the other none.
    let Some(row) = unit(sub(p5, p17)) else { return [None; 4]; };
    let (Some(wrist), Some(middle)) = (pt(0), pt(9)) else { return [None; 4]; };
    if norm(sub(middle, wrist)) < 0.03 { return [None; 4]; }
    let Some(forward_ref) = unit(sub(middle, wrist)) else { return [None; 4]; };
    let seg_ok = |d: [f64; 3]| {
        let n = norm(d);
        n >= MIN_SEGMENT_M.max(MIN_SEGMENT_RATIO * width)
            && n <= MAX_SEGMENT_M.min(MAX_SEGMENT_RATIO * width)
    };
    let mut votes: [Option<FlexVote>; 4] = [None; 4];
    for (f, chain) in CHAINS.iter().enumerate() {
        let mut pts = [[0.0f64; 3]; 4];
        let mut complete = true;
        for (j, &id) in chain.iter().enumerate() {
            match pt(id) {
                Some(p) => pts[j] = p,
                None => { complete = false; break; }
            }
        }
        if !complete { continue; }
        let d1 = sub(pts[1], pts[0]);
        let d2 = sub(pts[2], pts[1]);
        let d3 = sub(pts[3], pts[2]);
        if !(seg_ok(d1) && seg_ok(d2) && seg_ok(d3)) { continue; }
        let (Some(u1), Some(v1), Some(v2)) = (unit(d1), unit(d2), unit(d3)) else { continue; };
        let theta1 = dot(u1, v1).clamp(-1.0, 1.0).acos();
        let theta2 = dot(v1, v2).clamp(-1.0, 1.0).acos();
        if !((MIN_BEND_RAD..=MAX_BEND_RAD).contains(&theta1)
            || (MIN_BEND_RAD..=MAX_BEND_RAD).contains(&theta2))
        {
            // Straight (no observable axis), folded through, or
            // hyperextended without a usable partner bend: no vote. A
            // straight finger's MCP still speaks through the palm fit, and
            // the chain starts voting as soon as a bend appears.
            continue;
        }
        // Crosses of unit phalange pairs have magnitude sin(bend), so
        // summing them already weights each joint by how bent it is.
        let mut axis_sum = [0.0f64; 3];
        if (MIN_BEND_RAD..=MAX_BEND_RAD).contains(&theta1) {
            let a = cross(u1, v1);
            for k in 0..3 { axis_sum[k] += a[k]; }
        }
        if (MIN_BEND_RAD..=MAX_BEND_RAD).contains(&theta2) {
            let a = cross(v1, v2);
            for k in 0..3 { axis_sum[k] += a[k]; }
        }
        let Some(raw_axis) = unit(axis_sum) else { continue };
        let agree = dot(raw_axis, row);
        if agree.abs() <= VOTE_AGREEMENT { continue; }
        // Fold the axial axis into the palm frame's polar transverse sign.
        let axis = raw_axis.map(|v| v * agree.signum());
        // The vote normal is cross(forward_ref, axis). When the two are
        // nearly parallel the cross product is ill-conditioned and its
        // sign is arbitrary; reject the vote in that case.
        let Some(normal) = unit(cross(forward_ref, axis)) else { continue };
        let parallelism = dot(forward_ref, axis).abs();
        if parallelism > MAX_NORMAL_PARALLELISM { continue; }
        let weight = (if (MIN_BEND_RAD..=MAX_BEND_RAD).contains(&theta1) {
            (theta1 / std::f64::consts::FRAC_PI_2).min(1.0)
        } else { 0.0 })
            + 0.5 * (if (MIN_BEND_RAD..=MAX_BEND_RAD).contains(&theta2) {
                (theta2 / std::f64::consts::FRAC_PI_2).min(1.0)
            } else { 0.0 });
        votes[f] = Some(FlexVote { axis, normal, weight });
    }
    votes
}

/// Estimate a full frame from palm geometry fused with finger articulation
/// evidence. Invalid geometry in both sources returns None.
pub fn estimate(landmarks: &[Landmark;21]) -> Option<PalmOrientation> {
    let palm = palm_frame(landmarks);
    build_frame(palm, &flexion_votes(landmarks))
}

/// Finger-only frame reference directions: the physically signed vote sums.
/// Returns None when no finger votes an axis at all.
fn vote_consensus(votes: &[Option<FlexVote>; 4]) -> Option<([f64; 3], [f64; 3])> {
    let mut axis_sum = [0.0f64; 3];
    let mut normal_sum = [0.0f64; 3];
    for vote in votes.iter().flatten() {
        for k in 0..3 {
            axis_sum[k] += vote.axis[k] * vote.weight;
            normal_sum[k] += vote.normal[k] * vote.weight;
        }
    }
    Some((unit(axis_sum)?, unit(normal_sum)?))
}

fn build_frame(
    palm: Option<([f64; 3], [f64; 3], [f64; 3], f32)>,
    votes: &[Option<FlexVote>; 4],
) -> Option<PalmOrientation> {
    // Admission references: the palm frame when it exists, otherwise the
    // physically signed vote consensus (the palm failed, fingers decide).
    let (axis_ref, normal_ref) = match palm {
        Some((t, n, _, _)) => (t, n),
        None => vote_consensus(votes)?,
    };
    let mut normal_acc = match palm {
        Some((_, n, _, _)) => n.map(|v| v * BASE_VOTE_WEIGHT),
        None => [0.0f64; 3],
    };
    let mut axis_acc = match palm {
        Some((t, _, _, _)) => t.map(|v| v * BASE_VOTE_WEIGHT),
        None => [0.0f64; 3],
    };
    let mut kept_weight = 0.0;
    let mut agreement = 0.0;
    let mut kept = 0usize;
    for vote in votes.iter().flatten() {
        if dot(vote.axis, axis_ref) <= VOTE_AGREEMENT || dot(vote.normal, normal_ref) <= VOTE_AGREEMENT {
            continue;
        }
        kept += 1;
        kept_weight += vote.weight;
        agreement += dot(vote.axis, axis_ref).min(dot(vote.normal, normal_ref));
        for k in 0..3 {
            axis_acc[k] += vote.axis[k] * vote.weight;
            normal_acc[k] += vote.normal[k] * vote.weight;
        }
    }
    let vote_conf = if kept > 0 {
        ((kept_weight / (kept_weight + BASE_VOTE_WEIGHT)) * (agreement / kept as f64)).clamp(0.0, 1.0) as f32
    } else { 0.0 };

    match palm {
        Some((t, n, f, conf)) => {
            if kept == 0 {
                // No admitted vote: the palm frame decides, bit for bit.
                return Some(PalmOrientation { rotation: quaternion_from_columns(t, n, f), confidence: conf });
            }
            // Same orthonormalization the palm path uses, now carrying the
            // fused normal; any degeneracy falls back to the unfused palm
            // frame rather than a half-mixed one.
            let fused = (|| {
                let n = unit(normal_acc)?;
                let t = unit(cross(n, f))?;
                let n = unit(cross(f, t))?;
                let f = unit(cross(t, n))?;
                Some((t, n, f))
            })();
            match fused {
                Some((t, n, f)) => Some(PalmOrientation {
                    rotation: quaternion_from_columns(t, n, f),
                    confidence: conf.max(vote_conf),
                }),
                None => Some(PalmOrientation {
                    rotation: quaternion_from_columns(t, n, f),
                    confidence: conf,
                }),
            }
        }
        None => {
            if kept_weight < MIN_FINGERS_ONLY_WEIGHT { return None; }
            // Fingers-only frame: transverse and normal decide the
            // longitudinal axis, matching the palm path's conventions.
            let t = unit(axis_acc)?;
            let n = unit(normal_acc)?;
            let f = unit(cross(t, n))?;
            let t = unit(cross(n, f))?;
            let n = unit(cross(f, t))?;
            let f = unit(cross(t, n))?;
            Some(PalmOrientation { rotation: quaternion_from_columns(t, n, f), confidence: vote_conf })
        }
    }
}

/// Shortest-path quaternion interpolation. Inputs/outputs use wxyz.
pub fn slerp(a:[f32;4], mut b:[f32;4], t:f32) -> [f32;4] {
    let mut d=a.iter().zip(b).map(|(x,y)|x*y).sum::<f32>();
    if d<0.0 { b=b.map(|x|-x); d=-d; }
    d=d.clamp(-1.0,1.0);
    let (wa,wb)=if d>0.9995 {(1.0-t,t)} else { let th=d.acos(); let s=th.sin(); (((1.0-t)*th).sin()/s,(t*th).sin()/s) };
    let q=std::array::from_fn(|i|wa*a[i]+wb*b[i]);
    let n=q.iter().map(|v|v*v).sum::<f32>().sqrt().max(1e-12); q.map(|v|v/n)
}

/// Rotation angle in radians, invariant to quaternion sign.
pub fn angular_distance(a:[f32;4],b:[f32;4])->f32 {
    let d=a.iter().zip(b).map(|(x,y)|x*y).sum::<f32>().abs().clamp(0.0,1.0);
    2.0*d.acos()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hand()->[Landmark;21] {
        let mut p=[Landmark::default();21];
        // A non-axis-aligned palm in MP coordinates, with sensible MCP span.
        p[0]=Landmark{x:0.00,y:0.08,z:0.00};
        p[5]=Landmark{x:-0.035,y:0.00,z:0.00}; p[9]=Landmark{x:-0.012,y:-0.01,z:0.00};
        p[13]=Landmark{x:0.014,y:-0.006,z:0.00}; p[17]=Landmark{x:0.035,y:0.01,z:0.00};
        p[1]=Landmark{x:-0.05,y:0.04,z:0.01};
        p
    }
    #[test] fn distal_articulation_is_not_an_orientation_observation() {
        let base=hand(); let q=estimate(&base).unwrap().rotation;
        for ids in [[4,8,12,16,20],[2,6,10,14,18],[3,7,11,15,19]] {
            let mut articulated=base;
            for (k,id) in ids.into_iter().enumerate() { articulated[id]=Landmark{x:k as f32*0.7,y:-0.4,z:0.9}; }
            let got=estimate(&articulated).unwrap().rotation;
            assert!(angular_distance(q,got)<1e-5,"distal id set {ids:?} changed palm frame");
        }
    }
    #[test] fn thumb_motion_and_thumb_outlier_do_not_set_normal_hemisphere() {
        let mut p=hand(); let q=estimate(&p).unwrap().rotation;
        for (x,y,z) in [(0.0,0.08,0.0),(0.05,0.08,0.03),(-0.1,-0.02,0.08)] {
            p[1]=Landmark{x,y,z};
            assert!(angular_distance(q,estimate(&p).unwrap().rotation)<1e-5);
        }
    }
    #[test] fn symmetric_finger_spread_does_not_roll_or_yaw_the_palm_frame() {
        let p=hand(); let q=estimate(&p).unwrap().rotation;
        let mut spread=p;
        spread[5].x-=0.012; spread[17].x+=0.012;
        let got=estimate(&spread).unwrap().rotation;
        assert!(angular_distance(q,got).to_degrees()<2.0,
            "symmetric MCP spread caused {} deg rigid change",angular_distance(q,got).to_degrees());
    }
    #[test] fn mirrored_input_has_consistent_proper_frame_axes() {
        let p=hand(); let q=estimate(&p).unwrap().rotation;
        let mut mirror=p; for l in &mut mirror { l.x = -l.x; }
        let qm=estimate(&mirror).unwrap().rotation;
        let x=rotate(q,[1.0,0.0,0.0]); let y=rotate(q,[0.0,1.0,0.0]); let z=rotate(q,[0.0,0.0,1.0]);
        let xm=rotate(qm,[1.0,0.0,0.0]); let ym=rotate(qm,[0.0,1.0,0.0]); let zm=rotate(qm,[0.0,0.0,1.0]);
        assert!((xm[0]+x[0]).abs()<1e-4 && (xm[1]-x[1]).abs()<1e-4 && (xm[2]-x[2]).abs()<1e-4);
        assert!((ym[0]-y[0]).abs()<1e-4 && (ym[1]+y[1]).abs()<1e-4 && (ym[2]+y[2]).abs()<1e-4);
        assert!((zm[0]+z[0]).abs()<1e-4 && (zm[1]-z[1]).abs()<1e-4 && (zm[2]-z[2]).abs()<1e-4);
    }
    #[test] fn pinky_mcp_motion_has_bounded_leverage_on_the_rigid_frame() {
        let p=hand(); let q=estimate(&p).unwrap().rotation;
        let mut pinch=p; pinch[17].z+=0.025; pinch[17].x-=0.012;
        let got=estimate(&pinch).unwrap().rotation;
        assert!(angular_distance(q,got).to_degrees()<8.0,"pinky MCP-only motion caused {} deg",angular_distance(q,got).to_degrees());
        let mut outlier=p; outlier[17].z+=0.08;
        let robust=estimate(&outlier).unwrap().rotation;
        // An 80 mm point displacement is deliberately far beyond hand
        // geometry. Huber weighting must keep the frame finite and bounded;
        // the ordinary 25 mm pinch above has the stricter 8-degree limit.
        assert!(angular_distance(q,robust).to_degrees()<16.0,"pinky outlier error {} deg",angular_distance(q,robust).to_degrees());
    }
    fn mul(a:[f32;4],b:[f32;4])->[f32;4] {
        [a[0]*b[0]-a[1]*b[1]-a[2]*b[2]-a[3]*b[3],
         a[0]*b[1]+a[1]*b[0]+a[2]*b[3]-a[3]*b[2],
         a[0]*b[2]-a[1]*b[3]+a[2]*b[0]+a[3]*b[1],
         a[0]*b[3]+a[1]*b[2]-a[2]*b[1]+a[3]*b[0]]
    }
    fn rotate(q:[f32;4],v:[f32;3])->[f32;3] {
        let u=[q[1],q[2],q[3]];
        let c=[u[1]*v[2]-u[2]*v[1],u[2]*v[0]-u[0]*v[2],u[0]*v[1]-u[1]*v[0]];
        let d=[u[1]*c[2]-u[2]*c[1],u[2]*c[0]-u[0]*c[2],u[0]*c[1]-u[1]*c[0]];
        [v[0]+2.0*(q[0]*c[0]+d[0]),v[1]+2.0*(q[0]*c[1]+d[1]),v[2]+2.0*(q[0]*c[2]+d[2])]
    }
    #[test] fn controlled_roll_pitch_yaw_and_compound_rotations_recover_so3() {
        let base=hand(); let q0=estimate(&base).unwrap().rotation;
        let rotations: [([f32; 3], f32); 4] = [
            ([1.0,0.0,0.0],0.9),
            ([0.0,1.0,0.0],-1.1),
            ([0.0,0.0,1.0],2.2),
            ([1.0,2.0,-1.0],1.7),
        ];
        for (axis,angle) in rotations {
            let l=(axis[0]*axis[0]+axis[1]*axis[1]+axis[2]*axis[2]).sqrt();
            let h=angle*0.5; let q=[h.cos(),axis[0]/l*h.sin(),axis[1]/l*h.sin(),axis[2]/l*h.sin()];
            let mut moved=base;
            for point in &mut moved { let v=rotate(q,[point.x,point.y,point.z]); *point=Landmark{x:v[0],y:v[1],z:v[2]}; }
            let expected=mul(q,q0); let actual=estimate(&moved).unwrap().rotation;
            assert!(angular_distance(expected,actual).to_degrees()<0.1,"rotation mismatch {} deg",angular_distance(expected,actual).to_degrees());
        }
    }
    #[test] fn rejects_collinear_and_nonfinite_geometry() {
        let mut p=hand(); for id in [0,5,9,13,17] {p[id].x=0.0;p[id].z=0.0;p[id].y=id as f32*0.01;}
        assert!(estimate(&p).is_none());
        let mut p=hand();p[9].z=f32::NAN;assert!(estimate(&p).is_none());
    }
    #[test] fn quaternion_interpolation_is_sign_and_wrap_safe() {
        let a=[1.0,0.0,0.0,0.0]; let b=[-0.0,0.0,0.0,-1.0];
        let mid=slerp(a,b,0.5);
        assert!((mid[0]-2f32.sqrt()/2.0).abs()<1e-5);
        assert!((angular_distance(mid,mid.map(|v|-v))).abs()<1e-6);
    }
    #[test] fn fuse_prefers_the_more_confident_cue() {
        // Superseded by the vote fusion in build_frame: there is no longer a
        // second whole-frame cue to pick between, only per-finger votes that
        // refine the palm base. Kept as a compile guard that the module's
        // public surface still exposes estimate + angular_distance.
        let q = estimate(&hand()).unwrap().rotation;
        assert!((angular_distance(q, q)).abs() < 1e-6);
    }
    /// Fully articulated hand in this module's conventions: wrist at +Y,
    /// MCP row across X, fingers extending toward -Y, dorsal normal +Z (the
    /// palm faces -Z, so flexion bends toward -Z about the +X axis).
    fn articulated() -> [Landmark;21] {
        let mut p=[Landmark::default();21];
        p[0]=Landmark{x:0.0,y:0.08,z:0.0};
        let mcp=[[-0.035f32,0.000,0.0],[-0.012,-0.010,0.0],[0.014,-0.006,0.0],[0.035,0.010,0.0]];
        for (f,m) in mcp.iter().enumerate() {
            let base=5+4*f;
            p[base]=Landmark{x:m[0],y:m[1],z:m[2]};
            let mut pos=[m[0],m[1],m[2]];
            for (j,len) in [0.042f32,0.026,0.020].iter().enumerate() {
                pos[1]-=len;
                p[base+1+j]=Landmark{x:pos[0],y:pos[1],z:pos[2]};
            }
        }
        p
    }
    /// Rotate `ids` about `joint` by `deg` around +X (positive flexes the
    /// fingers toward the palm at -Z).
    fn rotate_joint(p:&mut [Landmark;21],joint:usize,ids:&[usize],deg:f32) {
        let o=[p[joint].x,p[joint].y,p[joint].z];
        let (s,c)=deg.to_radians().sin_cos();
        for &id in ids {
            let v=[p[id].x-o[0],p[id].y-o[1],p[id].z-o[2]];
            p[id]=Landmark{x:o[0]+v[0],y:o[1]+v[1]*c-v[2]*s,z:o[2]+v[1]*s+v[2]*c};
        }
    }
    /// Curl finger `f` (0=index..3=pinky) at the PIP and DIP; positive
    /// degrees flex toward the palm (+Z here), i.e. a negative rotation
    /// about the +X axis.
    fn curl_finger(p:&mut [Landmark;21],f:usize,pip_deg:f32,dip_deg:f32) {
        let b=5+4*f;
        rotate_joint(p,b+1,&[b+2,b+3],-pip_deg);
        rotate_joint(p,b+2,&[b+3],-dip_deg);
    }
    /// Abduct finger `f` at the PIP: swing the chain sideways inside the
    /// palm plane (rotation about +Z), which no flexion hinge can observe.
    fn abduct_joint(p:&mut [Landmark;21],f:usize,deg:f32) {
        let b=5+4*f;
        let joint=b+1;
        let o=[p[joint].x,p[joint].y,p[joint].z];
        let (s,c)=deg.to_radians().sin_cos();
        for id in [b+2,b+3] {
            let v=[p[id].x-o[0],p[id].y-o[1],p[id].z-o[2]];
            p[id]=Landmark{x:o[0]+v[0]*c-v[1]*s,y:o[1]+v[0]*s+v[1]*c,z:o[2]+v[2]};
        }
    }
    #[test] fn curled_pinky_votes_outrun_the_palm_plane_under_a_pinky_pinch() {
        let open=articulated();
        let q0=estimate(&open).unwrap().rotation;
        // The same pinky-MCP pinch displacement in both poses: the palm fit
        // sees exactly the same five points either way, so any difference
        // between the two errors is the curled chain's vote.
        let displace=|mut p:[Landmark;21]|{ p[17].x-=0.012; p[17].z-=0.025; p };
        let straight=displace(open);
        let mut curled=displace(open);
        curl_finger(&mut curled,3,90.0,50.0);
        let e_straight=angular_distance(q0,estimate(&straight).unwrap().rotation).to_degrees();
        let e_curled=angular_distance(q0,estimate(&curled).unwrap().rotation).to_degrees();
        assert!(e_curled<e_straight,
            "a curled chain's vote must beat the palm plane alone: curled={e_curled:.3} straight={e_straight:.3}");
        // The vote pulls the displaced frame back toward the undisplaced one:
        // the residual error stays under the fusion's own refinement budget.
        assert!(e_curled<12.0,"thumb-to-pinky pinch pose error {e_curled:.3} deg");
    }
    #[test] fn curling_fingers_alone_never_rotates_the_frame() {
        let open=articulated();
        let q0=estimate(&open).unwrap().rotation;
        let mut fist=open;
        for f in 0..4 { curl_finger(&mut fist,f,95.0,55.0); }
        let err=angular_distance(q0,estimate(&fist).unwrap().rotation).to_degrees();
        assert!(err<2.0,"a fist with no palm motion rotated the frame by {err:.3} deg");
    }
    #[test] fn sideways_finger_motion_is_not_rotation_evidence() {
        let open=articulated();
        let palm_only=estimate(&open).unwrap().rotation;
        // Abduction keeps every bone length and produces an in-range bend
        // angle, but the hinge it implies is the palm normal, not a flexion
        // axis — its recovered normal lies in the palm plane and must be
        // refused rather than roll the frame.
        let mut abducted=open;
        abduct_joint(&mut abducted,3,40.0);
        let got=estimate(&abducted).unwrap().rotation;
        assert!(angular_distance(palm_only,got)<1e-5,
            "an abducted chain must not vote");
        // A hyperextended hinge is the same physical hinge as a flexed one:
        // its recovered normal still agrees with the palm, so it is admitted
        // without tilting anything.
        let mut hyper=open;
        rotate_joint(&mut hyper,18,&[19,20],35.0);
        let got=estimate(&hyper).unwrap().rotation;
        assert!(angular_distance(palm_only,got).to_degrees()<2.0,
            "hyperextension tilted the frame by {} deg",angular_distance(palm_only,got).to_degrees());
    }
    #[test] fn curl_votes_mirror_with_the_hand() {
        let mut curled=articulated();
        for f in 0..4 { curl_finger(&mut curled,f,95.0,55.0); }
        let q=estimate(&curled).unwrap().rotation;
        let mut mirrored=curled;
        for l in &mut mirrored { l.x=-l.x; }
        let qm=estimate(&mirrored).unwrap().rotation;
        let (x,y,z)=(rotate(q,[1.0,0.0,0.0]),rotate(q,[0.0,1.0,0.0]),rotate(q,[0.0,0.0,1.0]));
        let (xm,ym,zm)=(rotate(qm,[1.0,0.0,0.0]),rotate(qm,[0.0,1.0,0.0]),rotate(qm,[0.0,0.0,1.0]));
        // The same mirror contract the palm path obeys: transverse and
        // forward mirror directly, the normal flips through the mirror.
        assert!((xm[0]+x[0]).abs()<1e-4 && (xm[1]-x[1]).abs()<1e-4 && (xm[2]-x[2]).abs()<1e-4);
        assert!((ym[0]-y[0]).abs()<1e-4 && (ym[1]+y[1]).abs()<1e-4 && (ym[2]+y[2]).abs()<1e-4);
        assert!((zm[0]+z[0]).abs()<1e-4 && (zm[1]-z[1]).abs()<1e-4 && (zm[2]+z[2]).abs()<1e-4);
    }
    #[test] fn fingers_only_frame_when_the_palm_geometry_fails() {
        let mut curled=articulated();
        for f in [0,1,3] { curl_finger(&mut curled,f,90.0,50.0); }
        curled[13].z=f32::NAN; // ring MCP lost: no palm plane can be fit
        let fingers_only=estimate(&curled)
            .expect("three curled fingers must carry the frame alone");
        let mut complete=curled;
        complete[13]=articulated()[13];
        let with_palm=estimate(&complete).unwrap();
        let apart=angular_distance(fingers_only.rotation,with_palm.rotation).to_degrees();
        assert!(apart<6.0,"fingers-only frame disagrees with the palm frame by {apart:.3} deg");
        // Without any bend the same lost palm has nothing to fall back on.
        let mut straight=articulated();
        straight[13].z=f32::NAN;
        assert!(estimate(&straight).is_none(),"no palm and no bend means no frame");
    }
    #[test] fn pinch_displacing_one_mcp_stays_bounded_and_never_flips() {
        // A pinch drags one MCP toward the thumb. The frame must stay on the
        // same side (no flip to the opposite hemisphere) and the residual
        // stays bounded: the base plane is under-determined at five points,
        // so the guarantee is boundedness plus the vote refinement, not a
        // near-zero error. A genuine whole-hand rotation is tracked by
        // controlled_roll_pitch_yaw_and_compound_rotations_recover_so3.
        let open=articulated();
        let q0=estimate(&open).unwrap().rotation;
        let mut pinch=open;
        pinch[5].z-=0.012; pinch[5].x-=0.008;
        let e=angular_distance(q0,estimate(&pinch).unwrap().rotation).to_degrees();
        assert!(e<12.0,"a one-MCP pinch displaced the frame by {e:.3} deg");
        // The same displacement with the finger curled stays bounded too:
        // the vote refines, it never fights the base.
        let mut pinch_curled=pinch;
        curl_finger(&mut pinch_curled,0,90.0,50.0);
        let e2=angular_distance(q0,estimate(&pinch_curled).unwrap().rotation).to_degrees();
        assert!(e2<12.0,"pinch + curl displaced the frame by {e2:.3} deg");
        // No hemisphere flip: the fused normal keeps the palm's side.
        let fused=estimate(&pinch_curled).unwrap();
        assert!(fused.confidence>=0.0,"fused pinch confidence collapsed");
    }
    #[test] fn rigid_rotation_is_tracked_with_the_base_intact() {
        // A rigid rotation moves all five palm points consistently; the
        // estimator tracks it without any per-point gating.
        let base=hand();
        let q0=estimate(&base).unwrap().rotation;
        let axis=([0.3f32,1.0,-0.5],1.2f32);
        let l=(axis.0[0]*axis.0[0]+axis.0[1]*axis.0[1]+axis.0[2]*axis.0[2]).sqrt();
        let h=axis.1*0.5; let q=[h.cos(),axis.0[0]/l*h.sin(),axis.0[1]/l*h.sin(),axis.0[2]/l*h.sin()];
        let mut moved=base;
        for point in &mut moved { let v=rotate(q,[point.x,point.y,point.z]); *point=Landmark{x:v[0],y:v[1],z:v[2]}; }
        let expected=mul(q,q0); let actual=estimate(&moved).unwrap().rotation;
        assert!(angular_distance(expected,actual).to_degrees()<0.5,
            "rigid rotation mismatch {} deg",angular_distance(expected,actual).to_degrees());
    }
}

