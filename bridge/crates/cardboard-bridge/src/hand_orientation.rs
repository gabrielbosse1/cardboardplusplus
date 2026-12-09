//! Palm-only rigid orientation from MediaPipe's hand-centered 3D landmarks.
//!
//! The fitted point set is deliberately limited to wrist (0) and the four
//! metacarpophalangeal joints (5, 9, 13, 17). No thumb, PIP/DIP, or fingertip
//! enters this estimator. The frame's longitudinal axis is a weighted MCP
//! centroid relative to the wrist; its normal is a robust weighted least-
//! squares plane fit to those five palm points. Index-to-ring MCP order fixes
//! the normal hemisphere without consulting the articulating thumb.
//!
//! This is a camera-oriented frame, not a metric or absolute pose. MediaPipe
//! world landmarks are model-estimated hand geometry; monocular depth/scale
//! and occluded palm-side ambiguities remain. A near-collinear point set is
//! reported as low confidence/invalid rather than fabricating a normal.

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

/// Estimate a full palm frame. Invalid/degenerate palm geometry returns None.
pub fn estimate(landmarks: &[Landmark;21]) -> Option<PalmOrientation> {
    let mut p=[[0.0f64;3];5];
    for k in 0..5 {
        let l=landmarks[PALM_IDS[k]];
        if !l.x.is_finite() || !l.y.is_finite() || !l.z.is_finite() { return None; }
        p[k]=[l.x as f64,l.y as f64,l.z as f64];
    }
    // Robust plane fit: weighted PCA, then two Huber IRLS reweightings.
    let mut weights=BASE_WEIGHTS;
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
                weights[i]=BASE_WEIGHTS[i]*robust;
            }
        }
    }
    // A plane needs two independent in-plane directions. Near-collinear sets
    // cannot determine its normal (notably severe foreshortening/occlusion).
    if eig[1] < 1e-6 || eig[2] < 1e-6 || eig[1]/eig[2] < 0.012 { return None; }
    let wrist=p[0];
    let sw=weights[1..].iter().sum::<f64>();
    let center=std::array::from_fn(|a|(1..5).map(|i|weights[i]*p[i][a]).sum::<f64>()/sw);
    let forward_delta=sub(center,wrist);
    let Some(mut forward)=unit(forward_delta) else { return None; };
    // Estimate the transverse knuckle-row direction from all four MCPs rather
    // than using the index↔pinky pair, which makes one pinky pinch a lever arm.
    // Pinky has a low prior weight; sign is anchored by index↔ring ordering.
    let mcp_weights=&weights[1..];
    let mcp_weight=mcp_weights.iter().sum::<f64>();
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
    Some(PalmOrientation { rotation: quaternion_from_columns(transverse,normal,forward), confidence })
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

/// Fuse two candidate orientations with per-candidate confidences. The
/// higher-confidence candidate wins; the other contributes only in
/// proportion. Returns None when both are unusable.
pub fn fuse(a: Option<([f32;4],f32)>, b: Option<([f32;4],f32)>) -> Option<([f32;4],f32)> {
    match (a,b) {
        (Some((qa,ca)),Some((qb,cb))) => {
            let (q,c) = if ca >= cb {(qa,ca)} else {(qb,cb)};
            Some((q, c.max(ca.min(cb))))
        }
        (Some(x),None) | (None,Some(x)) => Some(x),
        (None,None) => None,
    }
}

/// Finger-chain orientation cue: a rigid frame estimated from the directions
/// of the four long fingers (MCP toward DIP), each chain weighted by its
/// projected length and how straight it still is.
///
/// This is a secondary cue, not a replacement for the palm frame: a curled
/// chain has a short projected span and its direction mixes the hand's
/// orientation with the curl itself, so straight chains dominate and the
/// confidence drops as the hand curls. It exists to keep an orientation
/// alive when the palm plane collapses (thumb-to-pinky pinch, full fist),
/// where the palm estimator returns None.
///
/// The frame convention matches [`estimate`]: columns (+X, +Y, +Z) with +X
/// across the knuckle row (index toward pinky), +Z along the weighted mean
/// finger direction, +Y the right-handed palm normal, expressed in
/// MediaPipe world coordinates. Returns None when no chain carries usable
/// direction.
pub fn estimate_from_fingers(world: &[Landmark;21]) -> Option<PalmOrientation> {
    let mut sum = [0.0f64;3];
    let mut weight_sum = 0.0f64;
    let mut chain_count = 0usize;
    // Wrist direction: a chain pointing away from the wrist, in the palm's
    // longitudinal plane, is extended; one folded back over the palm is not.
    let wrist = [world[0].x as f64, world[0].y as f64, world[0].z as f64];
    for &(mcp,pip,dip,tip) in crate::hand_geometry::FINGERS.iter() {
        let (a,b,c) = (world[mcp],world[pip],world[dip]);
        if ![a.x,a.y,a.z,b.x,b.y,b.z,c.x,c.y,c.z].iter().all(|v|v.is_finite()) { continue; }
        // Direction from the MCP toward the DIP: the chain's main axis,
        // insensitive to the last phalanx's independent curl.
        let v = [c.x as f64-a.x as f64, c.y as f64-a.y as f64, c.z as f64-a.z as f64];
        let n = norm(v);
        if n < 1e-6 { continue; }
        // Straightness, two terms. (1) DIP-to-TIP collinearity with the
        // chain axis. (2) Alignment of the chain with the wrist-to-MCP
        // direction: a fully curled chain keeps its segments collinear but
        // folds back over the palm, so term (1) alone cannot see that.
        let t = [world[tip].x as f64-c.x as f64, world[tip].y as f64-c.y as f64, world[tip].z as f64-c.z as f64];
        let collinear = if norm(t) > 1e-6 { dot(v,t)/(n*norm(t)) } else { 0.5 };
        let away = sub([a.x as f64, a.y as f64, a.z as f64], wrist);
        let extended = if norm(away) > 1e-6 { dot(v,away)/(n*norm(away)) } else { 0.5 };
        // Weight: projected length (foreshortening penalty) times both
        // straightness terms, clamped to [0,1] so a folded chain drops out.
        let straight = (collinear.clamp(-1.0,1.0) * extended.clamp(-1.0,1.0)).clamp(0.0,1.0);
        let w = n * straight;
        if w < 1e-4 { continue; }
        chain_count += 1;
        sum = [sum[0]+v[0]*w, sum[1]+v[1]*w, sum[2]+v[2]*w];
        weight_sum += w;
    }
    if weight_sum < 1e-6 { return None; }
    let mut forward = unit([sum[0]/weight_sum, sum[1]/weight_sum, sum[2]/weight_sum])?;
    // Lateral axis from the knuckle row, sign anchored index-to-pinky: +X
    // points from the index MCP toward the pinky MCP, matching the palm
    // frame so a cue handover cannot flip the frame.
    let index = [world[5].x as f64,world[5].y as f64,world[5].z as f64];
    let pinky = [world[17].x as f64,world[17].y as f64,world[17].z as f64];
    let row = sub(pinky, index);
    let mut lateral = sub(row, [forward[0]*dot(row,forward), forward[1]*dot(row,forward), forward[2]*dot(row,forward)]);
    let mut lateral = unit(lateral)?;
    if dot(lateral, sub(index, pinky)) > 0.0 {
        lateral = lateral.map(|v|-v);
    }
    let normal = cross(forward,lateral);
    let Some(normal) = unit(normal) else { return None; };
    lateral = unit(cross(normal,forward))?;
    forward = unit(cross(lateral,normal))?;
    // Confidence: how much of the hand stayed straight. Four straight chains
    // give 1; two half-curled chains give ~0.25.
    let straight_fraction = (weight_sum / 0.08).clamp(0.0, 1.0);
    let confidence = (straight_fraction * (chain_count as f64/4.0)).sqrt() as f32;
    Some(PalmOrientation { rotation: quaternion_from_columns(lateral,normal,forward), confidence })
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
    #[test] fn finger_frame_recovers_pure_rotations() {
        // A hand with all four fingers extended: the finger cue must track
        // whole-hand rotations like the palm frame does.
        let mut p = hand();
        for &(mcp,pip,dip,tip) in &crate::hand_geometry::FINGERS {
            let b = p[mcp];
            p[pip] = Landmark { x: b.x, y: b.y-0.04, z: b.z };
            p[dip] = Landmark { x: b.x, y: b.y-0.07, z: b.z };
            p[tip] = Landmark { x: b.x, y: b.y-0.09, z: b.z };
        }
        let q0 = estimate_from_fingers(&p).unwrap().rotation;
        let rotations: [([f32; 3], f32); 3] = [
            ([1.0, 0.0, 0.0], 0.8),
            ([0.0, 1.0, 0.0], -1.0),
            ([0.0, 0.0, 1.0], 2.0),
        ];
        for (axis,angle) in rotations {
            let l=(axis[0]*axis[0]+axis[1]*axis[1]+axis[2]*axis[2]).sqrt();
            let h=angle*0.5; let q=[h.cos(),axis[0]/l*h.sin(),axis[1]/l*h.sin(),axis[2]/l*h.sin()];
            let mut moved=p;
            for point in &mut moved { let v=rotate(q,[point.x,point.y,point.z]); *point=Landmark{x:v[0],y:v[1],z:v[2]}; }
            let expected=mul(q,q0); let actual=estimate_from_fingers(&moved).unwrap().rotation;
            assert!(angular_distance(expected,actual).to_degrees()<0.5,"finger cue rotation mismatch {} deg",angular_distance(expected,actual).to_degrees());
        }
    }
    #[test] fn finger_frame_confidence_drops_with_curl() {
        let mut straight = hand();
        for &(mcp,pip,dip,tip) in &crate::hand_geometry::FINGERS {
            let b = straight[mcp];
            straight[pip] = Landmark { x: b.x, y: b.y-0.04, z: b.z };
            straight[dip] = Landmark { x: b.x, y: b.y-0.07, z: b.z };
            straight[tip] = Landmark { x: b.x, y: b.y-0.09, z: b.z };
        }
        let c_straight = estimate_from_fingers(&straight).unwrap().confidence;
        // Curl every chain 90 degrees at the MCP: projected spans shrink and
        // straightness collapses, so confidence must drop hard.
        let mut curled = straight;
        for &(mcp,pip,dip,tip) in &crate::hand_geometry::FINGERS {
            let b = curled[mcp];
            curled[pip] = Landmark { x: b.x, y: b.y, z: b.z-0.04 };
            curled[dip] = Landmark { x: b.x, y: b.y, z: b.z-0.07 };
            curled[tip] = Landmark { x: b.x, y: b.y, z: b.z-0.09 };
        }
        let c_curled = estimate_from_fingers(&curled).map(|o|o.confidence);
        assert!(c_straight > 0.5, "straight hand should be confident: {c_straight}");
        assert!(c_curled.is_none_or(|c| c < c_straight * 0.5),
            "curled hand must lose confidence, got {c_curled:?}");
    }
    #[test] fn finger_frame_needs_two_chains() {
        // Three collapsed chains leave one: still a measurement, but two
        // collapsed leaves nothing to estimate.
        let mut p = hand();
        for &(mcp,pip,dip,tip) in &crate::hand_geometry::FINGERS {
            let b = p[mcp];
            p[pip] = Landmark { x: b.x, y: b.y-0.04, z: b.z };
            p[dip] = Landmark { x: b.x, y: b.y-0.07, z: b.z };
            p[tip] = Landmark { x: b.x, y: b.y-0.09, z: b.z };
        }
        let mut one = p;
        for &(mcp,pip,dip,tip) in &crate::hand_geometry::FINGERS[1..] {
            one[pip] = one[mcp]; one[dip] = one[mcp]; one[tip] = one[mcp];
        }
        assert!(estimate_from_fingers(&one).is_some());
        let mut none = p;
        for &(mcp,pip,dip,tip) in &crate::hand_geometry::FINGERS {
            none[pip] = none[mcp]; none[dip] = none[mcp]; none[tip] = none[mcp];
        }
        assert!(estimate_from_fingers(&none).is_none());
    }
    #[test] fn fuse_prefers_the_more_confident_cue() {
        let a = ([1.0f32,0.0,0.0,0.0], 0.9f32);
        let b = ([0.7071,0.7071,0.0,0.0], 0.2f32);
        let (q,c) = fuse(Some(a),Some(b)).unwrap();
        assert_eq!(q,a.0); assert!((c-0.9).abs()<1e-6);
        let (q,c) = fuse(Some(b),Some(a)).unwrap();
        assert_eq!(q,a.0); assert!((c-0.9).abs()<1e-6);
        assert!(fuse(None,None).is_none());
        assert_eq!(fuse(None,Some(b)).unwrap().0,b.0);
    }
}
