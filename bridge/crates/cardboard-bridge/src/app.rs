use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Handle shared by every thread (net loops, UI pollers, REST): a mutex
/// around the single AppState. Threads lock briefly per update.
pub type SharedState = Arc<Mutex<AppState>>;
/// Ring-log cap: keeps memory flat no matter how chatty the net threads get.
const MAX_LOG_LINES: usize = 200;
/// Rotation telemetry arrives at ~50-100Hz; logging 1-in-N keeps a few seconds
/// of context in the ring log instead of one second of it.
const ROTATION_LOG_EVERY: u32 = 50;
/// Verbose logging switch: verbose by default in debug builds, silent in
/// release; --debug, CARDBOARD_DEBUG=1 or POST /debug flip it in either
/// direction at runtime.
static DEBUG_ENABLED: AtomicBool = AtomicBool::new(cfg!(debug_assertions));
pub fn debug_enabled() -> bool {
    DEBUG_ENABLED.load(Ordering::Relaxed)
}
/// Flips verbose logging at runtime. Called from main's flag parsing and the
/// REST /debug endpoint.
pub fn set_debug_enabled(enabled: bool) {
    DEBUG_ENABLED.store(enabled, Ordering::Relaxed);
}
/// Connection state machine of the settings v2 supervisor (settings_service).
/// The UI renders this verbatim; `Ready` is the only state with live values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsConnStatus {
    Connecting,
    Handshaking,
    LoadingCapabilities,
    LoadingState,
    Ready,
    Offline,
    Incompatible,
    Error,
}
impl SettingsConnStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SettingsConnStatus::Connecting => "connecting",
            SettingsConnStatus::Handshaking => "handshaking",
            SettingsConnStatus::LoadingCapabilities => "loading_capabilities",
            SettingsConnStatus::LoadingState => "loading_state",
            SettingsConnStatus::Ready => "ready",
            SettingsConnStatus::Offline => "offline",
            SettingsConnStatus::Incompatible => "incompatible",
            SettingsConnStatus::Error => "error",
        }
    }
}

/// One schema-driven settings row: the driver's capability metadata plus the
/// authoritative requested/effective/pending triple. The bridge keeps no
/// settings defaults of its own: before the first state load the row list
/// is empty, never prefilled.
#[derive(Debug, Clone)]
pub struct SettingsRow {
    pub cap: crate::net::settings_client::SettingCap,
    pub requested: serde_json::Value,
    pub effective: serde_json::Value,
    pub pending: bool,
    /// Highest request id applied to this row; older broadcasts are discarded
    /// so a delayed event cannot resurrect a stale pending state.
    pub last_req: u64,
}

/// The whole settings-plane view of the driver.
#[derive(Debug, Clone)]
pub struct SettingsView {
    pub status: SettingsConnStatus,
    /// True after a disconnect once rows existed: the values on screen are
    /// the last known ones and must be presented as stale, not current.
    pub stale: bool,
    pub driver_version: String,
    pub schema_version: u32,
    pub recovered_from_corrupt: bool,
    pub error: String,
    /// Latest restart requirement seen ("stream"/"steamvr"); cleared on the
    /// next successful full load.
    pub restart_level: String,
    /// Outcome of the most recent UI/REST operation (for the status line).
    pub last_result: Option<SettingsOpResult>,
    pub rows: Vec<SettingsRow>,
    /// Latest UI intent per setting, separate from driver requested/effective.
    /// Older acknowledgements may update runtime truth, never newer UI intent.
    pub edits: std::collections::HashMap<String, (u64, serde_json::Value)>,
    pub edit_revision: u64,
}
impl Default for SettingsView {
    fn default() -> Self {
        Self {
            status: SettingsConnStatus::Connecting,
            stale: false,
            driver_version: String::new(),
            schema_version: 0,
            recovered_from_corrupt: false,
            error: String::new(),
            restart_level: String::new(),
            last_result: None,
            rows: Vec::new(),
            edits: Default::default(),
            edit_revision: 0,
        }
    }
}

/// Result line of one settings operation, kept briefly for the status pill.
#[derive(Debug, Clone)]
pub struct SettingsOpResult {
    pub id: String,
    pub ok: bool,
    pub text: String,
    pub at: Instant,
}
impl SettingsOpResult {
    /// Young enough to still show.
    pub fn fresh(&self) -> bool {
        self.at.elapsed() < std::time::Duration::from_secs(10)
    }
}

/// The whole bridge UI model in one struct: connection pills, live sensor
/// readouts, camera/hand state, applied stream settings, installer progress.
/// Every net thread folds updates in via the note_*/push_log methods below;
/// the Slint pollers and REST handlers only read snapshots out.
#[derive(Debug)]
pub struct AppState {
    pub driver_connected: bool,
    pub encoder_active: bool,
    pub encoder_name: String,
    pub driver_version: String,
    pub phone_version: String,
    pub phone_connected: bool,
    pub phone_ip: String,
    pub stream_fps: i32,
    pub latency_ms: i32,
    pub packets_total: u64,
    pub gyro_fps: i32,
    pub hand_fps: i32,
    pub hands_detected: i32,
    pub log: Vec<String>,
    pub preview_driver_fps: i32,
    pub preview_bitrate_kbps: i32,
    pub preview_frames: u64,
    pub preview_drops: u64,
    pub camera_connected: bool,
    pub camera_frame: Option<(u32, u32, Vec<u8>)>,
    pub camera_frame_time: Instant,
    pub camera_fps: i32,
    pub latest_gyro: [f32; 3],
    pub latest_accel: [f32; 3],
    pub latest_mag: [f32; 3],
    pub latest_timestamp_ms: u64,
    pub head_quat: [f32; 4],
    pub net_frames_decoded: u32,
    pub net_stalls: u32,
    pub net_decoded_fps: f32,
    pub applied_width: i32,
    pub applied_height: i32,
    pub applied_fps: i32,
    pub applied_bitrate_mbps: i32,
    /// True once one net-stats report arrived (the first only sets a baseline).
    pub net_stalls_seen: bool,
    /// Bitrate the user last applied; the bandwidth allocator's ceiling.
    pub user_bitrate_mbps: i32,
    // ---- Audio subsystem (see audio/ and audio_settings.rs) ----
    /// PC -> phone downlink (default OS playback device). Default: enabled.
    pub audio_playback_enabled: bool,
    /// Downlink Opus target bitrate derived from the quality preset.
    pub audio_bitrate_bps: u32,
    /// Persisted capture device selection (stable ID; empty = default).
    pub audio_capture_endpoint: String,
    /// What the downlink is capturing right now (written by the downlink).
    pub audio_capture: crate::audio::devices::CaptureStatus,
    /// Latest output-device enumeration (device monitor thread).
    pub audio_outputs: Vec<crate::audio::devices::OutputDevice>,
    pub audio_outputs_error: String,
    /// Virtual-microphone backend availability, refreshed by the device
    /// monitor whether or not the microphone is enabled.
    pub mic_backend: MicBackendStatus,
    /// Phone -> PC microphone (opt-in; permission requested only when enabled).
    pub phone_mic_enabled: bool,
    /// Shared audio/video bandwidth allocator.
    pub bandwidth_management: bool,
    /// Continuous background network monitor.
    pub network_monitor: bool,
    /// Live: the downlink is capturing and sending right now.
    pub audio_stream_active: bool,
    /// Live: the uplink is decoding and feeding the virtual microphone.
    pub mic_stream_active: bool,
    /// Phone-reported mic state (see MicState codes in net/telemetry.rs).
    pub phone_mic_state: u8,
    /// Extra phone-reported mic detail (error text, "denied via settings", …).
    pub phone_mic_detail: String,
    /// Which OS recording device the decoded phone audio feeds, empty when none.
    pub virtual_mic_name: String,
    /// Official download page of a missing virtual-microphone component
    /// (Windows: VB-CABLE), empty when nothing is missing.
    pub virtual_mic_setup_url: String,
    /// Cumulative phone audio playback totals from tag 0x15.
    pub phone_audio: Option<crate::net_monitor::PhoneAudioTotals>,
    /// Latest accepted phone telemetry socket address (echo + control target).
    pub phone_addr: Option<std::net::SocketAddr>,
    /// Continuous network monitor state + its latest snapshot.
    pub net_monitor: crate::net_monitor::NetMonitor,
    pub net_metrics: crate::net_monitor::NetMetricsSnapshot,
    /// Popup-worthy events waiting for the UI (see alerts.rs).
    pub alerts: crate::alerts::AlertQueue,
    pub hand_enabled: bool,
    pub hand_overlay: bool,
    pub hand_min_detection: i32,
    pub hand_min_presence: i32,
    pub hand_min_tracking: i32,
    /// Frames between full palm re-scans (0 = re-scan every frame). Between
    /// scans the sidecar keeps a cheap one-slot tracker; the expensive palm
    /// detector only runs on schedule to find or drop a second hand.
    pub hand_palm_every: i32,
    pub install_busy: bool,
    pub install_note: String,
    pub install_progress: f32,
    pub steamvr_running: bool,
    pub driver_present: bool,
    pub steamvr_note: String,
    pub settings: SettingsView,
    /// Controls-tab gesture bindings (loaded from gesture_bindings.json).
    pub gestures: crate::gestures::GestureStore,
    /// Controller mount calibration (axis remap + offsets), loaded from
    /// controller_calibration.json; applied to the /pose/raw device pose.
    pub controller_calibration: crate::controller_calibration::ControllerCalibration,
    /// Explicit profile activation, even when its driver projection is equal.
    pub input_profile_revision: u64,
    pub input_undo: Vec<crate::gestures::GestureStore>,
    pub input_error: String,
    pub input_live: [[f32;25];2],
    pub input_seen: Option<std::time::Instant>,
    /// Physical gamepad pipeline. Present in every build; the OS source only
    /// runs when Controller Mode is `gamepad`.
    pub pad_engine: crate::gamepad::runtime::PadEngine,
    /// Last UI snapshot of the pad pipeline, refreshed on the UI cadence.
    pub pad_view: crate::gamepad::runtime::PadView,
    /// Row indices whose binding was dropped because the active pad does not
    /// have that input. Shown once, then cleared.
    pub pad_cleared_rows: Vec<usize>,
    /// Set by the pad thread when the active device vanished, cleared when the
    /// UI has shown it once.
    pub pad_notice_pending: bool,
    /// Live "listen for input" session, or `None`.
    pub pad_listen: Option<crate::gamepad::listen::ListenSession>,
    pub pad_listen_status: Option<crate::gamepad::listen::ListenStatus>,
    pub pad_listen_target: usize,
    /// Controller Mode in AppState form: `true` while the driver setting reads
    /// `gamepad`. The runtime thread reads it every tick, so flipping it is all
    /// a mode change needs.
    pub gamepad_mode: bool,
    pub input_presets: crate::gestures::PresetLibrary,
    gyro_pulse_count: u64,
    hand_pulse_count: u64,
    camera_pulse_count: u64,
    rotation_tick: u32,
    fps_window_started: Instant,
}
impl Default for AppState {
    fn default() -> Self {
        Self {
            driver_connected: false,
            encoder_active: false,
            encoder_name: "gpu".into(),
            driver_version: "unknown".into(),
            phone_version: "unknown".into(),
            phone_connected: false,
            phone_ip: "0.0.0.0".into(),
            stream_fps: 0,
            latency_ms: 0,
            packets_total: 0,
            gyro_fps: 0,
            hand_fps: 0,
            hands_detected: 0,
            log: vec!["bridge started".to_string()],
            preview_driver_fps: 0,
            preview_bitrate_kbps: 0,
            preview_frames: 0,
            preview_drops: 0,
            camera_connected: false,
            camera_frame: None,
            camera_frame_time: Instant::now(),
            camera_fps: 0,
            latest_gyro: [0.0; 3],
            latest_accel: [0.0; 3],
            latest_mag: [0.0; 3],
            latest_timestamp_ms: 0,
            head_quat: [1.0, 0.0, 0.0, 0.0],
            net_frames_decoded: 0,
            net_stalls: 0,
            net_decoded_fps: 0.0,
            applied_width: 2880,
            applied_height: 1620,
            applied_fps: 60,
            applied_bitrate_mbps: 20,
            user_bitrate_mbps: 20,
            net_stalls_seen: false,
            audio_playback_enabled: true,
            audio_bitrate_bps: crate::audio::Quality::default().downlink_bitrate(),
            audio_capture_endpoint: String::new(),
            audio_capture: Default::default(),
            audio_outputs: Vec::new(),
            audio_outputs_error: String::new(),
            mic_backend: MicBackendStatus::default(),
            phone_mic_enabled: false,
            bandwidth_management: true,
            network_monitor: true,
            audio_stream_active: false,
            mic_stream_active: false,
            phone_mic_state: 0,
            phone_mic_detail: String::new(),
            virtual_mic_name: String::new(),
            virtual_mic_setup_url: String::new(),
            phone_audio: None,
            phone_addr: None,
            net_monitor: crate::net_monitor::NetMonitor::default(),
            net_metrics: crate::net_monitor::NetMetricsSnapshot::default(),
            alerts: crate::alerts::AlertQueue::default(),
            hand_enabled: true,
            hand_overlay: true,
            hand_min_detection: 50,
            hand_min_presence: 50,
            hand_min_tracking: 50,
            hand_palm_every: 1,
            install_busy: false,
            install_note: String::new(),
            install_progress: 0.0,
            steamvr_running: false,
            driver_present: false,
            steamvr_note: String::new(),
            settings: SettingsView::default(),
            gestures: crate::gestures::GestureStore::defaults(),
            controller_calibration: crate::controller_calibration::ControllerCalibration::default(),
            input_profile_revision: 0, input_undo: Vec::new(), input_error:String::new(), input_live:[[0.;25];2], input_seen:None,
            // Bindings are user state: loaded once here, written on every edit
            // by AppCore::pad_commit. A missing or unreadable file falls back to
            // the stock mapping rather than failing startup.
            pad_engine: crate::gamepad::runtime::PadEngine::new(
                crate::gamepad::bindings::PadBindingSet::load_from(
                    &bridge_core::paths::gamepad_bindings_path(),
                ),
                crate::gamepad::map::PadHand::Right,
                false),
            pad_view: crate::gamepad::runtime::PadView::default(),
            pad_cleared_rows: Vec::new(), pad_notice_pending: false, pad_listen: None, pad_listen_status: None,
            pad_listen_target: 0, gamepad_mode: false,
            input_presets: crate::gestures::PresetLibrary::default(),
            gyro_pulse_count: 0,
            hand_pulse_count: 0,
            camera_pulse_count: 0,
            rotation_tick: 0,
            fps_window_started: Instant::now(),
        }
    }
}
/// Minimum late-reset growth within one phone audio report that is treated
/// as a genuine stream failure (not idle/corking noise).
const RESET_ALERT_MIN_DELTA: u64 = 3;

impl AppState {
    /// Appends a ring-log line, dropping the oldest past MAX_LOG_LINES.
    /// All user-visible events (connects, installs, timeouts) flow through here.
    pub fn push_log(&mut self, line: String) {
        self.log.push(line);
        if self.log.len() > MAX_LOG_LINES {
            let excess = self.log.len() - MAX_LOG_LINES;
            self.log.drain(0..excess);
        }
    }
    /// True on every ROTATION_LOG_EVERY-th rotation sample. Sampled instead of
    /// logged per sample because rotation runs at ~50-100Hz and would evict the
    /// entire ring log within seconds.
    pub fn log_rotation_tick(&mut self) -> bool {
        self.rotation_tick = self.rotation_tick.wrapping_add(1);
        self.rotation_tick % ROTATION_LOG_EVERY == 0
    }
    /// Rolls the 1-second FPS window: converts pulse counts (gyro/hand/camera)
    /// into per-second rates and restarts the window. Called on every sample;
    /// cheap no-op until a full second elapsed.
    pub fn recompute_fps(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.fps_window_started);
        if elapsed.as_millis() >= 1000 {
            let dt = elapsed.as_secs_f32().max(0.001);
            self.gyro_fps = (self.gyro_pulse_count as f32 / dt) as i32;
            self.hand_fps = (self.hand_pulse_count as f32 / dt) as i32;
            self.camera_fps = (self.camera_pulse_count as f32 / dt) as i32;
            self.gyro_pulse_count = 0;
            self.hand_pulse_count = 0;
            self.camera_pulse_count = 0;
            self.fps_window_started = now;
        }
    }
    /// Folds one gyro sample in: latest values for the diagnostics tab plus
    /// pulse/packet counters for the FPS meter. Called from phone.rs.
    pub fn note_gyro(&mut self, sample: &crate::net::telemetry::GyroSample) {
        self.gyro_pulse_count += 1;
        self.packets_total += 1;
        self.latest_gyro = sample.angular_velocity;
        self.latest_accel = sample.acceleration;
        self.latest_mag = sample.magnetic_field;
        self.latest_timestamp_ms = sample.timestamp_ms;
    }
    /// Folds one phone hand hint in: packet tally only. The phone runs no
    /// inference, so this count is a hint and never drives hand_fps or
    /// hands_detected: those come from the bridge detect loop via
    /// note_hand_tracked. Called from phone.rs for trusted senders only.
    pub fn note_hand(&mut self, _hands: u8) {
        self.packets_total += 1;
    }
    /// Folds one completed detect pass in: tracked-hand count plus the
    /// hand_fps pulse. MediaPipe inference happens on the detect loop, so this
    /// is where the real hand-tracking rate is known. Called from camera.rs.
    pub fn note_hand_tracked(&mut self, hands: usize) {
        self.hand_pulse_count += 1;
        self.hands_detected = hands as i32;
    }
    /// Caches the latest phone head-orientation quat [w,x,y,z] for the hand
    /// pipeline: camera.rs composes it into the skeleton device pose so the
    /// driver can copy the 0x13 packet verbatim. Identity until the first
    /// rotation sample arrives. Called from phone.rs.
    pub fn note_rotation(&mut self, quat: [f32; 4]) {
        self.head_quat = quat;
    }
    /// Records phone decode health without changing the encoder. Never
    /// pushes bitrate by itself: only the bandwidth allocator does.
    pub fn note_net_stats(&mut self, stats: &crate::net::telemetry::NetStats) {
        // The phone counts a stall when no frame decoded for 3 s: that is an
        // unexpected video interruption worth surfacing (deduplicated). The
        // first report after connect only sets the baseline.
        if stats.stalls > self.net_stalls && self.phone_connected && self.net_stalls_seen {
            self.alerts.raise(
                crate::alerts::AlertKind::VideoStreamReset,
                format!("phone decoder stalled ({} total)", stats.stalls),
            );
        } else if stats.stalls == self.net_stalls && stats.decoded_fps > 0.0 {
            // Frames are decoding again and no new stall accrued: the stream
            // recovered — drop any obsolete pending reset warning.
            self.alerts.clear(crate::alerts::AlertKind::VideoStreamReset);
        }
        self.net_stalls_seen = true;
        self.net_frames_decoded = stats.frames_decoded;
        self.net_stalls = stats.stalls;
        self.net_decoded_fps = stats.decoded_fps;
        self.packets_total += 1;
    }
    /// Folds the phone's mic-permission/capture state (tag 0x14) in and raises
    /// popup alerts exactly on the transitions that need user action. Same
    /// state reports are no-ops (UDP retries must not re-alert).
    pub fn note_mic_status(&mut self, state: u8, aec: bool, ns: bool, agc: bool, detail: &str) {
        let previous = self.phone_mic_state;
        self.phone_mic_state = state;
        self.phone_mic_detail = if detail.is_empty() {
            format!("aec={} ns={} agc={}", aec as u8, ns as u8, agc as u8)
        } else {
            detail.to_string()
        };
        use crate::alerts::AlertKind;
        if previous != state {
            match state {
                crate::net::telemetry::MIC_STATE_REQUESTING => {
                    self.alerts.raise(AlertKind::MicPermissionRequired, String::new());
                }
                crate::net::telemetry::MIC_STATE_DENIED => {
                    self.alerts.raise(AlertKind::MicPermissionDenied, String::new());
                }
                crate::net::telemetry::MIC_STATE_BLOCKED => {
                    self.alerts.raise(AlertKind::MicPermissionBlocked, String::new());
                }
                crate::net::telemetry::MIC_STATE_ERROR => {
                    self.alerts.raise(
                        AlertKind::AudioInitFailed,
                        format!("phone microphone capture failed {detail}").trim().to_string(),
                    );
                }
                _ => {}
            }
        }
    }
    /// Folds the phone's cumulative audio playback totals (tag 0x15) in; the
    /// network monitor derives underrun rates from deltas.
    pub fn note_phone_audio(&mut self, totals: crate::net_monitor::PhoneAudioTotals) {
        // The phone resets its jitter buffer when the stream stalls or
        // arrives too late to play. While the bridge is actively sending
        // that is an audible interruption worth one (deduplicated) alert.
        // The first report is the baseline; a counter that moved backwards
        // (phone app restarted) re-baselines silently.
        if let Some(prev) = self.phone_audio {
            let delta = totals.late_resets.saturating_sub(prev.late_resets);
            // Reports arrive roughly every 2 s. One or two jitter-buffer
            // resets per report are the idle/corking noise floor (an idle
            // desktop monitor goes quiet, the buffer re-anchors); three or
            // more in one report means the stream genuinely fell apart.
            if delta >= RESET_ALERT_MIN_DELTA
                && self.audio_playback_enabled
                && self.audio_stream_active
                && self.phone_connected
            {
                self.alerts.raise(
                    crate::alerts::AlertKind::AudioStreamReset,
                    format!("phone audio buffer reset ({} since last report)", delta),
                );
            } else if delta == 0 {
                // Clean report: the stream recovered (or never broke) — drop
                // any obsolete pending reset warning.
                self.alerts.clear(crate::alerts::AlertKind::AudioStreamReset);
            }
        }
        self.phone_audio = Some(totals);
    }
    /// Records one echo RTT observation into the network monitor.
    pub fn note_rtt(&mut self, now: Instant, ms: f32) {
        self.net_monitor.record_rtt(now, ms);
    }
    /// Raises a popup-worthy alert (deduplicated in alerts::AlertQueue).
    pub fn alert(&mut self, kind: crate::alerts::AlertKind, detail: String) {
        self.alerts.raise(kind, detail);
    }
    /// Remembers the last settings pushed to the driver so partial REST/UI
    /// updates can merge against them. Called by core.apply_settings.
    pub fn record_applied_settings(&mut self, width: i32, height: i32, fps: i32, bitrate_mbps: i32) {
        self.applied_width = width;
        self.applied_height = height;
        self.applied_fps = fps;
        self.applied_bitrate_mbps = bitrate_mbps;
        self.user_bitrate_mbps = bitrate_mbps;
    }
    /// A config push alone proves nothing about the encoder: the driver may
    /// fail to open the requested codec and produce no frames. The active
    /// pill waits for the driver's BRIDGE_STATS frame count instead
    /// (note_preview_stats); a push clears the flag until that evidence
    /// arrives. Called by core.apply_settings.
    pub fn mark_encoder_config_pushed(&mut self) {
        self.encoder_active = false;
    }
    /// Folds one BRIDGE_STATS line in: driver fps/bitrate/frames/drops for the
    /// preview readout. stream_fps mirrors the driver fps. The encoder-active
    /// pill tracks the driver's sent-frame count: a config push is intent, the
    /// frame counter is the encoder actually working. Called from driver.rs.
    pub fn note_preview_stats(&mut self, fps: i32, bitrate_kbps: i32, frames: u64, drops: u64) {
        self.preview_driver_fps = fps;
        self.stream_fps = fps;
        self.preview_bitrate_kbps = bitrate_kbps;
        self.preview_frames = frames;
        self.preview_drops = drops;
        self.encoder_active = frames > 0;
    }
    /// Stores a decoded camera frame for the UI poller and counts it toward
    /// camera FPS. Called from the camera detect thread.
    pub fn note_camera_frame(&mut self, w: u32, h: u32, rgba: Vec<u8>) {
        self.pulse_camera_frame();
        self.store_camera_frame(w, h, rgba);
    }
    /// Counts a camera frame toward FPS without storing pixels: while the
    /// inference thread owns the stored preview (hand overlay), the detect
    /// thread still meters the camera here.
    pub fn pulse_camera_frame(&mut self) {
        self.camera_pulse_count += 1;
        self.recompute_fps();
    }
    /// Stores the frame without touching FPS counters: the overlay path where
    /// the frame was already counted. First frame also flips the connected
    /// pill and logs it.
    pub fn store_camera_frame(&mut self, w: u32, h: u32, rgba: Vec<u8>) {
        self.camera_frame = Some((w, h, rgba));
        self.camera_frame_time = Instant::now();
        if !self.camera_connected {
            self.camera_connected = true;
            self.push_log("camera connected".into());
        }
    }
    /// Drops the camera-connected pill when no frame arrived for 3s. Polled
    /// by the UI slow loop so a dead phone camera clears the indicator.
    pub fn check_camera_liveness(&mut self) {
        if self.camera_connected && self.camera_frame_time.elapsed().as_secs() > 3 {
            self.camera_connected = false;
            self.push_log("camera disconnected".into());
        }
    }
}
/// Gated log helper for net threads: pushes the formatted line only when
/// verbose logging is on. Locks the state briefly; drops the line on
/// contention instead of blocking the hot path.
#[macro_export]
macro_rules! debug_log {
    ($state:expr, $($arg:tt)*) => {
        if $crate::app::debug_enabled() {
            if let Ok(mut s) = $state.lock() {
                s.push_log(format!($($arg)*));
            }
        }
    };
}
#[cfg(test)]
mod tests {
    // State-method tests: ring-log cap, FPS window roll, per-packet tallies,
    // phone telemetry bookkeeping and alert raising. Test names read as the
    // spec.
    use std::time::Duration;
    use super::*;
    #[test]
    fn phone_audio_resets_alert_only_while_streaming_after_a_baseline() {
        use crate::net_monitor::PhoneAudioTotals;
        let mut s = AppState::default();
        s.phone_connected = true;
        s.audio_stream_active = true;
        let totals = |late_resets| PhoneAudioTotals { lost: 0, concealed: 0, late_resets };
        s.note_phone_audio(totals(5));
        assert!(s.alerts.pop().is_none(), "first report is only the baseline");
        // Idle/corking noise: fewer than RESET_ALERT_MIN_DELTA resets per
        // report are not a failure and must not popup.
        s.note_phone_audio(totals(6));
        s.note_phone_audio(totals(7));
        assert!(s.alerts.pop().is_none(), "small deltas stay silent");
        // A genuine failure accrues several resets inside one report window.
        s.note_phone_audio(totals(10));
        assert_eq!(s.alerts.pop().map(|e| e.key), Some("audio_stream_reset"));
        s.audio_stream_active = false;
        s.note_phone_audio(totals(20));
        assert!(s.alerts.pop().is_none(), "no alert while the bridge is not sending");
    }

    #[test]
    fn phone_audio_clean_report_clears_a_pending_reset_alert() {
        use crate::net_monitor::PhoneAudioTotals;
        let mut s = AppState::default();
        s.phone_connected = true;
        s.audio_stream_active = true;
        let totals = |late_resets| PhoneAudioTotals { lost: 0, concealed: 0, late_resets };
        s.note_phone_audio(totals(0));
        s.note_phone_audio(totals(4)); // >= 3 in one report: fires
        assert_eq!(s.alerts.pending_count(), 1, "genuine failure raises");
        s.note_phone_audio(totals(4)); // no growth: recovered
        assert_eq!(s.alerts.pending_count(), 0, "recovery drops the obsolete warning");
    }

    #[test]
    fn net_stats_recovery_clears_a_pending_video_reset_alert() {
        let stats = |stalls: u32, decoded_fps: f32| crate::net::telemetry::NetStats {
            timestamp_ms: 0,
            frames_decoded: 100,
            stalls,
            decoded_fps,
        };
        let mut s = AppState::default();
        s.phone_connected = true;
        s.note_net_stats(&stats(0, 30.0)); // baseline
        s.note_net_stats(&stats(1, 0.0));  // stall: fires
        assert_eq!(s.alerts.pending_count(), 1);
        s.note_net_stats(&stats(1, 25.0)); // same stall, frames decoding: recovered
        assert_eq!(s.alerts.pending_count(), 0, "recovery drops the obsolete warning");
    }
    #[test]
    fn log_ring_keeps_only_the_newest_lines() {
        let mut s = AppState::default();
        for i in 0..(MAX_LOG_LINES + 5) {
            s.push_log(format!("line {}", i));
        }
        assert_eq!(s.log.len(), MAX_LOG_LINES);
        assert_eq!(s.log.first().unwrap(), "line 5");
        assert_eq!(*s.log.last().unwrap(), format!("line {}", MAX_LOG_LINES + 4));
    }
    #[test]
    fn fps_counters_roll_after_a_second() {
        let mut s = AppState::default();
        s.fps_window_started = Instant::now() - Duration::from_secs(2);
        s.gyro_pulse_count = 2000;
        s.hand_pulse_count = 4;
        s.recompute_fps();
        assert!((500..=2000).contains(&s.gyro_fps));
        assert!((1..=4).contains(&s.hand_fps));
        assert_eq!(s.gyro_pulse_count, 0);
        assert_eq!(s.hand_pulse_count, 0);
    }
    #[test]
    fn fps_counters_do_not_roll_within_the_first_second() {
        let mut s = AppState::default();
        s.gyro_pulse_count = 5;
        s.recompute_fps();
        assert_eq!(s.gyro_fps, 0);
        assert_eq!(s.gyro_pulse_count, 5);
    }
    #[test]
    fn every_telemetry_packet_counts_toward_the_tally() {
        let mut s = AppState::default();
        s.note_gyro(&crate::net::telemetry::GyroSample::default());
        s.note_hand(2);
        assert_eq!(s.packets_total, 2);
    }
    #[test]
    fn phone_hand_hint_does_not_drive_the_hand_meters() {
        // The phone runs no inference, so its hint is a packet tally only.
        // hands_detected and hand_fps belong to the bridge detect loop.
        let mut s = AppState::default();
        s.note_hand(2);
        assert_eq!(s.hands_detected, 0);
        assert_eq!(s.hand_pulse_count, 0);
    }
    #[test]
    fn detect_loop_sets_hand_count_and_pulses_the_fps_meter() {
        let mut s = AppState::default();
        s.note_hand_tracked(2);
        s.note_hand_tracked(1);
        assert_eq!(s.hands_detected, 1);
        assert_eq!(s.hand_pulse_count, 2);
    }
    #[test]
    fn hand_tracking_is_on_by_default() {
        assert!(AppState::default().hand_enabled);
    }
    fn net_stats(stalls: u32, fps: f32) -> crate::net::telemetry::NetStats {
        crate::net::telemetry::NetStats {
            timestamp_ms: 1,
            frames_decoded: 120,
            stalls,
            decoded_fps: fps,
        }
    }
    fn live_state() -> AppState {
        let mut s = AppState::default();
        s.driver_connected = true;
        s
    }
    #[test]
    fn net_stats_report_only_updates_counters() {
        let mut s = live_state();
        s.note_net_stats(&net_stats(3, 55.0));
        assert_eq!(s.net_stalls, 3);
        assert_eq!(s.net_decoded_fps, 55.0);
        assert_eq!(s.net_frames_decoded, 120);
        assert_eq!(s.applied_bitrate_mbps, 20);
    }
    #[test]
    fn record_applied_settings_stores_the_push() {
        let mut s = live_state();
        s.record_applied_settings(2880, 1620, 60, 12);
        assert_eq!(s.applied_width, 2880);
        assert_eq!(s.applied_height, 1620);
        assert_eq!(s.applied_fps, 60);
        assert_eq!(s.applied_bitrate_mbps, 12);
    }
    #[test]
    fn encoder_active_requires_encoder_frames_not_the_config_push() {
        let mut s = live_state();
        assert!(!s.encoder_active, "fresh state carries no encoder evidence");
        s.mark_encoder_config_pushed();
        assert!(
            !s.encoder_active,
            "a config push alone must not claim encoder activity"
        );
        s.note_preview_stats(60, 20000, 5, 0);
        assert!(s.encoder_active, "frames actually sent light the pill");
        s.mark_encoder_config_pushed();
        assert!(
            !s.encoder_active,
            "a rebuild waits for its own first frames"
        );
        s.note_preview_stats(60, 20000, 0, 0);
        assert!(
            !s.encoder_active,
            "a stats observation with zero frames keeps the pill off"
        );
    }
}

/// Which virtual-microphone backend this platform uses and whether it can
/// be used right now.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct MicBackendStatus {
    /// "pulse" (PulseAudio / PipeWire-Pulse), "vb-cable", or "" before the
    /// first check / on unsupported platforms.
    pub backend: &'static str,
    pub available: bool,
    /// Server name ("PulseAudio (on PipeWire 1.0.5)") or capture endpoint
    /// name when available; the reason when not.
    pub detail: String,
}
