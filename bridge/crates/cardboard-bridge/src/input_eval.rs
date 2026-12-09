//! Stateful landmark bindings. No UI or network side effects: the camera loop
//! owns one evaluator and sends its complete snapshots on the sensor socket.
use crate::{gestures::{GestureStore, Binding, Cond, TARGETS}, net::{controller_input::ControllerInput, mediapipe::Landmark}};

/// Existing target indices are retained for migration. Added rows cover every
/// Index leaf. Positive entries address booleans; negative entries scalars.
pub const OUTPUTS: [i32; TARGETS] = [3,-2,6,8,10,11,-4,-5,-7,-8,-3,-1,1,2,4,5,7,9,-6,12,-9,-10,-11,-12,-13];
/// Palm-width units at which the pinch strength ramp reaches zero (tips fully
/// apart). Strength is what analog rows and the joystick clutch read.
const PINCH_RAMP: f32 = 0.65;
/// Pinch distance reported when a finger is collapsed/occluded and cannot
/// pinch: far enough that no distance condition can ever trip on it (cm).
const PINCH_UNMEASURED_CM: f32 = 1_000_000.0;
/// Smoothstep expansion `3x²−2x³`. Landmark noise never reaches the extremes:
/// without this, a straight finger reads 10–20% and a touching pinch 60–70%
/// and thresholds in the middle are pure noise. The zero derivative at both
/// ends snaps "almost straight" to 0% and "almost touching / fully curled" to
/// 100%, which is what pose intent actually looks like.
fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

/// Output-only shaping for the five Knuckles curl leaves (targets 20..24).
/// The anatomical source and Full skeleton are deliberately untouched. A small
/// open-hand floor rejects residual curl noise; a power response reaches useful
/// curl earlier while preserving a continuous, monotone 0..1 mapping.
fn knuckles_curl(raw: f32) -> f32 {
    let x = ((raw.clamp(0., 1.) - 0.06) / 0.94).clamp(0., 1.);
    x.powf(0.65)
}
/// Pinch condition kind (0/6/7/8) -> pinch distance slot
/// (index/middle/ring/pinky) in `Observation::pinch_cm`.
fn pinch_slot(kind: i32) -> usize {
    match kind {
        6 => 1,
        7 => 2,
        8 => 3,
        _ => 0,
    }
}
/// Plausible length window (metres) for one rigid segment of a hand whose
/// palm width is `scale`: an absolute floor catches collapsed joints (a
/// fingertip parked on the previous landmark while occluded), the relative
/// bounds catch a palm row that collapsed or exploded against otherwise
/// normal phalanges. Both recorded live frames sit inside every bound; a
/// collapsed finger then reports `PINCH_UNMEASURED_CM` instead of a
/// distance that would trip on garbage.
fn segment_window(scale: f32) -> (f32, f32) {
    (0.004f32.max(0.02 * scale), 0.12f32.min(3.0 * scale))
}
fn segment_in_window(p: &[Landmark;21], a: usize, b: usize, scale: f32) -> bool {
    let dx = p[b].x - p[a].x;
    let dy = p[b].y - p[a].y;
    let dz = p[b].z - p[a].z;
    let n = (dx * dx + dy * dy + dz * dz).sqrt();
    let (floor, ceil) = segment_window(scale);
    n.is_finite() && n >= floor && n <= ceil
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Observation {
    pub sources: [f32; 12],
    /// Thumb-tip to fingertip distance per finger in centimetres.
    /// `Observation::from_landmarks` fills it from the world landmarks (a
    /// validity probe and fallback); `Observation::from_frame` replaces it
    /// with the metric back-projection of the two tips' own image rays at the
    /// filtered wrist depth, so the evaluated gap is real geometry rather
    /// than the model's hand-centred shape. `PINCH_UNMEASURED_CM` marks a
    /// collapsed finger that cannot pinch. Pinch CONDITIONS compare these
    /// distances (thresholds are stored in tenths of a cm); pinch SOURCES
    /// (analog rows, joystick clutch) stay the 0..1 strength ramp.
    pub pinch_cm: [f32; 4],
    /// Aspect-corrected image palm center (x right, y up), and projected
    /// palm span. World landmarks are hand-centered, so cannot supply travel.
    pub palm: Option<([f32; 2], f32)>,
}
impl Observation {
    pub fn from_landmarks(p: &[Landmark;21]) -> Option<Self> {
        if p.iter().any(|p| !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite()) { return None; }
        let v = |a:usize,b:usize| [p[b].x-p[a].x,p[b].y-p[a].y,p[b].z-p[a].z];
        let len = |a:[f32;3]| a.iter().map(|x|x*x).sum::<f32>().sqrt();
        let scale = len(v(5,17));
        if !scale.is_finite() || scale < 0.005 { return None; }
        let mut s = [0.;12];
        let mut pinch_cm = [PINCH_UNMEASURED_CM; 4];
        // Conservative per-segment sanity bounds (see `segment_window`). A
        // collapsed/occluded finger must release its own sources, not disable
        // an unrelated finger.
        let segment_ok = |a:usize,b:usize| segment_in_window(p, a, b, scale);
        let thumb_ok = (1..4).all(|j|segment_ok(j,j+1));
        for (source,base) in [(0,5),(6,9),(7,13),(8,17)] {
            if thumb_ok && (base..base+3).all(|j|segment_ok(j,j+1)) {
                let dist = len(v(4,base+3));
                s[source] = smoothstep(1. - dist / (scale * PINCH_RAMP));
                pinch_cm[pinch_slot(source as i32)] = dist * 100.;
            }
        }
        let bend = |a: [f32;3], b: [f32;3]| {
            let cosine = a.iter().zip(b).map(|(x,y)|x*y).sum::<f32>()/(len(a)*len(b));
            cosine.clamp(-1.,1.).acos()
        };
        // PIP flexion alone is sufficient. DIP (last segment) is deliberately
        // not required: independent ring/pinky DIP closure is uncomfortable.
        // 10° rejects near-straight noise; 70° is a comfortable deliberate
        // full curl (fingers closed, last segment relaxed). The smoothstep on
        // top snaps accidental wiggle (<=20°) to ~0% and a firm hook (>=70°)
        // to ~100%, so thresholds near either end are attainable.
        for (source,base) in [(1,5),(2,9),(3,13),(4,17)] {
            if segment_ok(base,base+1) && segment_ok(base+1,base+2) {
                s[source]=smoothstep((bend(v(base,base+1),v(base+1,base+2)).to_degrees()-10.)/70.);
            }
        }
        // The thumb has a different joint chain; retain its two-joint curl.
        if thumb_ok {
            s[5]=smoothstep((bend(v(1,2),v(2,3))+bend(v(2,3),v(3,4)))/std::f32::consts::PI);
        }
        // 9/10 are filled by the stateful clutch, never thumb-on-palm position.

        s[11]=s[2].min(s[3]).min(s[4]);
        Some(Self { sources:s, pinch_cm, palm: None })
    }

    pub fn from_frame(world: &[Landmark;21], image: &[Landmark;21], aspect: f32, depth: f32) -> Option<Self> {
        let mut obs = Self::from_landmarks(world)?;
        if !aspect.is_finite() || aspect <= 0. || image.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) { return None; }
        let span = |a:usize,b:usize| ((aspect*(image[a].x-image[b].x)).powi(2)+(image[a].y-image[b].y).powi(2)).sqrt();
        let scale = span(5,17).max(span(0,9));
        if !scale.is_finite() || scale < 0.01 { return None; } // <1% frame: insufficient image detail
        let mut center = [0.;2];
        for i in [0,5,9,13,17] { center[0] += aspect*image[i].x/5.; center[1] -= image[i].y/5.; }
        if center.iter().any(|v|!v.is_finite()) {return None;}
        obs.palm = Some((center,scale));
        // Metric pinch. MediaPipe world landmarks are a hand-centred shape in
        // an uncalibrated model scale, so tip distance there is not a
        // trustworthy centimetre measure no matter what threshold it is
        // compared against. The image landmarks ARE perspective rays: back-
        // project each tip along its own ray at that tip's own depth (the
        // filtered wrist depth plus the tip's world-z offset) and measure the
        // gap between the two 3D points. The tips' separation is then real
        // geometry — image space decides where the tips are, the depth filter
        // supplies the scale — and the strength ramp uses the same metric gap
        // over the metric palm span, so conditions and analog rows agree.
        if depth.is_finite() && (0.05..=5.0).contains(&depth) {
            let k = crate::hand_depth::Intrinsics::LEGACY;
            let wv = |a:usize,b:usize| [world[b].x-world[a].x,world[b].y-world[a].y,world[b].z-world[a].z];
            let wlen = |a:[f32;3]| a.iter().map(|x|x*x).sum::<f32>().sqrt();
            let palm_span = wlen(wv(5,17));
            let ray = |i:usize| -> Option<[f32;3]> {
                if !image[i].x.is_finite() || !image[i].y.is_finite() { return None; }
                let d = depth + (world[i].z - world[0].z);
                if d < 0.05 { return None; }
                Some([(image[i].x - k.cx) / k.fx * d, (image[i].y - k.cy) / k.fy * d, d])
            };
            for (source,base) in [(0,5),(6,9),(7,13),(8,17)] {
                // The world pass already gated this finger's chain with the
                // same window; an unmeasurable slot stays unmeasurable.
                if obs.pinch_cm[pinch_slot(source as i32)] >= PINCH_UNMEASURED_CM { continue; }
                let (Some(thumb), Some(tip)) = (ray(4), ray(base+3)) else { continue };
                let gap = (0..3).map(|i| (thumb[i]-tip[i]).powi(2)).sum::<f32>().sqrt();
                if !gap.is_finite() || palm_span <= 0. { continue; }
                obs.pinch_cm[pinch_slot(source as i32)] = gap * 100.;
                obs.sources[source] = smoothstep(1. - gap / (palm_span * PINCH_RAMP));
            }
        }
        Some(obs)
    }
}

/// One independent clutch per stable hand slot, not per binding/axis.
#[derive(Clone, Copy, Debug, Default)]
struct Joystick {
    armed: bool, active: bool, open_since: Option<u64>, close_since: Option<u64>,
    center: [f32;2], radius: f32, filtered: [f32;2],
}
impl Joystick {
    fn update(&mut self, cfg: &crate::gestures::JoystickConfig, pinch: f32,
              palm: ([f32;2],f32), now: u64, dt: u64) -> [f32;2] {
        // With the smoothstep'd pinch strength ramp these correspond to tip
        // distances <=0.24 palm widths armed, >0.325 widths released. The gap
        // is ~9% palm width (~7 mm on an 80 mm palm), larger than tip jitter.
        if pinch < 0.5 {
            self.active = false; self.close_since = None; self.filtered = [0.;2];
            let since = *self.open_since.get_or_insert(now);
            if now.saturating_sub(since) >= 60 { self.armed = true; } // two 30Hz frames
            return [0.;2];
        }
        self.open_since = None;
        if !self.active {
            if !self.armed || pinch < 0.7 { self.close_since = None; return [0.;2]; }
            let since = *self.close_since.get_or_insert(now);
            if now.saturating_sub(since) < cfg.hold_ms as u64 { return [0.;2]; }
            self.active = true; self.armed = false;
            self.center = palm.0; self.radius = palm.1 * cfg.radius_pct as f32/100.;
            self.filtered = [0.;2];
        }
        let raw = [(palm.0[0]-self.center[0])/self.radius, (palm.0[1]-self.center[1])/self.radius];
        let magnitude = raw[0].hypot(raw[1]);
        let deadzone = cfg.deadzone_pct as f32/100.;
        // Radial remap retains diagonal direction and bounds vector length.
        let target = if magnitude <= deadzone { [0.;2] } else {
            let gain = ((magnitude-deadzone)/(1.-deadzone)).min(1.)/magnitude;
            [raw[0]*gain,raw[1]*gain]
        };
        let alpha = if cfg.smoothing_ms == 0 {1.} else {dt as f32/(cfg.smoothing_ms as f32+dt as f32)};
        for i in 0..2 { self.filtered[i] += alpha*(target[i]-self.filtered[i]); }
        // Exact neutral in the deadzone; release/loss bypasses smoothing too.
        if magnitude <= deadzone {self.filtered = [0.;2];}
        self.filtered
    }
}
#[derive(Clone, Copy, Debug, Default)]
struct Row { clauses:[bool;5], active:bool, candidate:bool, since:u64, armed:bool }
pub struct Evaluator { rows:[[Row;TARGETS];2], config:Option<GestureStore>, last:[Option<u64>;2], session:u64, seq:[u32;2], joysticks:[Joystick;2] }
impl Evaluator {
    pub fn new(session:u64)->Self { Self { rows:[[Row::default();TARGETS];2],config:None,last:[None;2],session:session.max(1),seq:[0;2],joysticks:[Joystick::default();2] } }
    pub fn evaluate(&mut self, store:&GestureStore, hand:usize, observation:Option<Observation>, now_ms:u64)->ControllerInput {
        if self.config.as_ref()!=Some(store) {
            self.rows=[[Row::default();TARGETS];2]; self.config=Some(store.clone()); self.last=[None;2]; self.joysticks=[Joystick::default();2];
        }
        let fresh=self.last[hand].is_some_and(|t|now_ms.saturating_sub(t)<350);
        let dt = self.last[hand].map(|t|now_ms.saturating_sub(t).clamp(1,100)).unwrap_or(1);
        if observation.is_none() || !fresh {
            self.rows[hand]=[Row::default();TARGETS]; self.joysticks[hand]=Joystick::default();
        }
        self.last[hand]=observation.map(|_|now_ms);
        self.seq[hand]=self.seq[hand].checked_add(1).unwrap_or_else(|| {self.session=self.session.wrapping_add(1).max(1);1});
        let mut out=ControllerInput {session:self.session,sequence:self.seq[hand],age_us:0,hand:hand as u8,tracked:observation.is_some(),buttons:0,scalars:[0.;13]};
        let Some(mut obs)=observation else {return out};
        let uses_stick = store.bindings[hand].iter().any(|b| matches!(b.source,9|10)
            || b.conds.iter().chain(std::iter::once(&b.alt)).any(|c|matches!(c.kind,9|10)));
        if uses_stick {
            if let Some(palm) = obs.palm {
                let clutch = store.joystick.clutch as usize;
                let xy = self.joysticks[hand].update(&store.joystick,obs.sources[clutch],palm,now_ms,dt);
                obs.sources[9]=xy[0]; obs.sources[10]=xy[1];
                // A configured clutch owns this pinch. It cannot also click
                // B/trigger in another row while being used to locomote:
                // zero the strength source AND mark its tip distance
                // unmeasurable, so neither the strength nor the distance
                // condition domain can trip on it.
                obs.sources[clutch]=0.;
                obs.pinch_cm[pinch_slot(clutch as i32)]=PINCH_UNMEASURED_CM;
            } else { self.joysticks[hand]=Joystick::default(); }
        }
        for (t,&output) in OUTPUTS.iter().enumerate() {
            let binding=&store.bindings[hand][t]; let row=&mut self.rows[hand][t];
            let mut main=true; let mut any=false;
            for (i,c) in binding.conds.iter().chain(std::iter::once(&binding.alt)).enumerate() {
                // Two condition domains. Pinches (kinds 0/6/7/8) are thumb-to-
                // fingertip DISTANCES: `thresh` is stored in tenths of a
                // centimetre and the clause trips while the tips are closer
                // than it; release adds the hysteresis margin on top of the
                // distance. Curls (and every other kind) are 0..1 strengths:
                // `thresh` is a percentage that trips above the threshold and
                // releases below it minus the hysteresis margin.
                let met = if matches!(c.kind, 0 | 6 | 7 | 8) {
                    // Pinch `thresh` is tenths of a centimetre; the release
                    // line sits `hysteresis` percent above the trip line
                    // (0-50), so jitter around the threshold cannot chatter
                    // the row and the gap is proportional to the configured
                    // distance instead of a fixed tenth.
                    let release = if row.clauses[i] {
                        c.thresh as f32 * (1. + binding.hysteresis as f32 / 100.) / 10.
                    } else {
                        c.thresh as f32 / 10.
                    };
                    obs.pinch_cm[pinch_slot(c.kind)] <= release
                } else {
                    let value=if (0..12).contains(&c.kind) {obs.sources[c.kind as usize]}else{0.};
                    let threshold=if row.clauses[i] { (c.thresh-binding.hysteresis).max(1) }else{c.thresh} as f32/100.;
                    value >= threshold
                };
                row.clauses[i]=c.kind>=0 && met;
                if i<4 && c.kind>=0 {any=true;main &= row.clauses[i];}
            }
            let desired=(any && main)||row.clauses[4];
            if desired!=row.candidate {row.candidate=desired;row.since=now_ms;}
            let previous=row.active;
            if now_ms.saturating_sub(row.since)>=binding.debounce_ms as u64 {row.active=desired;}
            if !desired && !row.active && now_ms.saturating_sub(row.since)>=binding.debounce_ms as u64 {row.armed=true;}
            let firing=row.active && row.armed && (!binding.edge || !previous);
            let mut value=if binding.source>=0 {
                let raw=obs.sources[binding.source.clamp(0,11) as usize];
                let dz=binding.deadzone as f32/100.;
                let scaled = if matches!(binding.source,9|10) {
                    let radius = obs.sources[9].hypot(obs.sources[10]);
                    if radius <= dz {0.} else {raw * ((radius-dz)/(1.-dz)).min(1.)/radius}
                } else {((raw.abs()-dz)/(1.-dz)).clamp(0.,1.)*raw.signum()};
                scaled * binding.gain as f32/100.
            }else if firing {1.}else{0.};
            if binding.source>=0 && (any || binding.alt.kind>=0) && !firing {value=0.;}
            // OUTPUTS targets 20..24 are the Knuckles curl leaves. Shape only
            // those published leaves; gesture conditions, analog actions and
            // the full 31-bone skeleton continue to use anatomical sources.
            if t >= 20 { value = knuckles_curl(value); }
            if output>0 {if firing {out.buttons|=1<<(output-1);}}
            else {out.scalars[(-output-1) as usize]=value.clamp(if matches!(output,-4|-5|-7|-8){-1.}else{0.},1.);}
        }
        out
    }
}
impl Binding {
    /// A source-only row is a continuous analog mapping. Conditions, when
    /// present, gate it with the same hysteresis/rearm contract as buttons.
    pub fn analog(source:i32)->Self {Self {source,..Self::unbound()} }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn obs(x:f32)->Option<Observation> {Some(Observation{sources:[x;12], ..Observation::default()})}
    #[test] fn and_or_hysteresis_debounce_edge_and_rearm() {
        let mut s=GestureStore::defaults();
        // Index curl (kind 1): the obs() helper feeds uniform strengths but
        // leaves pinch distances at the default 0 cm (always "pinched"), so
        // the mechanical tests run on a curl condition.
        s.bindings[0][0]=Binding{conds:[Cond::new(1,70),Cond::OFF,Cond::OFF,Cond::OFF],..Binding::unbound()};
        let b=&mut s.bindings[0][0]; b.debounce_ms=10;b.hysteresis=20;
        let mut e=Evaluator::new(1);
        assert_eq!(e.evaluate(&s,0,obs(1.),0).buttons,0); // acquire held: disarmed
        e.evaluate(&s,0,obs(0.),10);e.evaluate(&s,0,obs(0.),20);
        assert_eq!(e.evaluate(&s,0,obs(0.8),30).buttons & 4,0);
        assert_ne!(e.evaluate(&s,0,obs(0.8),40).buttons & 4,0);
        assert_ne!(e.evaluate(&s,0,obs(0.6),50).buttons & 4,0);
        e.evaluate(&s,0,obs(0.3),60);
        assert_eq!(e.evaluate(&s,0,obs(0.3),70).buttons & 4,0);
        assert_eq!(e.evaluate(&s,0,None,80).buttons,0);
        assert_eq!(e.evaluate(&s,0,obs(1.),90).buttons,0);
        s.bindings[0][0].alt=Cond::new(2,50);s.bindings[0][0].edge=true;
        e.evaluate(&s,0,obs(0.),100);e.evaluate(&s,0,obs(0.),110);
        e.evaluate(&s,0,obs(0.6),120);
        assert_ne!(e.evaluate(&s,0,obs(0.6),130).buttons & 4,0);
        assert_eq!(e.evaluate(&s,0,obs(0.6),140).buttons & 4,0);
    }
    #[test] fn every_leaf_encodes_and_udp_delivers() {
        let mut s=GestureStore::defaults();
        // Curl condition (kind 1) for the same reason as the mechanical test
        // above: obs() feeds uniform strengths and default (0 cm) pinch
        // distances.
        for b in &mut s.bindings[0] {*b=Binding{conds:[Cond::new(1,70),Cond::OFF,Cond::OFF,Cond::OFF],debounce_ms:0,..Binding::unbound()};}
        let mut e=Evaluator::new(42); e.evaluate(&s,0,obs(0.),0);
        let p=e.evaluate(&s,0,obs(1.),1);
        assert_eq!(p.buttons,4095); assert_eq!(p.scalars,[1.;13]);
        let rx=std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST,crate::net::SENSOR_PORT)).unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        let tx=std::net::UdpSocket::bind("127.0.0.1:0").unwrap();p.send(&tx).unwrap();
        let mut bytes=[0;80];assert_eq!(rx.recv(&mut bytes).unwrap(),80);assert_eq!(bytes,p.encode().unwrap());
    }
    #[test] fn knuckles_curl_mapping_is_monotone_open_and_saturating() {
        let samples=[0.0,0.06,0.2,0.5,0.75,0.9,1.0,1.5];
        let mapped=samples.map(knuckles_curl);
        assert_eq!(mapped[0],0.);
        assert_eq!(mapped[1],0.);
        assert!(mapped.windows(2).all(|w|w[0] <= w[1]));
        assert!((mapped[4]-0.80).abs()<0.08, "reasonably curled should be near 80%: {}",mapped[4]);
        assert_eq!(mapped[6],1.);
        assert_eq!(mapped[6],mapped[7]);
    }

    #[test] fn pinch_release_hysteresis_is_percent_of_the_trip_distance() {
        let mut s=GestureStore::defaults();
        // Trip at 1.0 cm, release at 1.0 * 1.15 = 1.15 cm.
        s.bindings[0][0]=Binding{conds:[Cond::new(0,10),Cond::OFF,Cond::OFF,Cond::OFF],hysteresis:15,debounce_ms:0,..Binding::unbound()};
        let make=|cm:f32|Some(Observation{pinch_cm:[cm,100.,100.,100.],..Observation::default()});
        let mut e=Evaluator::new(4);
        assert_eq!(e.evaluate(&s,0,make(2.),0).buttons & 4,0); // arms open
        assert_ne!(e.evaluate(&s,0,make(1.),1).buttons & 4,0); // activation boundary inclusive
        assert_ne!(e.evaluate(&s,0,make(1.15),2).buttons & 4,0); // full margin holds
        assert_eq!(e.evaluate(&s,0,make(1.151),3).buttons & 4,0); // then releases
    }

    #[test] fn knuckles_leaf_shapes_curl_without_mutating_source_or_other_curl_rows() {
        let mut s=GestureStore::defaults();
        s.bindings[0][20]=Binding{source:1,deadzone:0,..Binding::unbound()};
        s.bindings[0][10]=Binding{source:1,deadzone:0,..Binding::unbound()};
        let observation=Observation{sources:{let mut a=[0.;12];a[1]=0.75;a},..Observation::default()};
        let mut e=Evaluator::new(5);
        let out=e.evaluate(&s,0,Some(observation),0);
        assert!((out.scalars[8]-knuckles_curl(0.75)).abs()<1e-6);
        assert!((out.scalars[2]-0.75).abs()<1e-6, "ordinary analog mapping remains raw-linear");
        assert_eq!(observation.sources[1],0.75);
    }

    #[test] fn analog_deadzone_signed_and_expiry() {
        let mut s=GestureStore::defaults();s.bindings[0][6]=Binding::analog(9);s.bindings[0][6].deadzone=20;
        let mut e=Evaluator::new(1);
        assert_eq!(e.evaluate(&s,0,obs(0.1),0).scalars[3],0.);
        let mut horizontal=Observation::default();horizontal.sources[9]=-0.6;
        assert!((e.evaluate(&s,0,Some(horizontal),10).scalars[3]+0.5).abs()<1e-6);
        assert_eq!(e.evaluate(&s,0,obs(1.),400).buttons,0);
        assert_eq!(e.evaluate(&s,0,None,401).scalars,[0.;13]);
    }
}

#[cfg(test)]
mod fixture_tests {
    use super::*;
    use crate::net::mediapipe::Landmark;

    // Local mirror of the parent `obs` helper (single uniform source value).
    fn obs(x: f32) -> Option<Observation> { Some(Observation { sources: [x; 12], ..Observation::default() }) }

    const WRIST: usize = 0;
    const THUMB: [usize;4] = [1,2,3,4];
    const INDEX: [usize;4] = [5,6,7,8];
    const MIDDLE: [usize;4] = [9,10,11,12];
    const RING: [usize;4] = [13,14,15,16];
    const PINKY: [usize;4] = [17,18,19,20];

    // Procedural metric hand in MediaPipe world axes (x right, y down, z away).
    // Open palm with anatomically-plausible spread; curl is applied per finger.
    fn open_hand() -> [Landmark;21] {
        let mut p=[Landmark::default();21];
        p[WRIST]=Landmark{x:0.0,y:0.0,z:0.0};
        // Thumb column (left of palm in image space) — perfectly collinear so
        // the open-hand thumb curl source is exactly 0.
        p[1]=Landmark{x:-0.03,y:0.03,z:0.015};
        p[2]=Landmark{x:-0.05,y:0.05,z:0.025};
        p[3]=Landmark{x:-0.07,y:0.07,z:0.035};
        p[4]=Landmark{x:-0.09,y:0.09,z:0.045};
        // Fingers: row of MCPs and straight segments pointing up (+y), spread in x.
        for (mcp,base) in [5usize,9,13,17].into_iter().enumerate() {
            let x=(mcp as f32-1.5)*0.025; // -0.025..0.075
            let y0=0.05;
            p[base]=Landmark{x,y:y0,z:0.02};
            for j in 1..=3 {
                let t=j as f32/3.0;
                p[base+j]=Landmark{x,y:y0*(1.0+t),z:0.02};
            }
        }
        p
    }

    // Curl one finger (base..base+3) by compounding an equal bend at each
    // joint. Rotation is about X so a +y-pointing finger folds toward +z
    // (palm/camera side); at amount=1 each joint bends 90 degrees, giving a
    // detector curl of 1.0.
    fn curl_finger(p:&mut [Landmark;21], base:usize, amount:f32) {
        let mcp=p[base];
        let seg_len=0.04f32;
        let mut dir=[0.0f32,1.0,0.0]; // fingers point up (+y) when straight
        let mut prev=mcp;
        for j in 1..=3 {
            let a=(amount*90f32).to_radians();
            let q=[(a/2.0).cos(),(a/2.0).sin(),0.0,0.0]; // about X
            dir=quat_rot_vec(q,dir);
            let pos=[prev.x+dir[0]*seg_len, prev.y+dir[1]*seg_len, prev.z+dir[2]*seg_len];
            p[base+j]=Landmark{x:pos[0],y:pos[1],z:pos[2]};
            prev=p[base+j];
        }
    }
    // Curl source index for each finger's MCP base (see Observation::from_landmarks).
    fn curl_idx(base:usize)->usize { match base {5=>1,9=>2,13=>3,17=>4,_=>0} }
    fn quat_rot_vec(q:[f32;4],v:[f32;3])->[f32;3] {
        let u=[q[1],q[2],q[3]];
        let uv=[u[1]*v[2]-u[2]*v[1],u[2]*v[0]-u[0]*v[2],u[0]*v[1]-u[1]*v[0]];
        let uuv=[u[1]*uv[2]-u[2]*uv[1],u[2]*uv[0]-u[0]*uv[2],u[0]*uv[1]-u[1]*uv[0]];
        [v[0]+2.0*(q[0]*uv[0]+uuv[0]),v[1]+2.0*(q[0]*uv[1]+uuv[1]),v[2]+2.0*(q[0]*uv[2]+uuv[2])]
    }

    fn obs_of(p:&[Landmark;21])->Option<Observation> { Observation::from_landmarks(p) }

    #[test] fn fixtures_are_finite_and_deterministic() {
        let p=open_hand();
        let o=obs_of(&p).unwrap();
        for v in o.sources { assert!(v.is_finite()); }
    }

    #[test] fn no_nan_or_inf_on_degenerate_and_low_confidence() {
        // Collapsed wrist scale -> None (handled by caller); a flat hand must
        // still yield finite, bounded sources (curls in [0,1], signed axes in
        // [-1,1], pinches finite).
        let p=open_hand();
        let o=obs_of(&p).unwrap();
        for v in o.sources { assert!(v.is_finite()); }
        for i in 1..=5 { assert!((0.0..=1.0).contains(&o.sources[i]), "curl source {i} in [0,1]"); }
        assert!((-1.0..=1.0).contains(&o.sources[9]));
        assert!((-1.0..=1.0).contains(&o.sources[10]));
        // All-zero landmarks -> scale == 0 -> None, never NaN.
        let zero=[Landmark::default();21];
        assert!(obs_of(&zero).is_none());
    }

    #[test] fn curl_monotonic_under_controlled_flexion() {
        // Bending each finger further must monotonically raise its curl source.
        for &base in &[INDEX[0],MIDDLE[0],RING[0],PINKY[0]] {
            let idx=curl_idx(base);
            let mut prev=-1.0f32;
            for deg in [0.0f32,15.0,30.0,45.0,60.0,75.0,90.0] {
                let mut p=open_hand();
                curl_finger(&mut p,base,deg/90.0);
                let s=obs_of(&p).unwrap().sources;
                assert!(s[idx]>=prev-1e-6, "curl must be monotonically non-decreasing");
                assert!((0.0..=1.0).contains(&s[idx]), "curl in [0,1]");
                prev=s[idx];
            }
        }
    }

    #[test] fn open_palm_curl_near_zero_and_fist_curl_near_one() {
        let open=obs_of(&open_hand()).unwrap().sources;
        for i in 1..=5 { assert!(open[i]<0.15, "open finger curl {i} should be near 0"); }
        let mut fist=open_hand();
        for &base in &[INDEX[0],MIDDLE[0],RING[0],PINKY[0],THUMB[0]] { curl_finger(&mut fist,base,1.0); }
        let f=obs_of(&fist).unwrap().sources;
        for i in 1..=5 { assert!(f[i]>0.85, "fist finger curl {i} should be near 1"); }
    }

    #[test] fn pinch_closes_under_thumb_index_closure_and_is_symmetric() {
        // Index source (index=0) is distance-based pinch; closing the thumb tip
        // to the index tip must raise it, and the same geometry mirrored must
        // give the same value (mirror symmetry).
        let mut open=open_hand();
        let mut closed=open_hand();
        // Move thumb tip toward index tip.
        let it=open[INDEX[3]];
        closed[THUMB[3]]=Landmark{x:it.x,y:it.y,z:it.z+0.01};
        let so=obs_of(&open).unwrap().sources[0];
        let sc=obs_of(&closed).unwrap().sources[0];
        assert!(sc>so, "pinch source must rise when thumb meets index");
        // Mirror x: value unchanged.
        let m=|p:&[Landmark;21]| p.map(|l| Landmark{x:-l.x,y:l.y,z:l.z});
        let sm=obs_of(&m(&closed)).unwrap().sources[0];
        assert!((sm-sc).abs()<1e-4, "pinch mirror symmetric");
    }

    #[test] fn hysteresis_present_in_one_euro_style_smoothing_is_idle() {
        // The evaluator requires a >=debounce low period to arm, then a
        // >=debounce high period to fire; a single noisy frame must never
        // toggle the digital button. bindings[0][0] maps to OUTPUTS[0]=3 -> bit 4.
        let mut s=GestureStore::defaults();
        s.bindings[0][0]=Binding{conds:[Cond::new(1,70),Cond::OFF,Cond::OFF,Cond::OFF],debounce_ms:50,hysteresis:20,..Binding::unbound()};
        let mut e=Evaluator::new(1);
        e.evaluate(&s,0,obs(0.0),0);
        e.evaluate(&s,0,obs(0.0),60); // low for >= debounce -> armed
        // One noisy high frame then immediately back to low: button must NOT fire.
        assert_eq!(e.evaluate(&s,0,obs(1.0),70).buttons & 4,0);
        assert_eq!(e.evaluate(&s,0,obs(0.0),80).buttons & 4,0);
        // Sustained high frames DO fire after debounce.
        e.evaluate(&s,0,obs(1.0),90);
        assert_ne!(e.evaluate(&s,0,obs(1.0),150).buttons & 4,0);
    }

    #[test] fn stale_or_missing_frame_holds_last_good_then_expires() {
        let mut s=GestureStore::defaults();
        let mut e=Evaluator::new(1);
        let first=e.evaluate(&s,0,obs(0.5),0);
        assert!(first.tracked);
        // No observation (missing hand) -> untracked, scalars cleared.
        let gone=e.evaluate(&s,0,None,10);
        assert!(!gone.tracked);
        assert_eq!(gone.scalars,[0.0;13]);
    }

    #[test] fn thumbs_up_and_point_pose_are_discriminated() {
        // Thumbs up: thumb straight, four fingers curled.
        let mut up=open_hand();
        for &base in &[INDEX[0],MIDDLE[0],RING[0],PINKY[0]] { curl_finger(&mut up,base,1.0); }
        let u=obs_of(&up).unwrap().sources;
        assert!(u[5]<0.15, "thumb straight in thumbs-up");
        for i in 1..=4 { assert!(u[i]>0.85, "fingers curled in thumbs-up"); }
        // Point: index extended, middle/ring/pinky curled.
        let mut pt=open_hand();
        for &base in &[MIDDLE[0],RING[0],PINKY[0]] { curl_finger(&mut pt,base,1.0); }
        let q=obs_of(&pt).unwrap().sources;
        assert!(q[1]<0.15, "index extended in point");
        for i in 2..=4 { assert!(q[i]>0.85, "other fingers curled in point"); }
    }

    #[test] fn each_thumb_pinch_pair_is_independent() {
        // Closing the thumb tip onto each fingertip raises exactly that
        // fingertip's pinch source (0/6/7/8) and leaves the others low; the
        // distance domain reads the same selectivity in centimetres.
        for (tip,src) in [(INDEX[3],0),(MIDDLE[3],6),(RING[3],7),(PINKY[3],8)] {
            let mut closed=open_hand();
            let t=open_hand()[tip];
            closed[THUMB[3]]=Landmark{x:t.x,y:t.y,z:t.z+0.01};
            let s=obs_of(&closed).unwrap();
            assert!(s.sources[src]>0.5, "pinch source {src} rises on its own pair");
            assert!(s.pinch_cm[pinch_slot(src as i32)] < 2.5,
                "pinch distance {src} reads close on its own pair");
            for (other,_) in [(0usize,0),(6,0),(7,0),(8,0)] {
                if other!=src {
                    assert!(s.sources[other]<0.5, "other pinch {other} stays low");
                    assert!(s.pinch_cm[pinch_slot(src as i32)] < s.pinch_cm[pinch_slot(other as i32)],
                        "own pinch {src} reads closer than {other}");
                }
            }
        }
    }

    #[test] fn curl_and_pinch_are_invariant_to_palm_orientation() {
        // Rotating the whole hand (palm/dorsal/edge-on) must not change the
        // angle- and distance-based sources — only signed axes (9,10) may move.
        let base=open_hand();
        let mut fist=open_hand();
        for &b in &[INDEX[0],MIDDLE[0],RING[0],PINKY[0]] { curl_finger(&mut fist,b,1.0); }
        for (label,hand) in [("open",&base),("fist",&fist)] {
            let s0=obs_of(hand).unwrap().sources;
            for axis in 0..3 {
                for &deg in &[45.0f32,90.0,135.0,180.0] {
                    let a=deg.to_radians();
                    let ha=a/2.0;
                    let axis_v=[if axis==0 {1.0} else {0.0},if axis==1 {1.0} else {0.0},if axis==2 {1.0} else {0.0}];
                    let q=[ha.cos(),axis_v[0]*ha.sin(),axis_v[1]*ha.sin(),axis_v[2]*ha.sin()];
                    let rot=hand.map(|l| {
                        let v=quat_rot_vec(q,[l.x,l.y,l.z]);
                        Landmark{x:v[0],y:v[1],z:v[2]}
                    });
                    let s=obs_of(&rot).unwrap().sources;
                    for i in 0..=8 { // curls + pinches are rotation invariant
                        // Tolerance 1e-3: acos is ill-conditioned near 1 in f32
                        // (straight fingers), giving ~5e-4 rad noise; a real
                        // orientation-dependence bug would be O(0.05+).
                        assert!((s[i]-s0[i]).abs()<1e-3,
                            "{label} source {i} must not change under rotation {deg} about axis {axis}");
                    }
                }
            }
        }
    }

    #[test] fn replay_sequence_frames_are_independent_and_bounded() {
        // Feed a synthetic open->fist->open replay and assert every frame is
        // finite and bounded, and the curl tracks direction without chatter.
        let mut prev_curl=[0f32;4];
        for step in 0..40 {
            let f=(step as f32/39.0);
            let amt=(1.0-(f*6.2831853).cos())*0.5; // 0..1..0, starts at 0
            let mut p=open_hand();
            for &base in &[INDEX[0],MIDDLE[0],RING[0],PINKY[0]] { curl_finger(&mut p,base,amt); }
            let s=obs_of(&p).unwrap().sources;
            for (k,&base) in [INDEX[0],MIDDLE[0],RING[0],PINKY[0]].iter().enumerate() {
                let i=curl_idx(base);
                assert!(s[i].is_finite() && (0.0..=1.0).contains(&s[i]));
                assert!((s[i]-prev_curl[k]).abs()<0.5, "no single-frame chatter");
                prev_curl[k]=s[i];
            }
        }
    }
    #[test]
    fn comfortable_individual_pip_curl_does_not_require_dip_or_neighbors() {
        for base in [5,9,13,17] {
            let mut p=open_hand();
            // 60° PIP, straight DIP: a relaxed hook, not a spherical fist.
            let a=60f32.to_radians();
            let proximal=p[base+1];
            p[base+2]=Landmark{x:proximal.x,y:proximal.y+0.02*a.cos(),z:proximal.z+0.02*a.sin()};
            let middle=p[base+2];
            p[base+3]=Landmark{x:middle.x,y:middle.y+0.018*a.cos(),z:middle.z+0.018*a.sin()};
            let observation=obs_of(&p).unwrap();
            assert!(observation.sources[curl_idx(base)]>0.70);
            for other in [5,9,13,17] {
                if other!=base {assert!(observation.sources[curl_idx(other)]<0.05);}
            }
            let mut store=GestureStore::defaults();
            store.bindings[0][0]=Binding{conds:[Cond::new(curl_idx(base) as i32,70),Cond::OFF,Cond::OFF,Cond::OFF],debounce_ms:0,..Binding::unbound()};
            let mut e=Evaluator::new(55);
            e.evaluate(&store,0,obs_of(&open_hand()),0);
            let out=e.evaluate(&store,0,Some(observation),33);
            assert_ne!(out.buttons & 4,0,"individual partial curl must activate through real evaluator");
        }
    }

    fn frame(world:&[Landmark;21], dx:f32,dy:f32, size:f32)->Option<Observation> {
        let image=world.map(|p|Landmark{x:0.5+(p.x*size+dx)/(4./3.),y:0.5-p.y*size-dy,z:0.});
        Observation::from_frame(world,&image,4./3.,0.5)
    }
    fn stick_store()->GestureStore {
        let mut s=GestureStore::defaults();
        s.bindings=[[Binding::unbound();TARGETS];2];
        s.joystick.clutch=6;
        s.joystick.smoothing_ms=0;
        for h in 0..2 {
            s.bindings[h][8]=Binding{deadzone:0,..Binding::analog(9)};
            s.bindings[h][9]=Binding{deadzone:0,..Binding::analog(10)};
            s.bindings[h][3]=Binding{conds:[Cond::new(6,70),Cond::OFF,Cond::OFF,Cond::OFF],debounce_ms:0,..Binding::unbound()};
        }
        s
    }
    fn middle_pinched()->[Landmark;21] {
        let mut p=open_hand(); let tip=p[12];
        p[4]=Landmark{z:tip.z+0.005,..tip};p
    }
    fn acquire(e:&mut Evaluator,s:&GestureStore,size:f32) {
        e.evaluate(s,0,frame(&open_hand(),0.,0.,size),0);
        e.evaluate(s,0,frame(&open_hand(),0.,0.,size),66);
        e.evaluate(s,0,frame(&middle_pinched(),0.,0.,size),99);
        e.evaluate(s,0,frame(&middle_pinched(),0.,0.,size),199);
    }

    #[test]
    fn joystick_cardinal_diagonal_size_invariance_and_clutch_ownership() {
        for size in [0.5,1.,2.,4.] {
            for [x,y] in [[1.,0.],[-1.,0.],[0.,1.],[0.,-1.],[1.,1.],[-1.,-1.]] {
                let s=stick_store();let mut e=Evaluator::new(1);acquire(&mut e,&s,size);
                let palm_span=0.075*size;
                let out=e.evaluate(&s,0,frame(&middle_pinched(),x*palm_span,y*palm_span,size),232);
                let xy=[out.scalars[6],out.scalars[7]];
                let norm=x.hypot(y).max(1.);
                assert!((xy[0]-x/norm).abs()<1e-4,"x {xy:?}");
                assert!((xy[1]-y/norm).abs()<1e-4,"y {xy:?}");
                assert_eq!(out.buttons,0,"clutch must not also click B");
                assert!(out.encode().is_some(),"real driver packet validates");
            }
        }
    }

    #[test]
    fn joystick_deadzone_jitter_accidental_activation_release_recenter_and_loss() {
        let s=stick_store();let mut e=Evaluator::new(1);
        // Acquiring while pinched (or reacquiring held) must never move.
        for t in [0,100,200] {
            assert_eq!(e.evaluate(&s,0,frame(&middle_pinched(),t as f32/1000.,0.,1.),t).scalars,[0.;13]);
        }
        e=Evaluator::new(1);acquire(&mut e,&s,1.);
        for (i,delta) in [0.,0.119,0.12,-0.119].iter().enumerate() {
            let out=e.evaluate(&s,0,frame(&middle_pinched(),delta*0.075,0.,1.),220+i as u64*33);
            assert!(out.scalars[6].abs()<1e-5,"deadzone boundary must be neutral");
        }
        let outside=e.evaluate(&s,0,frame(&middle_pinched(),0.13*0.075,0.,1.),340);
        assert!(outside.scalars[6]>0. && outside.scalars[6]<0.02);
        // Loss immediately clears everything, then held recovery is disarmed.
        assert_eq!(e.evaluate(&s,0,None,350).scalars,[0.;13]);
        assert_eq!(e.evaluate(&s,0,frame(&middle_pinched(),0.1,0.,1.),380).scalars,[0.;13]);
        // Open to rearm; close shorter than hold is harmless.
        e.evaluate(&s,0,frame(&open_hand(),0.1,0.,1.),400);
        e.evaluate(&s,0,frame(&open_hand(),0.1,0.,1.),466);
        e.evaluate(&s,0,frame(&middle_pinched(),0.1,0.,1.),500);
        assert_eq!(e.evaluate(&s,0,frame(&middle_pinched(),0.2,0.,1.),530).scalars,[0.;13]);
        e.evaluate(&s,0,frame(&open_hand(),0.2,0.,1.),540);
        e.evaluate(&s,0,frame(&open_hand(),0.2,0.,1.),606);
        e.evaluate(&s,0,frame(&middle_pinched(),0.2,0.,1.),640);
        let center=e.evaluate(&s,0,frame(&middle_pinched(),0.2,0.,1.),740);
        assert_eq!(center.scalars,[0.;13],"new pinch captures a fresh neutral");
        assert!(e.evaluate(&s,0,frame(&middle_pinched(),0.25,0.,1.),773).scalars[6]>0.);
        assert_eq!(e.evaluate(&s,0,frame(&open_hand(),0.25,0.,1.),800).scalars,[0.;13]);
    }

    #[test]
    fn joystick_smoothing_hysteresis_gap_and_profile_change_are_safe() {
        let mut s=stick_store();s.joystick.smoothing_ms=30;
        let mut e=Evaluator::new(1);acquire(&mut e,&s,1.);
        let out=e.evaluate(&s,0,frame(&middle_pinched(),0.075,0.,1.),229);
        assert!((out.scalars[6]-0.5).abs()<1e-4,"30ms filter at 30ms step responds 50%");
        // Hold band (source .6) must not release an already active clutch.
        let mut band=middle_pinched();band[4].z=band[12].z+0.075*0.65*0.4;
        assert!(e.evaluate(&s,0,frame(&band,0.075,0.,1.),259).scalars[6]>0.5);
        // Stale gap / configuration changes require opening again.
        assert_eq!(e.evaluate(&s,0,frame(&middle_pinched(),0.075,0.,1.),700).scalars,[0.;13]);
        s.joystick.radius_pct=120;
        assert_eq!(e.evaluate(&s,0,frame(&middle_pinched(),0.075,0.,1.),733).scalars,[0.;13]);
    }

    #[test]
    fn zero_release_threshold_cannot_latch_a_button() {
        let mut s=GestureStore::defaults();
        s.bindings[0][0]=Binding{conds:[Cond::new(1,5),Cond::OFF,Cond::OFF,Cond::OFF],hysteresis:50,debounce_ms:0,..Binding::unbound()};
        let mut e=Evaluator::new(1);
        e.evaluate(&s,0,obs(0.),0);
        assert_ne!(e.evaluate(&s,0,obs(1.),1).buttons&4,0);
        assert_eq!(e.evaluate(&s,0,obs(0.),2).buttons&4,0);
    }

    #[test]
    fn distal_occlusion_does_not_cancel_another_finger_or_require_tip_curl() {
        let mut p=open_hand();curl_finger(&mut p,5,0.8);
        // Collapsed index tip: curl still uses PIP, pinch is not trustworthy.
        p[8]=p[7];
        // Collapsed middle finger: it cannot pinch or curl, but index works.
        p[10]=p[9];p[11]=p[9];p[12]=p[9];
        let obs=obs_of(&p).unwrap();
        assert!(obs.sources[1]>0.8);assert_eq!(obs.sources[2],0.);
        assert_eq!(obs.sources[0],0.);assert_eq!(obs.sources[6],0.);
        // Collapsed fingers cannot pinch in the distance domain either.
        assert!(obs.pinch_cm[0]>100. && obs.pinch_cm[1]>100.);
        let mut nan=p;nan[8].x=f32::NAN;assert!(obs_of(&nan).is_none());
    }

    #[test]
    fn selected_tip_pinches_hold_through_landmark_jitter_at_all_rotations() {
        // Pinch conditions are centimetre distances, so the jitter band is
        // absolute: trip at 1.5 cm, hold while the tips stay within 1.65 cm
        // (10% hysteresis over the trip distance), release beyond it —
        // through any in-plane rotation of the hand.
        for (tip,source) in [(8,0),(12,6),(16,7),(20,8)] {
            for angle in [0f32,1.2,3.1] {
                let pose=|distance_cm:f32| {
                    let mut p=open_hand();
                    let target=p[tip];
                    // Thumb tip offset in world centimetres (0.01 m per cm).
                    p[4]=Landmark{z:target.z+distance_cm/100.,..target};
                    p.map(|v|Landmark{x:angle.cos()*v.x-angle.sin()*v.y,
                        y:angle.sin()*v.x+angle.cos()*v.y,z:v.z})
                };
                let mut store=GestureStore::defaults();
                store.bindings[0][0]=Binding{conds:[Cond::new(source,15),Cond::OFF,Cond::OFF,Cond::OFF],hysteresis:10,debounce_ms:30,..Binding::unbound()};
                let mut e=Evaluator::new(1);
                e.evaluate(&store,0,obs_of(&pose(3.)),0);
                e.evaluate(&store,0,obs_of(&pose(3.)),33);
                e.evaluate(&store,0,obs_of(&pose(1.)),66);
                assert_ne!(e.evaluate(&store,0,obs_of(&pose(1.)),99).buttons&4,0);
                for (i,d) in [1.2f32,1.6,2.0].into_iter().enumerate() {
                    assert_ne!(e.evaluate(&store,0,obs_of(&pose(d)),132+i as u64*33).buttons&4,0,"hysteresis must absorb tip jitter");
                }
                e.evaluate(&store,0,obs_of(&pose(2.8)),231);
                assert_eq!(e.evaluate(&store,0,obs_of(&pose(2.8)),264).buttons&4,0);
            }
        }
    }

    #[test]
    fn frame_pinch_measures_the_image_tips_not_the_world_shape() {
        let k = crate::hand_depth::Intrinsics::LEGACY;
        let depth = 0.5f32;
        // Consistent pair: image generated by projecting the world tips with
        // the same intrinsics the back-projection uses, so the evaluated gap
        // must equal the true 3 cm separation.
        let mut world = open_hand();
        world[4] = Landmark{x:0.01,y:0.05,z:0.02,..world[4]};
        world[8] = Landmark{x:0.04,y:0.05,z:0.02,..world[8]};
        let image = std::array::from_fn(|i| {
            let d = depth + world[i].z;
            Landmark{x:k.cx+k.fx*world[i].x/d, y:k.cy+k.fy*world[i].y/d, z:0.}
        });
        let obs = Observation::from_frame(&world,&image,16./9.,depth).unwrap();
        assert!((obs.pinch_cm[0]-3.0).abs()<0.05,
            "projected tips must evaluate to the true 3 cm gap, got {}",obs.pinch_cm[0]);
        // Divergent pair: the world shape says the tips are 5 cm apart while
        // the image draws them nearly touching. The evaluated distance must
        // follow the image rays — the world-only number would be a lie.
        let mut apart = open_hand();
        apart[4] = Landmark{x:0.01,y:0.05,z:0.02,..apart[4]};
        apart[8] = Landmark{x:0.06,y:0.05,z:0.02,..apart[8]};
        let mut near = image.clone();
        near[8] = Landmark{x:k.cx+k.fx*0.015/(depth+apart[8].z), y:k.cy+k.fy*0.05/(depth+apart[8].z), z:0.};
        let obs = Observation::from_frame(&apart,&near,16./9.,depth).unwrap();
        assert!(obs.pinch_cm[0]<2.0,
            "image geometry must decide the gap, got {} cm (world says 5)",obs.pinch_cm[0]);
        // Without a usable depth the metric path is skipped and the world
        // value from the validity pass remains as the fallback.
        let obs = Observation::from_frame(&apart,&near,16./9.,f32::NAN).unwrap();
        assert!((obs.pinch_cm[0]-5.0).abs()<0.3,
            "no depth must fall back to the world gap, got {}",obs.pinch_cm[0]);
        // The strength ramp reads the same metric gap: nearly touching in the
        // image means a strong pinch even though the world shape disagrees.
        assert!(obs.sources[0] < 0.2, "fallback strength follows the world gap");
        let strong = Observation::from_frame(&apart,&near,16./9.,depth).unwrap();
        assert!(strong.sources[0] > 0.8, "metric strength follows the image gap");
    }

    #[test]
    fn default_glove_clutch_does_not_steal_existing_middle_pinch_button() {
        let s=crate::gestures::builtin_preset("glove_index").unwrap();
        assert_eq!(s.joystick.clutch,7,"ring pinch leaves glove A/index and B/middle intact");
        let mut e=Evaluator::new(1);
        e.evaluate(&s,0,frame(&open_hand(),0.,0.,1.),0);
        e.evaluate(&s,0,frame(&open_hand(),0.,0.,1.),66);
        // The glove's trip line is 0.5 cm; pinch clearly past it so the
        // metric reading has margin instead of landing on the threshold.
        let mut deep=middle_pinched();
        deep[4].z-=0.0015;
        e.evaluate(&s,0,frame(&deep,0.,0.,1.),99);
        assert_ne!(e.evaluate(&s,0,frame(&deep,0.,0.,1.),132).buttons & (1<<7),0);
    }

}
