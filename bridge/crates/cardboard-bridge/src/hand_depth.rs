//! Approximate wrist depth from existing MediaPipe image and model landmarks.
//!
//! The model's learned hand size and the legacy camera FOV are *priors*, not
//! measurements. No value returned here should be called calibrated depth.
use crate::net::mediapipe::Landmark;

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

/// Infer the wrist's optical-axis depth by fitting perspective projections of
/// the palm. World landmarks are a learned, hand-centered 3D shape, not a
/// per-user measurement. Their z differences correct foreshortening and
/// perspective; using image-landmark z as absolute depth would be incorrect.
/// A median of palm-pair estimates limits the effect of one bad landmark.
pub fn estimate(image: &[Landmark; 21], world: &[Landmark; 21], k: Intrinsics) -> Option<f32> {
    if !k.valid() { return None; }
    let ids = [0usize, 5, 9, 17];
    // A clipped landmark is not a trustworthy size measurement.
    for &i in &ids {
        let p = image[i]; let w = world[i];
        if ![p.x,p.y,w.x,w.y,w.z].iter().all(|v| v.is_finite()) ||
            p.x <= 0.01 || p.x >= 0.99 || p.y <= 0.01 || p.y >= 0.99 { return None; }
    }
    let wrist = world[0];
    let mut candidates = [0.0f32; 6];
    let mut count = 0;
    for a in 0..ids.len() { for b in a+1..ids.len() {
        let i = ids[a]; let j = ids[b];
        let dx = world[i].x - world[j].x;
        let dy = world[i].y - world[j].y;
        let dz = world[i].z - world[j].z;
        let len = (dx*dx+dy*dy+dz*dz).sqrt();
        // Reject near-edge-on segments; dividing by a tiny projection is unstable.
        if !(0.015..=0.16).contains(&len) || (dx*dx+dy*dy).sqrt() < 0.35*len { continue; }
        let ri = [(image[i].x-k.cx)/k.fx, (image[i].y-k.cy)/k.fy];
        let rj = [(image[j].x-k.cx)/k.fx, (image[j].y-k.cy)/k.fy];
        let dr = [ri[0]-rj[0], ri[1]-rj[1]];
        let dz_i = world[i].z-wrist.z; let dz_j = world[j].z-wrist.z;
        let d = [dx - ri[0]*dz_i + rj[0]*dz_j, dy - ri[1]*dz_i + rj[1]*dz_j];
        let denom = dr[0]*dr[0]+dr[1]*dr[1];
        if denom < 0.000025 { continue; }
        let z = (dr[0]*d[0]+dr[1]*d[1])/denom;
        let err = ((d[0]-z*dr[0]).powi(2)+(d[1]-z*dr[1]).powi(2)).sqrt();
        if z.is_finite() && (0.15..=2.0).contains(&z) && err < 0.3*len {
            candidates[count] = z; count += 1;
        }
    }}
    consensus(&mut candidates[..count])
}

// A strict majority is essential: with six pairs, one corrupted landmark can
// contribute three agreeing but biased pairs, while the other three agree on
// the true depth. Do not choose either group when evidence splits evenly.
fn consensus(candidates: &mut [f32]) -> Option<f32> {
    if candidates.len() < 3 { return None; }
    candidates.sort_unstable_by(|a,b| a.total_cmp(b));
    let median = candidates[candidates.len()/2];
    let support = candidates.iter().filter(|&&v| (v-median).abs() <= 0.25*median).count();
    if support < 3 || support <= candidates.len()/2 { return None; }
    Some(median)
}

/// Per-slot frame-rate independent low-pass and motion gate. On failure,
/// gradually returns to the old nominal depth instead of freezing indefinitely.
#[derive(Default)]
pub struct DepthFilter { value: Option<f32>, last: Option<f64>, last_good: Option<f64> }
impl DepthFilter {
    pub fn update(&mut self, measurement: Option<f32>, now: f64) -> f32 {
        const FALLBACK: f32 = 0.50;
        let measurement = measurement.filter(|z| z.is_finite() && (0.15..=2.0).contains(z));
        if !now.is_finite() { *self = Self::default(); return FALLBACK; }
        let dt = self.last.map(|t| now-t).unwrap_or(1.0);
        if dt <= 0.0 || dt > 0.4 {
            self.value = None; self.last_good = None;
        }
        self.last = Some(now);
        if measurement.is_some() { self.last_good = Some(now); }
        let target = measurement.unwrap_or_else(|| {
            if self.last_good.map_or(false, |t| now-t < 0.2) { self.value.unwrap_or(FALLBACK) } else { FALLBACK }
        });
        let next = match self.value {
            None => target,
            Some(old) => {
                let dt = (dt as f32).clamp(0.0, 0.4);
                let limited = if measurement.is_some() { target.clamp(old - 3.0*dt, old + 3.0*dt) } else { target };
                let tau = if measurement.is_some() { 0.08 } else { 0.35 };
                old + (limited-old) * (1.0-(-dt/tau).exp())
            }
        };
        self.value = Some(next); next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(z: f32, tilt: f32, scale: f32, k: Intrinsics) -> ([Landmark;21],[Landmark;21]) {
        let mut image = [Landmark::default();21]; let mut world = image;
        for (i,x,y) in [(0,0.,0.), (5,-0.035,-0.065), (9,0.,-0.075), (17,0.035,-0.055)] {
            let p = Landmark { x:x*tilt.cos()*scale, y:y*scale, z:x*tilt.sin()*scale };
            world[i]=p; image[i]=Landmark{x:k.cx+k.fx*(0.03+p.x)/(z+p.z),y:k.cy+k.fy*(-0.02+p.y)/(z+p.z),z:0.};
        }
        (image,world)
    }
    #[test] fn perspective_and_tilt() {
        let k=Intrinsics::LEGACY;
        for z in [0.3,0.5,1.0] { for tilt in [0.,0.6,1.1] {
            let (im,w)=fixture(z,tilt,1.,k); let out=estimate(&im,&w,k).unwrap(); assert!((out-z).abs()<0.0001,"{z} {tilt} {out}");
        }}
    }
    #[test] fn off_axis_projections_and_compound_rotations() {
        let k=Intrinsics {fx:0.72,fy:1.08,cx:0.43,cy:0.48};
        for depth in [0.4f32,0.7,1.2] { for angle in [-0.65f32,0.0,0.65] {
            let mut image=[Landmark::default();21]; let mut world=image;
            let (c,s)=(angle.cos(),angle.sin());
            for (i,x,y) in [(0,0.,0.),(5,-0.035,-0.065),(9,0.,-0.075),(17,0.035,-0.055)] {
                // Rotate in the image plane and then out of it; project using
                // noncentral principal point, unequal fx/fy and an off-axis wrist.
                let xr=c*x-s*y; let yr=s*x+c*y;
                let point=Landmark{x:xr,y:yr*c,z:yr*s};
                world[i]=point;
                image[i]=Landmark{x:k.cx+k.fx*(0.06+point.x)/(depth+point.z),
                    y:k.cy+k.fy*(-0.03+point.y)/(depth+point.z),z:0.};
            }
            let result=estimate(&image,&world,k).unwrap();
            assert!((result-depth).abs()<1e-4,"depth {depth}, angle {angle}: {result}");
        }}
    }
    #[test] fn scale_ambiguity_and_intrinsics() {
        let k=Intrinsics {fx:0.7,fy:1.1,cx:0.4,cy:0.6};
        let (im, mut w)=fixture(0.6,0.4,1.,k);
        for p in &mut w {p.x*=1.2;p.y*=1.2;p.z*=1.2;}
        assert!((estimate(&im,&w,k).unwrap()-0.72).abs()<0.0001);
        let p=k.wrist_openvr(im[0],0.6); assert!((p[0]-0.03).abs()<1e-6 && (p[1]-0.02).abs()<1e-6 && (p[2]+0.6).abs()<1e-6);
    }
    #[test] fn rejects_bad_data() {
        let k=Intrinsics::LEGACY; let (mut im,w)=fixture(0.5,0.,1.,k);
        im[5].x=f32::NAN; assert!(estimate(&im,&w,k).is_none());
        im[5].x=0.; assert!(estimate(&im,&w,k).is_none());
        assert!(estimate(&im,&w,Intrinsics{fx:0.,..k}).is_none());
    }
    #[test] fn filtering_is_rate_independent_for_static_steps() {
        let mut a=DepthFilter::default(); let mut b=DepthFilter::default();
        a.update(Some(0.5),0.); b.update(Some(0.5),0.);
        for n in 1..=30 {a.update(Some(0.55),n as f64/30.);}
        for n in 1..=60 {b.update(Some(0.55),n as f64/60.);}
        assert!((a.value.unwrap()-b.value.unwrap()).abs()<0.001);
        let mut c=DepthFilter::default(); c.update(Some(0.5),0.);
        let one_frame=c.update(Some(0.55),1./30.);
        assert!(one_frame>0.51 && one_frame<0.55);
    }
    #[test] fn degenerate_or_disagreeing_palm_falls_back() {
        let k=Intrinsics::LEGACY; let (mut im,w)=fixture(0.5,0.,1.,k);
        // Collapsed projection cannot establish scale.
        for i in [5,9,17] {im[i]=im[0];}
        assert!(estimate(&im,&w,k).is_none());
        let (mut im,w)=fixture(0.5,0.,1.,k);
        // Image and 3-D palm disagree: each pair has a large angular residual.
        let c=im[0]; for i in [5,9,17] { let x=im[i].x-c.x; let y=im[i].y-c.y; im[i].x=c.x-y; im[i].y=c.y+x; }
        assert!(estimate(&im,&w,k).is_none());
    }
    #[test] fn ambiguous_split_consensus_is_rejected() {
        assert_eq!(consensus(&mut [0.5, 0.5, 0.5, 1.0, 1.0, 1.0]), None);
        assert_eq!(consensus(&mut [0.5, 0.5, 0.5, 0.5, 1.0, 1.0]), Some(0.5));
        assert_eq!(consensus(&mut [0.5, 0.5]), None);
    }
    #[test] fn single_bad_landmark_cannot_produce_a_confident_distant_hand() {
        let k=Intrinsics::LEGACY;
        let (image,world)=fixture(0.5,0.3,1.,k);
        // Perturb one MCP over a range of plausible image localization errors.
        // Rejection is acceptable; any accepted fit must remain near the truth.
        for i in [5,9,17] { for delta in [-0.10,-0.05,0.05,0.10] {
            let mut im=image; im[i].x+=delta;
            if let Some(z)=estimate(&im,&world,k) {
                assert!((z-0.5).abs()<0.13,"landmark {i} delta {delta} produced {z}");
            }
        }}
    }
    #[test] fn filter_rejects_invalid_samples_and_limits_one_frame_spikes() {
        let mut f=DepthFilter::default();
        assert_eq!(f.update(Some(0.5),0.),0.5);
        let x=f.update(Some(1.9),1./30.);
        assert!(x>0.5 && x<0.55,"one bad frame moved depth to {x}");
        let held=f.update(Some(f32::NAN),2./30.);
        assert_eq!(held,x);
        assert_eq!(f.update(Some(f32::INFINITY),3./30.),x);
        assert_eq!(f.update(Some(0.05),4./30.),x);
        assert_eq!(f.update(Some(0.7),1.),0.7, "reacquisition starts fresh");
    }
    #[test] fn filter_is_time_aware_and_reacquires() {
        let mut f=DepthFilter::default(); assert_eq!(f.update(Some(0.5),0.),0.5);
        let x=f.update(Some(0.6),0.033); assert!(x>0.5 && x<0.6);
        assert_eq!(f.update(Some(0.9),1.),0.9);
        for i in 1..50 {f.update(None,1.+i as f64*0.033);}
        assert!((f.value.unwrap()-0.5).abs()<0.02);
    }
}

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use crate::ovr_bones::{self, BONE_ROOT, BONE_WRIST};
    fn rotate(q: [f32;4], p: [f32;3]) -> [f32;3] {
        let [w,x,y,z]=q;
        [ (1.-2.*(y*y+z*z))*p[0]+2.*(x*y-z*w)*p[1]+2.*(x*z+y*w)*p[2],
          2.*(x*y+z*w)*p[0]+(1.-2.*(x*x+z*z))*p[1]+2.*(y*z-x*w)*p[2],
          2.*(x*z-y*w)*p[0]+2.*(y*z+x*w)*p[1]+(1.-2.*(x*x+y*y))*p[2] ]
    }
    #[test]
    fn wrist_anchor_survives_head_and_raw_pose_composition() {
        let mut image=[Landmark::default();21]; let mut world=image;
        image[0]=Landmark{x:0.6,y:0.4,z:0.};
        for i in 0..21 {world[i]=Landmark{x:(i%5) as f32*0.01,y:-((i/5) as f32)*0.02,z:0.};}
        let mut b=ovr_bones::compute_world_bones(&image,&world,false);
        let anchor=Intrinsics::LEGACY.wrist_openvr(image[0],0.7);
        b[BONE_ROOT].position=anchor;
        let child_before=b[2..26].to_vec();
        let h=[0.9238795,0.,0.38268343,0.];
        ovr_bones::apply_head_pose(&mut b,h,false);
        let offset=rotate(b[0].orientation,b[BONE_WRIST].position);
        let wrist=[b[0].position[0]+offset[0],b[0].position[1]+offset[1],b[0].position[2]+offset[2]];
        let expected=rotate(h,anchor);
        for i in 0..3 {assert!((wrist[i]-expected[i]).abs()<1e-5);}
        for (before,after) in child_before.iter().zip(&b[2..26]) {
            assert_eq!(before.position,after.position); assert_eq!(before.orientation,after.orientation);
        }
        let bytes=ovr_bones::serialize_bones_udp(0,123,&b);
        let (_,_,decoded)=ovr_bones::deserialize_bones_udp(&bytes[1..]).unwrap();
        assert_eq!(decoded[0].position,b[0].position);
        assert_eq!(decoded[1].position,b[1].position);
    }
}
