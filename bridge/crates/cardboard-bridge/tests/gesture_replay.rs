//! Sanitized procedural fixture through the same slot assignment, filtering,
//! observation, evaluation, and packet encoding used by the camera loop.
//! This is NOT a physical camera/MediaPipe/headset validation.
use cardboard_bridge::{gestures::{Binding,GestureStore,TARGETS},hand_slots::HandSlots,
    input_eval::{Evaluator,Observation},net::mediapipe::{DetectedHand,Landmark}};
use serde::Deserialize;

#[derive(Deserialize)]
struct Replay { provenance:String, frames:Vec<Frame> }
#[derive(Deserialize)]
struct Frame { label:String,world:[[f32;3];21],offset:[f32;2],repeat:usize,expected:String,score:f32 }

#[test]
fn sanitized_replay_through_production_slots_gestures_and_packets() {
    let replay:Replay=serde_json::from_str(include_str!("fixtures/clutch_replay.json")).unwrap();
    assert!(replay.provenance.contains("synthetic"));
    for size in [0.7,1.,1.3] {
        let mut store=GestureStore::defaults();store.full=false;store.joystick.clutch=6;
        store.bindings=[[Binding::unbound();TARGETS];2];
        for h in 0..2 {store.bindings[h][8]=Binding::analog(9);store.bindings[h][9]=Binding::analog(10);}
        let mut slots=HandSlots::new();let mut evaluator=Evaluator::new(77);let mut time=0;
        for f in &replay.frames {
            let world=f.world.map(|p|Landmark{x:p[0]*size,y:p[1]*size,z:p[2]*size});
            let image=world.map(|p|Landmark{x:0.5+(p.x+f.offset[0]*size)/(4./3.),y:0.5-p.y-f.offset[1]*size,z:p.z});
            let detection=DetectedHand{landmarks:image,world_landmarks:world,handedness:"Left".into(),score:f.score};
            let mut last=None;
            for _ in 0..f.repeat {
                let (tracked,_)=slots.update(&[detection.clone()]);
                let obs=tracked.iter().find(|h|h.hand_id==0)
                    // The fixture carries no depth channel: evaluate at the
                    // nominal 0.5 m anchor, the camera loop's own fallback
                    // when no filtered depth exists for the frame.
                    .and_then(|h|Observation::from_frame(&h.world_landmarks,&h.landmarks,4./3.,0.5));
                let out=evaluator.evaluate(&store,0,obs,time);time+=33;
                assert_eq!(out.buttons,0);
                assert!(out.encode().is_some(),"{} must produce a valid driver packet",f.label);
                if f.label=="recover held" {assert_eq!(out.scalars,[0.;13],"held reacquisition must stay disarmed");}
                last=Some(out);
            }
            let out=last.unwrap();
            match f.expected.as_str() {
                "neutral"=>assert!(out.scalars.iter().all(|v|v.abs()<0.01),"{}: {:?}",f.label,out.scalars),
                "lost"=>{assert!(!out.tracked);assert_eq!(out.scalars,[0.;13]);},
                "right"=>{assert!(out.scalars[6]>0.95,"{}: {:?}",f.label,out.scalars);assert!(out.scalars[7].abs()<0.01);},
                "up"=>{assert!(out.scalars[7]>0.95,"{}: {:?}",f.label,out.scalars);assert!(out.scalars[6].abs()<0.01);},
                _=>panic!("unknown fixture expectation"),
            }
        }
    }
}
