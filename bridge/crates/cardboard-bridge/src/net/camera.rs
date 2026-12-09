use std::net::UdpSocket;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use crate::app::SharedState;
use crate::net::mediapipe::MediapipeClient;
use crate::ovr_bones::NUM_BONES;
use crate::net::{CAMERA_PORT, MEDIAPIPE_PORT, SENSOR_PORT};
/// Length of the big-endian u16 sequence prefix on each camera datagram.
pub const SEQ_HEADER_LEN: usize = 2;
const POLL_INTERVAL: Duration = Duration::from_millis(1);
const DETECT_QUEUE: usize = 2;
/// Depth of the camera→inference queue. Latest-wins: a slow MediaPipe never
/// builds a backlog, it just skips frames — the camera loop keeps draining
/// UDP at the phone's cadence and the preview stays at camera FPS regardless
/// of inference speed (measured ~12-28 ms per frame on CPU).
const INFERENCE_QUEUE: usize = 2;
const STALE_RESYNC_AFTER: u32 = 30;
/// Detections below this MediaPipe score never reach slot tracking or the driver send.
const MIN_HAND_SCORE: f32 = 0.3;
/// Floor between sidecar respawn attempts. The sidecar can die mid-session
/// (native crash), and respawning is far too heavy to retry per camera frame.
const RESPAWN_INTERVAL: Duration = Duration::from_secs(5);
/// How long the preview keeps painting the last detected skeleton (dimmed)
/// when a frame carries no fresh detection. Matches the tracking hold
/// (~12 frames at 30 fps) and the driver's ~350 ms skeleton timeout; after
/// this the skeleton is shown as lost, never fabricated.
const PREVIEW_SKELETON_TTL: Duration = Duration::from_millis(400);
/// Work item for the detect thread: sequence id and the shared JPEG for
/// MediaPipe + preview decode. The receive thread never decodes; the detect
/// thread decodes on demand so the UDP drain is never blocked by CPU work.
type DetectJob = (u16, Arc<Vec<u8>>);
/// Work item for the inference thread. The detect thread forwards the newest
/// camera frame and keeps decoding previews; this thread owns every blocking
/// MediaPipe round-trip so preview FPS never follows inference FPS.
type InferenceJob = (u16, Arc<Vec<u8>>);
/// Total camera uplink bytes received; the network monitor derives the
/// camera bitrate from deltas. Cumulative by design (see audio/stats.rs).
pub static RX_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Starts the camera pipeline (UDP 42072): a non-blocking receive thread plus
/// a detect thread connected by a 2-deep latest-wins channel. `client` is the
/// optional pre-connected MediaPipe sidecar; when None the detect thread
/// lazy-connects on first use and respawns a sidecar that died. Logs-and-returns
/// when the socket cannot bind.
pub fn spawn(
    state: SharedState,
    client: Option<MediapipeClient>,
    mediapipe_proc: Arc<Mutex<Option<std::process::Child>>>,
) {
    let sock = match UdpSocket::bind(format!("0.0.0.0:{CAMERA_PORT}")) {
        Ok(sock) => sock,
        Err(err) => {
            if let Ok(mut s) = state.lock() {
                s.push_log(format!("camera bind on {CAMERA_PORT} failed: {err}"));
            }
            return;
        }
    };
    if sock.set_nonblocking(true).is_err() {
        if let Ok(mut s) = state.lock() {
            s.push_log("camera socket non-blocking failed".into());
        }
        return;
    }
    if let Ok(mut s) = state.lock() {
        s.push_log(format!("camera listener on udp {CAMERA_PORT}"));
        s.push_log("hand depth: approximate (assumed camera FOV and MediaPipe model scale; not calibrated)".into());
    }
    let (tx, rx) = mpsc::sync_channel::<DetectJob>(DETECT_QUEUE);
    // Inference runs on its OWN thread: MediaPipe blocks for 12-28 ms per
    // frame (CPU, plus sidecar reconnects), and running that inline on the
    // detect thread throttled the whole preview pipeline to ~10 FPS whenever
    // hand tracking was on (the camera returns to 30 FPS with hands off —
    // the serialization was measurable). Latest-wins queues on both hops.
    let (tx_infer, rx_infer) = mpsc::sync_channel::<InferenceJob>(INFERENCE_QUEUE);
    {
        let infer_state = state.clone();
        std::thread::spawn(move || {
            inference_loop(rx_infer, infer_state, client, mediapipe_proc)
        });
    }
    {
        let detect_state = state.clone();
        std::thread::spawn(move || {
            detect_loop(rx, detect_state, tx_infer)
        });
    }
    std::thread::spawn(move || camera_loop(sock, state, tx));
}
/// Reorders the u16 phone sequence numbers: accepts in-order frames, counts
/// gaps (dropped UDP), drops duplicates and stale retransmits, and resyncs
/// after STALE_RESYNC_AFTER stale frames in a row (phone app restarted and
/// the counter wrapped back to 0).
#[derive(Default)]
struct SeqTracker {
    last: Option<u16>,
    stale_run: u32,
    gaps: u64,
    stale_dropped: u64,
}
impl SeqTracker {
    /// Returns true when `seq` is newer than the last accepted frame.
    /// Wrapping subtraction handles the u16 rollover; a delta in the top
    /// half of the range means the frame is older (stale/duplicate).
    fn accept(&mut self, seq: u16) -> bool {
        match self.last {
            None => {
                self.last = Some(seq);
                true
            }
            Some(last) => {
                let delta = seq.wrapping_sub(last);
                if delta == 0 {
                    return false;
                }
                if delta > 0x8000 {
                    self.stale_dropped += 1;
                    self.stale_run += 1;
                    if self.stale_run > STALE_RESYNC_AFTER {
                        self.last = Some(seq);
                        self.stale_run = 0;
                        return true;
                    }
                    return false;
                }
                if delta > 1 {
                    self.gaps += (delta - 1) as u64;
                }
                self.last = Some(seq);
                self.stale_run = 0;
                true
            }
        }
    }
}
/// Non-blocking receive loop. Drains every queued datagram per tick and keeps
/// only the newest (latest-wins: no point decoding a stale frame when a newer
/// one is already here). After 10s of silence logs a one-time firewall hint.
fn camera_loop(
    sock: UdpSocket,
    state: SharedState,
    tx: mpsc::SyncSender<DetectJob>,
) {
    let mut buf = [0u8; 65535];
    let mut frame_count: u64 = 0;
    let mut latest: Vec<u8> = Vec::new();
    let mut tracker = SeqTracker::default();
    let started = Instant::now();
    let mut silence_hinted = false;
    let mut got_one_ever = false;
    loop {
        let mut got_one = false;
        loop {
            match sock.recv(&mut buf) {
                Ok(n) if n > SEQ_HEADER_LEN => {
                    RX_BYTES.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                    latest.clear();
                    latest.extend_from_slice(&buf[..n]);
                    got_one = true;
                }
                Ok(_) => {}
                _ => break,
            }
        }
        if !got_one {
            if !silence_hinted && !got_one_ever && started.elapsed() > Duration::from_secs(10) {
                silence_hinted = true;
                if let Ok(mut s) = state.lock() {
                    let fw = if cfg!(windows) { "Windows firewall" } else { "firewall (ufw/firewalld/nftables)" };
                    s.push_log(format!(
                        "camera bound but silent after 10s — check {fw} inbound UDP {CAMERA_PORT} and the phone's Wi-Fi"
                    ));
                }
            }
            std::thread::sleep(POLL_INTERVAL);
            continue;
        }
        got_one_ever = true;
        frame_count += 1;
        process_frame(&latest, &state, frame_count, &tx, &mut tracker);
    }
}
/// Validates one camera datagram and routes it: drops stale/duplicate
/// sequences and non-JPEG payloads, and queues a DetectJob (try_send: the
/// queue holder drops rather than blocks when the detector is busy). The JPEG
/// decode is deferred to the detect thread so the UDP recv loop is never
/// blocked by CPU work. Every 60th frame logs to the ring log.
fn process_frame(
    datagram: &[u8],
    state: &SharedState,
    frame_count: u64,
    tx: &mpsc::SyncSender<DetectJob>,
    tracker: &mut SeqTracker,
) {
    let seq = u16::from_be_bytes([datagram[0], datagram[1]]);
    if !tracker.accept(seq) {
        crate::debug_log!(state, "[camera] dropped stale/duplicate seq={seq}");
        return;
    }
    let jpeg_data = &datagram[SEQ_HEADER_LEN..];
    if jpeg_data.len() < 2 || jpeg_data[0] != 0xFF || jpeg_data[1] != 0xD8 {
        return;
    }
    if frame_count % 60 == 1 {
        crate::debug_log!(state, "[camera] frame #{frame_count} seq={seq}, {} bytes jpeg", jpeg_data.len());
    }
    let _ = tx.try_send((seq, Arc::new(jpeg_data.to_vec())));
}
/// Detect thread (preview pipeline): takes the newest queued job (skipping
/// backlog), forwards the newest frame to the inference thread (try_send: a
/// slow MediaPipe drops frames instead of throttling the preview), decodes
/// JPEG on demand and publishes the preview frame. Blocking MediaPipe calls
/// live on the inference thread, so preview FPS follows the camera, not the
/// model: with hand tracking off this thread is the whole pipeline and the
/// camera runs at the phone's cadence (~30 FPS).
fn detect_loop(
    rx: mpsc::Receiver<DetectJob>,
    state: SharedState,
    tx_infer: mpsc::SyncSender<InferenceJob>,
) {
    loop {
        let mut job = match rx.recv() {
            Ok(j) => j,
            Err(_) => break,
        };
        while let Ok(newer) = rx.try_recv() {
            job = newer;
        }
        let (seq, jpeg) = job;
        let (enabled, overlay) = match state.lock() {
            Ok(s) => (s.hand_enabled, s.hand_overlay),
            Err(_) => (false, false),
        };
        // The inference thread owns everything blocking; when hands are off
        // it sits idle and this loop alone drives preview + camera FPS.
        if enabled {
            let _ = tx_infer.try_send((seq, Arc::clone(&jpeg)));
        }
        // Decode the JPEG for the preview only when this thread is the one
        // showing it. With the hand overlay on, the inference thread stores
        // the drawn frame and this thread only meters the camera; if
        // inference goes quiet (sidecar down) the stored frame ages out and
        // plain frames resume so the preview never freezes.
        if let Some((w, h, rgba)) = decode_jpeg(&jpeg) {
            if let Ok(mut s) = state.lock() {
                if overlay && s.camera_frame_time.elapsed() < std::time::Duration::from_secs(1) {
                    s.pulse_camera_frame();
                } else {
                    s.note_camera_frame(w, h, rgba);
                }
            }
        }
    }
}
/// Inference thread: owns the MediaPipe sidecar connection and every blocking
/// round-trip. Takes the newest forwarded camera frame, detects, slots hands,
/// evaluates bindings, publishes the skeleton to the driver, and pushes the
/// overlay-decoded preview when detections exist. Everything here may block
/// (TCP detect, reconnects, respawns); the preview path never waits on it.
fn inference_loop(
    rx: mpsc::Receiver<InferenceJob>,
    state: SharedState,
    mut client: Option<MediapipeClient>,
    mediapipe_proc: Arc<Mutex<Option<std::process::Child>>>,
) {
    // UDP socket for sending skeleton data to the driver's sensor port
    let skeleton_sock = UdpSocket::bind("127.0.0.1:0").ok();
    let skeleton_addr = format!("127.0.0.1:{SENSOR_PORT}");
    // Stable hand slots: sides never flicker, labels only vote on swaps.
    let mut slots = crate::hand_slots::HandSlots::new();
    let input_epoch = Instant::now();
    let mut depth_filters = [crate::hand_depth::DepthFilter::default(), crate::hand_depth::DepthFilter::default()];
    // Temporal confirmation/hold over raw sidecar detections (both pipelines).
    let mut detection_gate = crate::hand_slots::DetectionGate::default();
    // A hand the depth model can explain at least once; phantoms never latch.
    let mut depth_confirmation = crate::hand_slots::DepthConfirmation::default();
    let session = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d|d.as_nanos() as u64).unwrap_or(1);
    let mut inputs = crate::input_eval::Evaluator::new(session);
    let mut last_respawn: Option<Instant> = None;
    // Last frame's bone orientations per hand, for quaternion sign continuity.
    let mut prev_orientations: [Option<[[f32; 4]; NUM_BONES]>; 2] = [None, None];
    let mut prev_root_quat: [Option<[f32; 4]>; 2] = [None, None];
    // Last skeleton the preview painted, for frames without a fresh
    // detection: drawn dimmed (stale) instead of vanishing, never older
    // than PREVIEW_SKELETON_TTL.
    let mut last_drawn: Option<(Instant, Vec<crate::net::mediapipe::DetectedHand>)> = None;
    loop {
        let mut job = match rx.recv() {
            Ok(j) => j,
            Err(_) => break,
        };
        while let Ok(newer) = rx.try_recv() {
            job = newer;
        }
        let (seq, jpeg) = job;
        let (overlay, head_quat, calibration) = match state.lock() {
            Ok(s) => (s.hand_overlay, s.head_quat, s.controller_calibration.clone()),
            Err(_) => (
                true,
                [1.0, 0.0, 0.0, 0.0],
                crate::controller_calibration::ControllerCalibration::default(),
            ),
        };
        // A sidecar that died leaves `client` holding a dead TCP stream, so the
        // lazy-connect branch below would never run again. try_wait() is the
        // death signal: it costs nothing and only means anything for a sidecar
        // this bridge spawned.
        {
            let exited = mediapipe_proc
                .lock()
                .ok()
                .and_then(|mut slot| slot.as_mut().and_then(|c| c.try_wait().ok().flatten()))
                .is_some();
            if exited {
                if let Ok(mut s) = state.lock() {
                    s.push_log("mediapipe: sidecar exited, dropping client".into());
                }
                client = None;
            }
        }
        if client.is_none() {
            let (d, p, t, mh) = match state.lock() {
                Ok(s) => (
                    s.hand_min_detection as f32 / 100.0,
                    s.hand_min_presence as f32 / 100.0,
                    s.hand_min_tracking as f32 / 100.0,
                    s.hand_palm_every as f32,
                ),
                Err(_) => (0.5, 0.5, 0.5, 1.0),
            };
            if let Some(cli) = MediapipeClient::connect_healthy(MEDIAPIPE_PORT, d, p, t, mh) {
                client = Some(cli);
                if let Ok(mut s) = state.lock() {
                    s.push_log("mediapipe: lazy-connected to sidecar".into());
                }
            } else {
                // Sidecar is gone (died mid-session). Respawn it instead of
                // retrying the TCP connect every frame, so hand tracking
                // recovers on its own without a bridge restart.
                let due = last_respawn.map(|t| t.elapsed() >= RESPAWN_INTERVAL).unwrap_or(true);
                if due {
                    last_respawn = Some(Instant::now());
                    let (fresh, child) = crate::core::spawn_mediapipe_server(&state);
                    if let Ok(mut slot) = mediapipe_proc.lock() {
                        if let Some(mut old) = slot.take() {
                            let _ = old.kill();
                            let _ = old.wait();
                        }
                        *slot = child;
                    }
                    if fresh.is_some() {
                        if let Ok(mut s) = state.lock() {
                            s.push_log("mediapipe: respawned dead sidecar".into());
                        }
                    }
                    client = fresh;
                }
            }
        }
        let hands = match &client {
            Some(cli) => cli.detect(&jpeg),
            None => vec![],
        };
        let hands: Vec<_> = hands
            .into_iter()
            .filter(|h| h.score >= MIN_HAND_SCORE)
            .collect();
        let now_s = input_epoch.elapsed().as_secs_f64();
        // A hand must persist across frames, and a one-frame dip does not blink it.
        let hands = detection_gate.update(hands, now_s);
        // A hand whose palm cannot be explained at any reachable depth is a
        // detector false positive: never show or send it. Only the palm is
        // required, so a pinch or fist cannot hide a real hand. Real hands
        // latch on their first consistent frame.
        for side in 0..2 {
            let present = hands.iter().any(|h| usize::from(h.handedness.eq_ignore_ascii_case("Right")) == side);
            let valid = present && hands.iter().any(|h| {
                usize::from(h.handedness.eq_ignore_ascii_case("Right")) == side
                    && crate::hand_depth::palm_depth(&h.landmarks, &h.world_landmarks, crate::hand_depth::Intrinsics::LEGACY).is_some()
            });
            depth_confirmation.observe(side, present, valid, now_s);
        }
        let depth_allowed = [depth_confirmation.allows(0, now_s), depth_confirmation.allows(1, now_s)];
        let hands: Vec<_> = hands
            .into_iter()
            .filter(|h| depth_allowed[usize::from(h.handedness.eq_ignore_ascii_case("Right"))])
            .collect();
        // Debug dump for offline orientation analysis: raw frame plus both
        // landmark sets, throttled to one shot per 5s while hands are up.
        if !hands.is_empty() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static LAST_DUMP_MS: AtomicU64 = AtomicU64::new(0);
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            // saturating_sub: a backwards clock step (NTP/suspend) would make
            // the plain subtraction underflow and panic in debug builds.
            if now_ms.saturating_sub(LAST_DUMP_MS.load(Ordering::Relaxed)) > 5000 {
                LAST_DUMP_MS.store(now_ms, Ordering::Relaxed);
                let dir = std::env::temp_dir().join("cbpp");
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(dir.join("hand_frame.jpg"), &jpeg[..]);
                let mut txt = format!("seq={seq} count={}\n", hands.len());
                for (hi, h) in hands.iter().enumerate() {
                    txt += &format!("hand{hi} label={} score={:.3}\n", h.handedness, h.score);
                    for (i, l) in h.landmarks.iter().enumerate() {
                        txt += &format!(" img[{i}] {:.4} {:.4} {:.4}\n", l.x, l.y, l.z);
                    }
                    for (i, l) in h.world_landmarks.iter().enumerate() {
                        txt += &format!(" world[{i}] {:.4} {:.4} {:.4}\n", l.x, l.y, l.z);
                    }
                }
                let _ = std::fs::write(dir.join("hand_frame.txt"), txt);
            }
        }
        // Stable sides + smoothing + swap detection. hand_id comes from the
        // slot (never the flickering per-frame label).
        let (tracked, slot_warnings) = slots.update(&hands);
        for id in 0..2 {
            if !tracked.iter().any(|h| {
                h.hand_id as usize == id
                    && crate::input_eval::Observation::from_landmarks(&h.world_landmarks).is_some()
            }) {
                prev_orientations[id] = None;
                prev_root_quat[id] = None;
            }
        }
        for w in slot_warnings {
            if let Ok(mut s) = state.lock() {
                s.push_log(w);
            }
        }
        let aspect = jpeg_aspect(&jpeg);
        // Depth is resolved once per tracked hand, before input evaluation:
        // the metric pinch and the skeleton wrist anchor share the same
        // filtered value, and the filter advances exactly once per frame
        // (running it again for the bones would double its hold/jump state).
        let k = crate::hand_depth::Intrinsics::LEGACY;
        let mut depth_raw: [Option<f32>; 2] = [None, None];
        let mut depth_z: [Option<f32>; 2] = [None, None];
        for hand in &tracked {
            if crate::input_eval::Observation::from_landmarks(&hand.world_landmarks).is_none() { continue; }
            let id = hand.hand_id as usize;
            let raw = crate::hand_depth::estimate(&hand.depth_image, &hand.depth_world, k);
            let area = aspect.and_then(|a| crate::hand_depth::image_area(&hand.depth_image, a));
            depth_raw[id] = raw;
            depth_z[id] = Some(depth_filters[id].update(raw, now_s, area));
        }
        // One shared set, evaluated after stable side assignment. Send loss for
        // missing slots; a stopped camera is independently expired by the driver.
        if let (Some(sock), Ok(mut s)) = (&skeleton_sock, state.lock()) {
            for id in 0..2 {
                let observation = tracked.iter().find(|h|h.hand_id as usize==id)
                    .and_then(|h|aspect.map(|a|(h,a)))
                    .and_then(|(h,a)|crate::input_eval::Observation::from_frame(
                        &h.world_landmarks, &h.landmarks, a, depth_z[id].unwrap_or(0.5)));
                let snapshot=inputs.evaluate(&s.gestures,id,observation,input_epoch.elapsed().as_millis() as u64);
                for (t,&o) in crate::input_eval::OUTPUTS.iter().enumerate() {
                    let mut value=if o>0 {((snapshot.buttons>>(o-1))&1) as f32}else{snapshot.scalars[(-o-1) as usize]};
                    // Structural Full single-interface preview: mirror the driver policy
                    // (system click + curls survive, everything else zeroes).
                    if s.gestures.full && o!=1 && o > -9 {
                        if value != 0. {
                            // A live pinch dropped here is a dead gesture with
                            // nothing pointing at the setting, so say it once
                            // per few seconds instead of staying silent.
                            static LAST_WARN: Mutex<Option<Instant>> = Mutex::new(None);
                            let mut last = LAST_WARN.lock().unwrap_or_else(|e| e.into_inner());
                            if last.map(|t| t.elapsed().as_secs() >= 5).unwrap_or(true) {
                                s.push_log("Suppressed by Full tracking (kept: System Click and curls) — turn off Full tracking in Input settings to use pinch and buttons".into());
                                *last = Some(Instant::now());
                            }
                        }
                        value=0.;
                    }
                    s.input_live[id][t]=value;
                }
                if snapshot.tracked { s.input_seen = Some(Instant::now()); }
                // Send only tracked snapshots: an untracked one invalidates a
                // Curl/Buttons controller on the spot, so one missed frame
                // would blink it. Real loss expires on the driver's 350 ms
                // timeout anyway.
                if snapshot.tracked { let _ = snapshot.send(sock); }
            }
        }
        let count = tracked.len();
        // Send skeleton bone data to driver via UDP (tag 0x13)
        if count > 0 {
            let timestamp_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            // Drained every frame so the accumulators stay bounded; logged
            // rate-limited below.
            let jitter = slots.take_jitter();
            if let Some(ref sock) = skeleton_sock {
                for hand in &tracked {
                    // Do not refresh the skeleton timeout on collapsed or
                    // unusable geometry. The driver holds the last good pose
                    // through brief confidence loss; input expires separately.
                    if crate::input_eval::Observation::from_landmarks(&hand.world_landmarks).is_none() {continue;}
                    let hand_id = hand.hand_id as usize;
                    // Previous frame's orientations, so the quaternion signs
                    // stay continuous: SteamVR interpolates the skeleton between
                    // the frames it is handed, and q -> -q is a 360 deg slerp.
                    // A hand that has just been acquired starts from identity.
                    let prev = prev_orientations[hand_id].get_or_insert_with(|| {
                        std::array::from_fn(|_| [1.0f32, 0.0, 0.0, 0.0])
                    });
                    let mut bones = crate::ovr_bones::compute_world_bones_tracked_orientation(
                        &hand.landmarks,
                        &hand.world_landmarks,
                        hand_id == 1,
                        hand.palm_orientation,
                        prev,
                    );
                    *prev = bones.map(|b| b.orientation);
                    // Only replace the wrist anchor. Finger reconstruction and
                    // the /pose/raw correction below remain exactly as before;
                    // the depth was already estimated and filtered for this
                    // frame above, so the anchor and the pinch share one value.
                    let depth = depth_raw[hand_id];
                    let filtered = depth_z[hand_id].unwrap_or(0.5);
                    bones[0].position = k.wrist_openvr(hand.landmarks[0], filtered);
                    // Tracking-space /pose/raw device pose is composed here so
                    // driver variants consume a unified controller base pose.
                    crate::ovr_bones::apply_head_pose(&mut bones, head_quat, hand_id == 1);
                    // Mount calibration (camera not aligned with the gaze):
                    // trims the /pose/raw pose, applied after the remap it
                    // carries; the sign-continuity pass below then sees the
                    // exact orientation that goes on the wire.
                    calibration.apply(&mut bones);
                    if let Some(pr) = prev_root_quat[hand_id] {
                        bones[0].orientation =
                            crate::ovr_bones::match_sign_to_previous(bones[0].orientation, pr);
                    }
                    prev_root_quat[hand_id] = Some(bones[0].orientation);
                    {
                        use std::sync::atomic::{AtomicU64, Ordering};
                        static LOG_CNT: AtomicU64 = AtomicU64::new(0);
                        let n = LOG_CNT.fetch_add(1, Ordering::Relaxed);
                        if n % 30 == 0 {
                            crate::debug_log!(&state, "[depth] hand={hand_id} estimate={depth:?} filtered={filtered:.3}m (assumed FOV/model scale; not calibrated) palm_orientation_confidence={:.2}", hand.orientation_confidence);
                            let w = &hand.world_landmarks;
                            let wr = w[0];
                            let tip = w[12];
                            let span = ((tip.x - wr.x).powi(2) + (tip.y - wr.y).powi(2) + (tip.z - wr.z).powi(2)).sqrt();
                            let root = bones[0].position;
                            crate::debug_log!(&state, "[camera] world_lm wrist=({:.3},{:.3},{:.3}) tip=({:.3},{:.3},{:.3}) span={:.4}m bone_root=({:.3},{:.3},{:.3})",
                                wr.x, wr.y, wr.z, tip.x, tip.y, tip.z, span, root[0], root[1], root[2]);
                            for (hid, raw, sm, palm, sm_palm, cnt) in &jitter {
                                crate::debug_log!(&state, "[hands] jitter hand={hid} n={cnt} raw_dz_mm=[{:.2},{:.2},{:.2},{:.2},{:.2}] sm_dz_mm=[{:.2},{:.2},{:.2},{:.2},{:.2}] palm={:.2}deg sm_palm={:.2}deg",
                                    raw[0] * 1000.0, raw[1] * 1000.0, raw[2] * 1000.0, raw[3] * 1000.0, raw[4] * 1000.0,
                                    sm[0] * 1000.0, sm[1] * 1000.0, sm[2] * 1000.0, sm[3] * 1000.0, sm[4] * 1000.0, palm, sm_palm);
                            }
                        }
                    }
                    let pkt = crate::ovr_bones::serialize_bones_udp(
                        hand_id as u8,
                        timestamp_ms,
                        &bones,
                    );
                    let _ = sock.send_to(&pkt, &skeleton_addr);
                    {
                        use std::sync::atomic::{AtomicU64, Ordering};
                        static SKEL_LOG_CNT: AtomicU64 = AtomicU64::new(0);
                        let n = SKEL_LOG_CNT.fetch_add(1, Ordering::Relaxed);
                        if n % 30 == 0 {
                            let root = bones[0].position;
                            crate::debug_log!(
                                &state,
                                "[camera] skeleton -> driver udp {SENSOR_PORT}: hand={hand_id} {} bytes root=({:.3},{:.3},{:.3})",
                                pkt.len(),
                                root[0],
                                root[1],
                                root[2]
                            );
                        }
                    }
                }
            }
        }
        // Overlay pass: while the overlay is on this thread is the only
        // preview writer, so a drawn hand cannot alternate with a plain frame
        // from the detect thread. Frames without detections are stored too
        // (the hand may simply have moved out of view).
        if overlay {
            if let Some((w, h, mut rgba)) = decode_jpeg(&jpeg) {
                if count > 0 {
                    crate::hand_overlay::draw_hands(&mut rgba, w, h, &hands);
                    if !hands.is_empty() {
                        last_drawn = Some((Instant::now(), hands.clone()));
                    }
                } else if let Some((at, stale)) = &last_drawn {
                    // No new landmarks on this frame: keep the last valid
                    // skeleton visible (dimmed) while it is still inside the
                    // hold window. Beyond the TTL the skeleton is reported as
                    // lost instead of coasting — matches the driver timeout.
                    if at.elapsed() <= PREVIEW_SKELETON_TTL {
                        crate::hand_overlay::draw_hands_stale(&mut rgba, w, h, stale);
                    }
                }
                if let Ok(mut s) = state.lock() {
                    s.store_camera_frame(w, h, rgba);
                }
            }
        }
        if count > 0 {
            crate::debug_log!(&state, "[camera] seq={seq} {count} hand(s)");
        }
        if let Ok(mut s) = state.lock() {
            s.note_hand_tracked(count);
            // Rolls the fps window here too: the phone telemetry loop is a
            // different thread, so leaving this to phone.rs would stall the
            // hand meter whenever telemetry stops.
            s.recompute_fps();
        }
    }
}
/// Read only the JPEG header: image x/y use different units on non-square
/// frames. Do not decode a second RGBA image just to correct joystick axes.
fn jpeg_aspect(jpeg: &[u8]) -> Option<f32> {
    let mut decoder = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpeg));
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    (info.height > 0).then_some(info.width as f32 / info.height as f32)
}
/// Decodes a phone JPEG (256x192 q38) straight to RGBA via zune-jpeg.
/// Returns None on corrupt data (dropped UDP tail); callers skip the frame.
fn decode_jpeg(jpeg_data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(jpeg_data), options);
    let rgba = decoder.decode().ok()?;
    let info = decoder.info()?;
    Some((info.width as u32, info.height as u32, rgba))
}
#[cfg(test)]
mod tests {
    // SeqTracker contract tests: in-order accept with gap counting, u16
    // wraparound, duplicate/stale rejection, and resync after a phone-side
    // sequence restart. Test names read as the spec.
    use super::*;
    #[test]
    fn seq_tracker_accepts_in_order_and_counts_gaps() {
        let mut t = SeqTracker::default();
        assert!(t.accept(0));
        assert!(t.accept(1));
        assert!(t.accept(5));
        assert_eq!(t.gaps, 3);
    }
    #[test]
    fn seq_tracker_wraps_around_u16() {
        let mut t = SeqTracker::default();
        assert!(t.accept(0xFFFF));
        assert!(t.accept(0));
        assert!(t.accept(1));
        assert_eq!(t.gaps, 0);
    }
    #[test]
    fn seq_tracker_rejects_duplicates_and_stale() {
        let mut t = SeqTracker::default();
        assert!(t.accept(100));
        assert!(!t.accept(100));
        assert!(!t.accept(50));
        assert_eq!(t.stale_dropped, 1);
        assert!(t.accept(101));
    }
    #[test]
    fn seq_tracker_resyncs_after_phone_restart() {
        let mut t = SeqTracker::default();
        assert!(t.accept(5000));
        for seq in 0..STALE_RESYNC_AFTER {
            assert!(!t.accept(seq as u16), "seq={seq} should still look stale");
        }
        assert!(t.accept(STALE_RESYNC_AFTER as u16));
        assert!(t.accept(STALE_RESYNC_AFTER as u16 + 1));
    }
}
