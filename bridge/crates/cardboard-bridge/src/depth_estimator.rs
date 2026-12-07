//! Perspective depth from one monocular hand observation and a deliberately
//! broad anthropometric prior. Absolute scale is emitted only when Camera2
//! supplied valid intrinsics; callers must not interpret the legacy fallback
//! anchor as metric depth.
use crate::net::mediapipe::Landmark;
use std::time::{Duration, Instant};

/// Intrinsics mapped to the exact downscaled JPEG sent to the bridge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraIntrinsics {
    pub width: f32,
    pub height: f32,
    pub fx: f32,
    pub fy: f32,
    pub cx: f32,
    pub cy: f32,
    pub skew: f32,
}
impl CameraIntrinsics {
    pub fn valid(self) -> bool {
        [self.width, self.height, self.fx, self.fy, self.cx, self.cy, self.skew]
            .iter().all(|v| v.is_finite())
            && (16.0..=8192.0).contains(&self.width) && (16.0..=8192.0).contains(&self.height)
            && self.fx > 1.0 && self.fy > 1.0
            && self.fx <= self.width * 10.0 && self.fy <= self.height * 10.0
            && self.cx >= 0.0 && self.cx <= self.width
            && self.cy >= 0.0 && self.cy <= self.height
    }
}

/// ANSUR II hand breadth convention (across the knuckles, thumb excluded) is
/// close to the MCP row span between MediaPipe #5 and #17. We use 83 mm as a
/// neutral *prior center*, not a universal/user-specific fact. ANSUR II reports
/// distinct male/female populations and is an adult U.S. Army sample; the
/// ±12 mm uncertainty is intentionally wider than the inter-group mean gap.
pub const PRIOR_MCP_BREADTH_M: f32 = 0.083;
pub const PRIOR_BREADTH_SIGMA_M: f32 = 0.012;
const MIN_DEPTH_M: f32 = 0.15;
const MAX_DEPTH_M: f32 = 1.8;
const MAX_AGE: Duration = Duration::from_millis(500);
const FILTER_TAU_S: f32 = 0.075;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthEstimate {
    /// OpenVR-local camera point: +X right, +Y up, -Z forward, meters.
    pub camera_point: [f32; 3],
    pub axial_depth_m: f32,
    pub confidence: f32,
    /// Approximate 1-sigma depth uncertainty from the population breadth prior.
    pub uncertainty_m: f32,
    pub candidate_count: u8,
}

/// Per-hand low-latency temporal filter. Call `reset` on tracking loss.
#[derive(Debug, Default)]
pub struct DepthFilter {
    depth_m: Option<f32>,
    last_at: Option<Instant>,
    hand_breadth_prior_m: f32,
}
impl DepthFilter {
    pub fn reset(&mut self) { self.depth_m = None; self.last_at = None; }
    /// Optional no-measuring-tape personalization hook. A one-time known-size
    /// calibration can supply a hand-specific MCP breadth; invalid values are ignored.
    pub fn set_hand_breadth_prior(&mut self, breadth_m: f32) {
        if breadth_m.is_finite() && (0.060..=0.110).contains(&breadth_m) {
            self.hand_breadth_prior_m = breadth_m;
            self.reset();
        }
    }
    fn prior(&self) -> f32 {
        if self.hand_breadth_prior_m == 0.0 { PRIOR_MCP_BREADTH_M } else { self.hand_breadth_prior_m }
    }

    /// Reuse only the last accepted axial depth for a brief geometry dropout;
    /// reproject the current wrist ray so lateral motion continues. This is a
    /// short continuity fallback, not a fresh metric observation.
    pub fn recent_anchor(&self, image: &[Landmark; 21], camera: CameraIntrinsics, now: Instant) -> Option<[f32; 3]> {
        if !camera.valid() || now.saturating_duration_since(self.last_at?) > Duration::from_millis(150) {
            return None;
        }
        let z = self.depth_m?;
        let wrist = image[0];
        if !(-0.25..=1.25).contains(&wrist.x) || !(-0.25..=1.25).contains(&wrist.y) { return None; }
        let y_down = (wrist.y*camera.height-camera.cy)*z/camera.fy;
        Some([((wrist.x*camera.width-camera.cx)*z-camera.skew*y_down)/camera.fx,
            -y_down, -z])
    }

    pub fn estimate(
        &mut self,
        image: &[Landmark; 21],
        world: &[Landmark; 21],
        score: f32,
        camera: CameraIntrinsics,
        now: Instant,
    ) -> Option<DepthEstimate> {
        if !camera.valid() || !score.is_finite() || score < 0.45
            || image.iter().chain(world).any(|p| !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite()) {
            return None;
        }
        // MCP row spans are least coupled to finger articulation. Adjacent
        // spans add robust evidence; palm width is the primary anthropometric
        // anchor. Distal joints and wrist-to-tip are excluded (curl/articulation).
        const PAIRS: [(usize, usize); 6] = [(5,17), (5,9), (9,13), (13,17), (5,13), (9,17)];
        let scale = self.prior() / distance3(world[5], world[17]);
        if !scale.is_finite() || !(0.25..=2.5).contains(&scale) { return None; }
        let mut candidates = [0.0f32; 6];
        let mut n = 0usize;
        for (a,b) in PAIRS {
            if !(-0.25..=1.25).contains(&image[a].x) || !(-0.25..=1.25).contains(&image[a].y)
                || !(-0.25..=1.25).contains(&image[b].x) || !(-0.25..=1.25).contains(&image[b].y) { continue; }
            let dx = world[b].x - world[a].x;
            let dy = world[b].y - world[a].y;
            let dz = world[b].z - world[a].z;
            let d3 = (dx*dx + dy*dy + dz*dz).sqrt();
            let projected_fraction = (dx*dx + dy*dy).sqrt() / d3.max(1e-6);
            // Near edge-on spans have essentially no scale information. This
            // rejection is preferable to reporting a false near-camera jump.
            if !d3.is_finite() || d3 < 0.004 || projected_fraction < 0.28 { continue; }
            let px = (image[b].x - image[a].x) * camera.width;
            let py = (image[b].y - image[a].y) * camera.height;
            let observed_px = (px*px + py*py).sqrt();
            if !observed_px.is_finite() || observed_px < 4.0 { continue; }
            // With local 3D pose, compensate planar foreshortening: predicted
            // projected physical length in pixels is scale/Z * hypot(fx*dx,fy*dy).
            let z = scale * ((camera.fx*dx + camera.skew*dy).powi(2) + (camera.fy*dy).powi(2)).sqrt() / observed_px;
            if z.is_finite() && (MIN_DEPTH_M..=MAX_DEPTH_M).contains(&z) {
                candidates[n] = z;
                n += 1;
            }
        }
        if n < 3 { return None; }
        candidates[..n].sort_by(f32::total_cmp);
        let median = candidates[n/2];
        let mut deviations = [0.0f32; 6];
        for i in 0..n { deviations[i] = (candidates[i]-median).abs(); }
        deviations[..n].sort_by(f32::total_cmp);
        let mad = deviations[n/2];
        // Reject conflicting geometry (rotation/occlusion/model disagreement).
        if !median.is_finite() || mad > (0.18 * median).max(0.035) { return None; }
        let confidence = (score * (n as f32 / 6.0) * (1.0 - mad / median.max(0.01))).clamp(0.0, 1.0);
        if confidence < 0.25 { return None; }
        let mut z = median;
        if let (Some(old), Some(last)) = (self.depth_m, self.last_at) {
            let dt = now.saturating_duration_since(last).as_secs_f32().clamp(0.0, 0.1);
            if now.saturating_duration_since(last) > MAX_AGE {
                self.depth_m = None;
            } else {
                // A conservative physical speed gate rejects single-frame scale
                // collapses while allowing ordinary reaching motion.
                let max_step = 0.12 + 2.5 * dt;
                if (z-old).abs() > max_step { return None; }
                let alpha = 1.0 - (-dt / FILTER_TAU_S).exp();
                z = old + alpha * (z-old);
            }
        }
        self.depth_m = Some(z);
        self.last_at = Some(now);
        let wrist = image[0];
        if !(-0.25..=1.25).contains(&wrist.x) || !(-0.25..=1.25).contains(&wrist.y) { return None; }
        let u = wrist.x * camera.width;
        let v = wrist.y * camera.height;
        let y_down = (v-camera.cy) * z / camera.fy;
        Some(DepthEstimate {
            camera_point: [((u-camera.cx)*z-camera.skew*y_down)/camera.fx, -y_down, -z],
            axial_depth_m: z,
            confidence,
            uncertainty_m: z * (PRIOR_BREADTH_SIGMA_M / self.prior()),
            candidate_count: n as u8,
        })
    }
}
fn distance3(a: Landmark, b: Landmark) -> f32 {
    let x=a.x-b.x; let y=a.y-b.y; let z=a.z-b.z;
    (x*x+y*y+z*z).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cam() -> CameraIntrinsics { CameraIntrinsics{width:256.,height:192.,fx:180.,fy:180.,cx:128.,cy:96.,skew:0.} }
    // Create an in-plane MCP row, centered at wrist, with model-space dimensions
    // matching a 83 mm MCP breadth; project it at known camera Z.
    fn projected(z:f32, rotation:f32, width_scale:f32) -> ([Landmark;21],[Landmark;21]) {
        let mut image=[Landmark::default();21]; let mut world=[Landmark::default();21];
        let coords=[(5,-0.0415f32),(9,-0.014f32),(13,0.014f32),(17,0.0415f32)];
        for (i,x) in coords {
            let X=x*width_scale*rotation.cos(); let Z=x*width_scale*rotation.sin();
            world[i]=Landmark{x:X,y:0.,z:Z};
            image[i]=Landmark{x:0.5+cam().fx*X/(z+Z)/cam().width,y:0.5,z:0.};
        }
        // Wrist and center landmarks for viable root coordinate.
        world[0]=Landmark{x:0.,y:-0.04,z:0.}; image[0]=Landmark{x:0.5,y:0.6,z:0.};
        for i in [5usize,9,13,17] { image[i].y=0.5; }
        // The world MCP row width is the anthropometric width anchor.
        (image,world)
    }
    #[test] fn perspective_depth_and_anchor_are_mathematically_consistent() {
        let now=Instant::now(); let (i,w)=projected(0.65,0.0,1.0);
        let mut f=DepthFilter::default(); let e=f.estimate(&i,&w,0.99,cam(),now).unwrap();
        assert!((e.axial_depth_m-0.65).abs()<0.015, "{e:?}");
        assert!((e.camera_point[2]+e.axial_depth_m).abs()<1e-6);
        assert!((e.camera_point[0]-0.0).abs()<0.01);
    }
    #[test] fn model_pose_foreshortening_is_compensated_when_not_edge_on() {
        let now=Instant::now(); let (i,w)=projected(0.8,0.45,1.0);
        let mut f=DepthFilter::default();
        let e=f.estimate(&i,&w,0.99,cam(),now).unwrap();
        assert!((e.axial_depth_m-0.8).abs()<0.03, "{e:?}");
    }
    #[test] fn personal_size_prior_scales_depth_and_reports_anthropometric_uncertainty() {
        assert!(PRIOR_BREADTH_SIGMA_M / PRIOR_MCP_BREADTH_M > 0.14);
        let (i,w)=projected(0.6,0.,1.0);
        let mut f=DepthFilter::default();
        let e=f.estimate(&i,&w,0.9,cam(),Instant::now()).unwrap();
        assert!(e.uncertainty_m > e.axial_depth_m * 0.14);
        let mut f2=DepthFilter::default(); f2.set_hand_breadth_prior(PRIOR_MCP_BREADTH_M * 1.1);
        let z2=f2.estimate(&i,&w,0.9,cam(),Instant::now()).unwrap().axial_depth_m;
        assert!((z2/e.axial_depth_m-1.1).abs()<0.02);
        f2.set_hand_breadth_prior(0.5);
        assert!(f2.estimate(&i,&w,0.9,cam(),Instant::now()).unwrap().axial_depth_m < 0.7);
    }
    #[test] fn invalid_intrinsics_low_score_and_edge_on_geometry_fail_closed() {
        let (i,w)=projected(0.6,0.,1.0);
        let mut f=DepthFilter::default(); let mut bad=cam(); bad.fx=0.;
        assert!(f.estimate(&i,&w,0.9,bad,Instant::now()).is_none());
        assert!(f.estimate(&i,&w,0.2,cam(),Instant::now()).is_none());
        let (i,w)=projected(0.6,1.48,1.0);
        assert!(f.estimate(&i,&w,0.9,cam(),Instant::now()).is_none());
    }
    #[test] fn short_geometry_dropout_reuses_depth_but_reprojects_the_live_ray() {
        let t=Instant::now(); let (i,w)=projected(0.6,0.,1.0);
        let mut f=DepthFilter::default(); let first=f.estimate(&i,&w,0.9,cam(),t).unwrap();
        let mut moved=i; moved[0].x=0.7;
        let point=f.recent_anchor(&moved,cam(),t+Duration::from_millis(100)).unwrap();
        assert!(point[0] > first.camera_point[0]);
        assert!((point[2]-first.camera_point[2]).abs()<1e-6);
        assert!(f.recent_anchor(&moved,cam(),t+Duration::from_millis(151)).is_none());
    }
    #[test] fn short_dropout_rejects_jumps_but_resets_after_loss() {
        let t=Instant::now(); let (i,w)=projected(0.6,0.,1.0);
        let mut f=DepthFilter::default(); assert!(f.estimate(&i,&w,0.9,cam(),t).is_some());
        let (i2,w2)=projected(1.2,0.,1.0);
        assert!(f.estimate(&i2,&w2,0.9,cam(),t+Duration::from_millis(33)).is_none());
        assert!(f.estimate(&i2,&w2,0.9,cam(),t+Duration::from_secs(1)).is_some());
    }
}
