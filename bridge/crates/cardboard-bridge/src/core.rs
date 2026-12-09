use std::io::{Read, Write};
use std::net::UdpSocket;
use std::ops::Deref;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use crate::app::{AppState, SharedState};
use crate::net::mediapipe::{MediapipeClient, Reclaim};
use crate::net::{self, EncoderChoice, DRIVER_DISCOVERY_PORT, MEDIAPIPE_PORT, VIDEO_PORT};
use bridge_core::paths;
/// Cargo package version (tool-required x.y.z, not the release identity):
/// reported by /health, StatusSnapshot and the protocol v2 hello. The UI shows
/// the commit number (BRIDGE_BUILD_COUNT) instead.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Preview frame size the ffmpeg decode scales to (keeps the hub cheap).
pub const PREVIEW_W: u32 = 480;
pub const PREVIEW_H: u32 = 270;
/// Stream settings before the first apply: 2880x1620 @ 60fps, 20 Mbps.
pub const APPLIED_DEFAULTS: (i32, i32, i32, i32) = (2880, 1620, 60, 20);
/// JSON-serializable copy of AppState for GET /status and the Slint pollers.
/// Field order is covered by a stability test (hub bindings depend on it).
/// One enum option of a settings row (UI/REST boundary). Unsupported options
/// carry the driver's reason verbatim.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SettingsOptionSnapshot {
    pub value: String,
    pub supported: bool,
    pub reason: String,
}

/// One render-ready settings row for the UI/REST boundary: display strings
/// are precomputed here so the pollers stay dumb copies. The label keeps both
/// locales; the active UI picks one.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SettingsRowSnapshot {
    pub id: String,
    pub label: String,
    pub label_pt_br: String,
    pub description: String,
    pub description_pt_br: String,
    pub kind: String,
    pub value_text: String,
    pub effective_text: String,
    pub pending: bool,
    pub editable: bool,
    pub read_only: bool,
    pub apply_mode: String,
    pub restart_note: String,
    pub options_text: String,
    pub depends_note: String,
    pub min_text: String,
    pub max_text: String,
    pub step_text: String,
    pub options_note: String,
    pub options: Vec<SettingsOptionSnapshot>,
    /// Numeric driver bounds (schema truth) for controls that must snap and
    /// clamp in the UI: Slint cannot parse the `*_text` strings.
    pub min_value: f64,
    pub max_value: f64,
    pub step_value: f64,
}

/// JSON-serializable copy of AppState for GET /status and the Slint pollers.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StatusSnapshot {
    pub app_version: String,
    pub driver_connected: bool,
    pub encoder_active: bool,
    pub encoder_name: String,
    pub phone_connected: bool,
    pub phone_ip: String,
    pub stream_fps: i32,
    pub latency_ms: i32,
    pub packets_total: u64,
    pub gyro_fps: i32,
    pub hand_fps: i32,
    pub hands_detected: i32,
    pub preview_driver_fps: i32,
    pub preview_bitrate_kbps: i32,
    pub preview_frames: u64,
    pub preview_drops: u64,
    pub camera_connected: bool,
    pub camera_fps: i32,
    pub camera_detected_hands: usize,
    pub latest_gyro_x: f32,
    pub latest_gyro_y: f32,
    pub latest_gyro_z: f32,
    pub latest_accel_x: f32,
    pub latest_accel_y: f32,
    pub latest_accel_z: f32,
    pub latest_mag_x: f32,
    pub latest_mag_y: f32,
    pub latest_mag_z: f32,
    pub net_frames_decoded: u32,
    pub net_stalls: u32,
    pub net_decoded_fps: f32,
    // ---- Audio subsystem ----
    pub audio_playback_enabled: bool,
    pub audio_bitrate_bps: u32,
    pub phone_mic_enabled: bool,
    pub bandwidth_management: bool,
    pub network_monitor: bool,
    pub audio_stream_active: bool,
    pub mic_stream_active: bool,
    pub phone_mic_state: u8,
    pub phone_mic_detail: String,
    pub virtual_mic_name: String,
    pub virtual_mic_setup_url: String,
    pub alerts_pending: usize,
    pub net_metrics: crate::net_monitor::NetMetricsSnapshot,
    pub applied_bitrate_mbps: i32,
    pub hand_enabled: bool,
    pub hand_overlay: bool,
    pub hand_min_detection: i32,
    pub hand_min_presence: i32,
    pub hand_min_tracking: i32,
    pub hand_palm_every: i32,
    pub install_busy: bool,
    pub install_note: String,
    pub driver_present: bool,
    pub steamvr_note: String,
    pub applied_width: i32,
    pub applied_height: i32,
    pub applied_fps: i32,
    pub driver_version: String,
    pub phone_version: String,
    pub install_progress: f32,
    pub steamvr_running: bool,
    pub settings_status: String,
    pub settings_stale: bool,
    pub settings_error: String,
    pub settings_restart_level: String,
    pub settings_driver_version: String,
    pub settings_recovered_from_corrupt: bool,
    pub settings_last_result: Option<(String, bool, String)>,
    pub settings_rows: Vec<SettingsRowSnapshot>,
}

/// Renders one row into its display snapshot. `ready` gates editability:
/// nothing is editable before a full state load or while stale.
fn settings_row_snapshot(row: &crate::app::SettingsRow, ready: bool) -> SettingsRowSnapshot {
    use crate::net::settings_client::{ApplyMode, SettingKind};
    use crate::net::settings_service::value_text;
    let kind_str = row.cap.kind.as_str().to_string();
    let restart_note = match row.cap.apply_mode {
        ApplyMode::Hot => String::new(),
        ApplyMode::StreamRestart => "stream restart".into(),
        ApplyMode::SteamVRRestart => "SteamVR restart".into(),
    };
    let options_text = row
        .cap
        .options
        .iter()
        .map(|o| {
            if o.supported {
                format!("{} ✓", o.value)
            } else {
                format!("{} ✗ ({})", o.value, o.reason)
            }
        })
        .collect::<Vec<_>>()
        .join(" / ");
    let depends_note = row
        .cap
        .depends_on
        .as_ref()
        .map(|(id, equals)| format!("requires {id} = {}", crate::net::settings_service::value_text(equals)))
        .unwrap_or_default();
    let fmt_dim = |v: f64| {
        if v.fract() == 0.0 {
            format!("{}", v as i64)
        } else {
            format!("{v}")
        }
    };
    let (min_text, max_text, step_text) = match row.cap.kind {
        SettingKind::Int | SettingKind::Float => (
            fmt_dim(row.cap.min),
            fmt_dim(row.cap.max),
            fmt_dim(row.cap.step),
        ),
        _ => (String::new(), String::new(), String::new()),
    };
    let options = row
        .cap
        .options
        .iter()
        .map(|o| SettingsOptionSnapshot { value: o.value.clone(), supported: o.supported, reason: o.reason.clone() })
        .collect();
    let options_note = row
        .cap
        .options
        .iter()
        .filter(|o| !o.supported)
        .map(|o| format!("{} unavailable: {}", o.value, o.reason))
        .collect::<Vec<_>>()
        .join("; ");
    SettingsRowSnapshot {
        id: row.cap.id.clone(),
        label: row.cap.label.clone(),
        label_pt_br: row.cap.label_pt_br.clone(),
        description: row.cap.description.clone(),
        description_pt_br: row.cap.description_pt_br.clone(),
        kind: kind_str,
        value_text: value_text(&row.requested),
        effective_text: value_text(&row.effective),
        pending: row.pending,
        editable: ready && !row.cap.read_only,
        read_only: row.cap.read_only,
        apply_mode: row.cap.apply_mode.as_str().to_string(),
        restart_note,
        options_text,
        depends_note,
        min_text,
        max_text,
        step_text,
        options,
        options_note,
        min_value: row.cap.min,
        max_value: row.cap.max,
        step_value: row.cap.step,
    }
}

impl From<&AppState> for StatusSnapshot {
    /// Snapshots live state for the UI/REST boundary. Copies every field so
    /// readers never hold the state lock while rendering.
    fn from(s: &AppState) -> Self {
        Self {
            app_version: APP_VERSION.to_string(),
            driver_connected: s.driver_connected,
            encoder_active: s.encoder_active,
            encoder_name: s.encoder_name.clone(),
            phone_connected: s.phone_connected,
            phone_ip: s.phone_ip.clone(),
            stream_fps: s.stream_fps,
            latency_ms: s.latency_ms,
            packets_total: s.packets_total,
            gyro_fps: s.gyro_fps,
            hand_fps: s.hand_fps,
            hands_detected: s.hands_detected,
            preview_driver_fps: s.preview_driver_fps,
            preview_bitrate_kbps: s.preview_bitrate_kbps,
            preview_frames: s.preview_frames,
            preview_drops: s.preview_drops,
            camera_connected: s.camera_connected,
            camera_fps: s.camera_fps,
            camera_detected_hands: s.hands_detected as usize,
            latest_gyro_x: s.latest_gyro[0],
            latest_gyro_y: s.latest_gyro[1],
            latest_gyro_z: s.latest_gyro[2],
            latest_accel_x: s.latest_accel[0],
            latest_accel_y: s.latest_accel[1],
            latest_accel_z: s.latest_accel[2],
            latest_mag_x: s.latest_mag[0],
            latest_mag_y: s.latest_mag[1],
            latest_mag_z: s.latest_mag[2],
            net_frames_decoded: s.net_frames_decoded,
            net_stalls: s.net_stalls,
            net_decoded_fps: s.net_decoded_fps,
            audio_playback_enabled: s.audio_playback_enabled,
            audio_bitrate_bps: s.audio_bitrate_bps,
            phone_mic_enabled: s.phone_mic_enabled,
            bandwidth_management: s.bandwidth_management,
            network_monitor: s.network_monitor,
            audio_stream_active: s.audio_stream_active,
            mic_stream_active: s.mic_stream_active,
            phone_mic_state: s.phone_mic_state,
            phone_mic_detail: s.phone_mic_detail.clone(),
            virtual_mic_name: s.virtual_mic_name.clone(),
            virtual_mic_setup_url: s.virtual_mic_setup_url.clone(),
            alerts_pending: s.alerts.pending_count(),
            net_metrics: s.net_metrics.clone(),
            applied_bitrate_mbps: s.applied_bitrate_mbps,
            hand_enabled: s.hand_enabled,
            hand_overlay: s.hand_overlay,
            hand_min_detection: s.hand_min_detection,
            hand_min_presence: s.hand_min_presence,
            hand_min_tracking: s.hand_min_tracking,
            hand_palm_every: s.hand_palm_every,
            install_busy: s.install_busy,
            install_note: s.install_note.clone(),
            driver_present: s.driver_present,
            steamvr_note: s.steamvr_note.clone(),
            applied_width: s.applied_width,
            applied_height: s.applied_height,
            applied_fps: s.applied_fps,
            driver_version: s.driver_version.clone(),
            phone_version: s.phone_version.clone(),
            install_progress: s.install_progress,
            steamvr_running: s.steamvr_running,
            settings_status: s.settings.status.as_str().to_string(),
            settings_stale: s.settings.stale,
            settings_error: s.settings.error.clone(),
            settings_restart_level: s.settings.restart_level.clone(),
            settings_driver_version: s.settings.driver_version.clone(),
            settings_recovered_from_corrupt: s.settings.recovered_from_corrupt,
            settings_last_result: s
                .settings
                .last_result
                .as_ref()
                .filter(|r| r.fresh())
                .map(|r| (r.id.clone(), r.ok, r.text.clone())),
            settings_rows: {
                let ready = s.settings.status == crate::app::SettingsConnStatus::Ready;
                s.settings.rows.iter().map(|row| {
                    let mut visible = row.clone();
                    if let Some((_, value)) = s.settings.edits.get(&row.cap.id) {
                        visible.requested = value.clone();
                        visible.pending = true;
                    }
                    settings_row_snapshot(&visible, ready)
                }).collect()
            },
        }
    }
}
/// Stream settings echoed back by POST /settings after a successful push.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AppliedSettings {
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate_mbps: i32,
    pub encoder: String,
}
/// Whether this process may spawn the real python sidecar. Pure so the
/// test-mode policy is unit-testable without touching the wire port.
fn sidecar_spawn_allowed(test_mode_env: Option<String>, compiling_for_test: bool) -> bool {
    if test_mode_env.as_deref() == Some("1") {
        return false;
    }
    !compiling_for_test
}

/// Starts the hand-tracking sidecar chain at bridge boot: reuses a healthy
/// server when one already listens (dev restarts), reclaims the port from a
/// stale python holder, else spawns mediapipe_server.py next to the binary
/// and connects. Returns the client for the camera thread plus the child to
/// kill at shutdown. Every outcome is logged; (None, None) means hands stay
/// off but the rest of the bridge runs.
/// pub(crate) so the camera detect loop can respawn a sidecar that died
/// mid-session; returns (None, None) when hands stay off but the bridge runs.
pub(crate) fn spawn_mediapipe_server(state: &SharedState) -> (Option<MediapipeClient>, Option<Child>) {
    // Test runs own port 42073 through the fake sidecar; a real python
    // spawn here fights it for the fixed wire port across cargo's test
    // targets (one target's orphan holds the port while the next binds).
    // cfg!(test) covers in-process AppCore builds (lib unittests);
    // CARDBOARD_TEST_MODE=1 covers bridge binaries the e2e harness starts.
    if !sidecar_spawn_allowed(std::env::var("CARDBOARD_TEST_MODE").ok(), cfg!(test)) {
        if let Ok(mut s) = state.lock() {
            s.push_log("mediapipe: test mode, real sidecar spawn suppressed; hands use whatever listens on 42073".into());
        }
        return (None, None);
    }
    let (d, p, t, mh) = match state.lock() {
        Ok(s) => (
            s.hand_min_detection as f32 / 100.0,
            s.hand_min_presence as f32 / 100.0,
            s.hand_min_tracking as f32 / 100.0,
            s.hand_palm_every as f32,
        ),
        Err(_) => (0.5, 0.5, 0.5, 1.0),
    };
    if let Some(client) = MediapipeClient::connect_healthy(MEDIAPIPE_PORT, d, p, t, mh) {
        if let Ok(mut s) = state.lock() {
            s.push_log("mediapipe: connected to existing server".into());
        }
        return (Some(client), None);
    }
    if MediapipeClient::try_once(MEDIAPIPE_PORT).is_ok() {
        match MediapipeClient::reclaim_port(MEDIAPIPE_PORT) {
            Reclaim::Freed(pid) => {
                if let Ok(mut s) = state.lock() {
                    s.push_log(format!("mediapipe: killed stale sidecar (PID {pid}), starting fresh"));
                }
            }
            Reclaim::AlreadyFree => {
                if let Ok(mut s) = state.lock() {
                    s.push_log("mediapipe: stale server vanished, starting fresh".into());
                }
            }
            Reclaim::Refused(reason) => {
                if let Ok(mut s) = state.lock() {
                    s.push_log(format!(
                        "mediapipe: port {MEDIAPIPE_PORT} held by {reason}; not touching it — free the port and restart"
                    ));
                }
                return (None, None);
            }
        }
    }
    let script_path = {
        let cwd_candidate = std::path::PathBuf::from("mediapipe_server.py");
        let data_candidate = paths::user_data_dir().join("mediapipe_server.py");
        if cwd_candidate.is_file() {
            Some(cwd_candidate)
        } else if data_candidate.is_file() {
            Some(data_candidate)
        } else if let Some(exe_dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
            let near = exe_dir.join("mediapipe_server.py");
            if near.is_file() {
                Some(near)
            } else {
                let dev_candidate = exe_dir
                    .parent()
                    .and_then(|p| p.parent())
                    .and_then(|p| p.parent())
                    .map(|p| p.join("bridge").join("crates").join("cardboard-bridge").join("mediapipe_server.py"))
                    .filter(|p| p.is_file());
                if dev_candidate.is_some() {
                    dev_candidate
                } else {
                    exe_dir
                        .parent()
                        .and_then(|p| p.parent())
                        .map(|p| p.join("crates").join("cardboard-bridge").join("mediapipe_server.py"))
                        .filter(|p| p.is_file())
                }
            }
        } else {
            None
        }
    };
    let Some(script_path) = script_path else {
        if let Ok(mut s) = state.lock() {
            s.push_log("mediapipe server script not found (expected in the user data dir, next to the binary, or in crates/cardboard-bridge/)".into());
        }
        return (None, None);
    };
    let (python_prog, python_args) = python_command();
    {
        let mut probe = Command::new(&python_prog);
        probe.args(&python_args).arg("--version");
        let ver = probe
            .output()
            .map(|o| {
                let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
                if s.trim().is_empty() {
                    s = String::from_utf8_lossy(&o.stderr).into_owned();
                }
                s.lines().next().unwrap_or("unknown").trim().to_string()
            })
            .unwrap_or_else(|_| "not runnable".to_string());
        if let Ok(mut s) = state.lock() {
            s.push_log(format!("mediapipe python: {python_prog} {ver}"));
        }
    }
    let mut child = match Command::new(&python_prog)
        .args(&python_args)
        .arg(&script_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            if let Ok(mut s) = state.lock() {
                s.push_log(format!("mediapipe server failed to start: {e}"));
            }
            return (None, None);
        }
    };
    if let Some(stderr) = child.stderr.take() {
        let log_state = state.clone();
        thread::spawn(move || {
            use std::io::BufRead;
            let reader = std::io::BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                eprintln!("[mediapipe-py] {line}");
                if let Ok(mut s) = log_state.lock() {
                    s.push_log(format!("[mediapipe-py] {line}"));
                }
            }
        });
    }
    if let Ok(mut s) = state.lock() {
        s.push_log(format!(
            "mediapipe server started (pid {})", child.id()
        ));
    }
    match MediapipeClient::connect(MEDIAPIPE_PORT) {
        Ok(client) => (Some(client), Some(child)),
        Err(e) => {
            if let Ok(mut s) = state.lock() {
                s.push_log(format!("mediapipe TCP connect failed: {e}"));
            }
            let _ = child.kill();
            (None, None)
        }
    }
}
/// Picks the python for the sidecar: the per-user venv created by the Linux
/// installer, the bundled Windows python, $PYTHON, then the platform launcher.
fn python_command() -> (String, Vec<String>) {
    if let Some(bundled) = bundled_python() {
        return (bundled, vec![]);
    }
    let venv = paths::user_data_dir().join("mediapipe-venv/bin/python");
    if venv.is_file() {
        return (venv.to_string_lossy().into_owned(), vec![]);
    }
    if let Ok(p) = std::env::var("PYTHON") {
        if !p.trim().is_empty() {
            return (p, vec![]);
        }
    }
    let candidates: Vec<(&str, Vec<&str>)> = if cfg!(windows) {
        vec![("py", vec!["-3"]), ("python", vec![])]
    } else {
        vec![("python3", vec![]), ("python", vec![])]
    };
    for (prog, args) in candidates {
        let ok = Command::new(prog)
            .args(&args)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return (
                prog.to_string(),
                args.into_iter().map(str::to_string).collect(),
            );
        }
    }
    (if cfg!(windows) { "python" } else { "python3" }.to_string(), vec![])
}
/// Installer-bundled interpreter next to the bridge exe (Windows python.exe,
/// Linux python/bin/python). None in dev checkouts, which use system python.
fn bundled_python() -> Option<String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.to_path_buf()))?;
    let candidates = [
        exe_dir.join("python").join("python.exe"),
        exe_dir.join("python").join("bin").join("python"),
    ];
    candidates.iter().find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
}
/// Logs the preview ffmpeg version at startup, or how to install it when
/// missing (then the video preview stays dark but everything else works).
fn log_ffmpeg_version(state: &SharedState) {
    match Command::new("ffmpeg").arg("-version").output() {
        Ok(out) if out.status.success() => {
            let first = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("ffmpeg")
                .trim()
                .to_string();
            if let Ok(mut s) = state.lock() {
                s.push_log(format!("preview ffmpeg: {first}"));
            }
        }
        _ => {
            if let Ok(mut s) = state.lock() {
                let hint = if cfg!(windows) {
                    "winget install ffmpeg"
                } else {
                    "ffmpeg via your package manager (or `bash scripts/install-linux.sh --deps`)"
                };
                s.push_log(format!("ffmpeg not found on PATH — preview stays dark; install {hint}"));
            }
        }
    }
}
/// UI-independent bridge owner: holds shared state plus the preview frame
/// slot, the ffmpeg decode child, and the MediaPipe client/child. All net
/// loops and installers run from here; main.rs only renders snapshots.
#[derive(Clone)]
pub struct AppCore {
    state: SharedState,
    preview_frame: Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>,
    preview_decode: Arc<Mutex<Option<PreviewDecodeHandle>>>,
    mediapipe_proc: Arc<Mutex<Option<Child>>>,
    mediapipe_client: Arc<Mutex<Option<MediapipeClient>>>,
    settings_tx: std::sync::mpsc::Sender<crate::net::settings_service::SettingsCommand>,
    /// Serialize partial audio read/merge/persist/publish across UI + REST.
    audio_updates: Arc<Mutex<()>>,
    /// PC -> phone audio downlink; runs for the whole bridge lifetime and
    /// self-gates on phone connection + the user setting.
    audio_downlink: Arc<Mutex<Option<crate::audio::downlink::AudioDownlink>>>,
    /// Phone -> PC microphone receiver; same lifetime/self-gating contract.
    mic_uplink: Arc<Mutex<Option<crate::audio::uplink::MicUplink>>>,
    /// Shared bandwidth allocator authority (tick driven by net_monitor).
    allocator: Arc<Mutex<crate::bandwidth::BandwidthAllocator>>,
    /// VB-CABLE setup progress (Windows; inert elsewhere).
    vbcable: Arc<crate::audio::vbcable_setup::SetupService>,
    /// Stops the device monitor thread.
    device_monitor_stop: Arc<std::sync::atomic::AtomicBool>,
}
/// Normal shutdown reaps the sidecar child: a bridge that exits without
/// killing python leaves it holding the wire port for its whole linger.
impl Drop for AppCore {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.mediapipe_proc.lock() {
            if let Some(mut child) = slot.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}
/// ffmpeg preview decode child handle. Killed on shutdown/restart.
struct PreviewDecodeHandle {
    child: Child,
}

/// Bridge-owned audio settings live next to the driver settings in the user
/// data dir; a separate document so driver upgrades never touch them.
pub fn audio_settings_dir() -> std::path::PathBuf {
    bridge_core::paths::user_data_dir()
}

/// Snapshot of the audio device state for the UI (see `AppCore::audio_ui`).
#[derive(Debug, Clone, Default)]
pub struct AudioUiState {
    pub capture_endpoint: String,
    pub outputs: Vec<crate::audio::devices::OutputDevice>,
    pub outputs_error: String,
    pub capture: crate::audio::devices::CaptureStatus,
    pub mic_backend: crate::app::MicBackendStatus,
}

const DOWNLINK_LIMITATIONS: &str = "Captures one output device's full mix (no per-application capture); the phone receives 48 kHz stereo Opus.";
const UPLINK_LIMITATIONS: &str = "The phone microphone is mono speech audio (24 kbps Opus); applications record it from the virtual microphone.";

/// Opens the system's sound settings so the user can verify the devices
/// (Windows: the classic Sound control panel's Recording tab).
fn open_sound_settings() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let r = std::process::Command::new("control").args(["mmsys.cpl,,1"]).spawn();
    #[cfg(not(target_os = "windows"))]
    let r: std::io::Result<std::process::Child> = Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "open your desktop's sound settings"));
    r.map(|_| ()).map_err(|e| e.to_string())
}

/// Refresh period of the device monitor (output devices + virtual-mic
/// backend). Enumeration is cheap (one pactl call / one MMDevice pass).
const DEVICE_MONITOR_PERIOD: Duration = Duration::from_secs(2);

/// One background thread keeps the output-device list and the virtual-mic
/// backend status current, so the UI reflects plug/unplug, installs and
/// removals without the user re-opening anything, and feeds VB-CABLE
/// endpoint detection to the setup state machine.
fn spawn_device_monitor(
    state: SharedState,
    vbcable: Arc<crate::audio::vbcable_setup::SetupService>,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    std::thread::Builder::new()
        .name("audio-devices".into())
        .spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                let outputs = crate::audio::devices::list_outputs();
                let mic = mic_backend_status(&vbcable);
                if let Ok(mut s) = state.lock() {
                    let (list, err) = match outputs {
                        Ok(l) => (l, String::new()),
                        Err(e) => (Vec::new(), e),
                    };
                    if s.audio_outputs != list {
                        let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
                        let line = format!("audio: output devices: {}", if names.is_empty() { "none".to_string() } else { names.join(", ") });
                        s.audio_outputs = list;
                        s.push_log(line);
                    }
                    if s.audio_outputs_error != err {
                        if !err.is_empty() {
                            let line = format!("audio: output device list unavailable: {err}");
                            s.push_log(line);
                        }
                        s.audio_outputs_error = err;
                    }
                    if s.mic_backend != mic {
                        s.mic_backend = mic;
                    }
                }
                std::thread::sleep(DEVICE_MONITOR_PERIOD);
            }
        })
        .expect("spawn device monitor");
}

fn mic_backend_status(vbcable: &crate::audio::vbcable_setup::SetupService) -> crate::app::MicBackendStatus {
    #[cfg(target_os = "windows")]
    {
        use crate::audio::vbcable_setup::Detection;
        let det = crate::audio::setup_platform::detect();
        let status = match &det {
            Detection::Ready { capture_name, .. } => crate::app::MicBackendStatus { backend: "vb-cable", available: true, detail: capture_name.clone() },
            Detection::NotInstalled => crate::app::MicBackendStatus { backend: "vb-cable", available: false, detail: "VB-CABLE is not installed".into() },
            Detection::Unavailable(e) | Detection::Failed(e) => crate::app::MicBackendStatus { backend: "vb-cable", available: false, detail: e.clone() },
            Detection::Unknown => crate::app::MicBackendStatus::default(),
        };
        vbcable.on_detection(det);
        status
    }
    #[cfg(target_os = "linux")]
    {
        let _ = vbcable;
        match crate::audio::linux_virtual_mic::detect() {
            crate::audio::virtual_mic::Availability::Ready(server) => crate::app::MicBackendStatus { backend: "pulse", available: true, detail: server },
            crate::audio::virtual_mic::Availability::NotInstalled(e) | crate::audio::virtual_mic::Availability::Unavailable(e) => {
                crate::app::MicBackendStatus { backend: "pulse", available: false, detail: e }
            }
            _ => crate::app::MicBackendStatus { backend: "pulse", available: false, detail: String::new() },
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = vbcable;
        crate::app::MicBackendStatus::default()
    }
}

fn on_off(v: bool) -> &'static str {
    if v { "on" } else { "off" }
}

/// The continuous network monitor + shared bandwidth allocator loop: one
/// 1 Hz tick derives per-direction rates from counter deltas, refreshes the
/// metrics snapshot the UI/REST read, and (when bandwidth management is on)
/// steps the video bitrate through the driver settings channel. The thread
/// lives for the process; the monitor/allocator self-gate on connections.
fn spawn_network_thread(
    state: SharedState,
    allocator: Arc<Mutex<crate::bandwidth::BandwidthAllocator>>,
) {
    thread::spawn(move || {
        let mut tick_at = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(250));
            if tick_at.elapsed() < Duration::from_secs(1) {
                continue;
            }
            tick_at = Instant::now();
            let now = Instant::now();
            let mut decision = None;
            {
                let mut s = match state.lock() {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                if !s.network_monitor {
                    continue;
                }
                let input = crate::net_monitor::TickInputs {
                    phone_connected: s.phone_connected,
                    video_kbps: s.driver_connected.then_some(s.preview_bitrate_kbps),
                    video_budget_kbps: (s.bandwidth_management && s.driver_connected && s.phone_connected)
                        .then_some(s.applied_bitrate_mbps.saturating_mul(1000)),
                    phone_fps: s.phone_connected.then_some(s.net_decoded_fps),
                    phone_stalls_total: s.net_stalls_seen.then_some(u64::from(s.net_stalls)),
                    phone_fresh: s.net_decoded_fps > 0.0,
                    phone_audio: s.phone_audio,
                    camera_bytes: crate::net::camera::RX_BYTES.load(std::sync::atomic::Ordering::Relaxed),
                    audio_counters: crate::audio::stats::snapshot(),
                    bandwidth_management: s.bandwidth_management,
                };
                s.net_monitor.tick(input, now);
                let metrics = s.net_monitor.snapshot(now);
                if s.bandwidth_management && s.driver_connected && s.phone_connected {
                    let mut alloc = match allocator.lock() {
                        Ok(a) => a,
                        Err(p) => p.into_inner(),
                    };
                    alloc.set_ceiling(s.user_bitrate_mbps);
                    match alloc.tick(&metrics, s.applied_bitrate_mbps, now) {
                        crate::bandwidth::Decision::Hold => {}
                        crate::bandwidth::Decision::SetVideo(mbps, reason) => {
                            decision = Some((mbps, reason.to_string()));
                        }
                    }
                }
                s.net_metrics = metrics;
            }
            if let Some((mbps, reason)) = decision {
                set_video_bitrate(&state, mbps, &reason);
            }
        }
    });
}

/// Applies one allocator decision through the driver's BRIDGE_CFG config
/// path (the same push the Stream tab's Apply uses) and records the intent
/// so the next tick's decisions build on the new baseline. Logged as an
/// inline notification, never a popup.
fn set_video_bitrate(state: &SharedState, mbps: i32, reason: &str) {
    let (width, height, fps, encoder) = {
        let mut s = match state.lock() {
            Ok(s) => s,
            Err(_) => return,
        };
        if s.applied_bitrate_mbps == mbps {
            return;
        }
        s.applied_bitrate_mbps = mbps;
        s.push_log(format!("bandwidth: video bitrate -> {mbps} Mbps ({reason})"));
        (s.applied_width, s.applied_height, s.applied_fps, s.encoder_name.clone())
    };
    let choice = EncoderChoice::from_name(&encoder);
    net::driver::send_config(width, height, fps, mbps, choice);
}

/// Monotonic microseconds since the first call. Listen sessions, device expiry
/// and keepalives only compare these against each other, so an arbitrary epoch
/// is correct and cheap.
fn now_monotonic_us() -> u64 {
    use std::sync::OnceLock;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_micros() as u64
}

impl AppCore {
    /// Builds the core and starts every background loop: driver heartbeat,
    /// phone telemetry, SHM drain (attaches when the driver mapping appears),
    /// camera pipeline, sidecar spawn, and preview decode. Returns the Arc
    /// that main, server, and the UI share.
    pub fn new() -> Arc<Self> {
        let state: SharedState = Arc::new(Mutex::new(AppState::default()));
        {
            let mut s = state.lock().expect("state lock");
            s.gestures = crate::gestures::GestureStore::load();
            s.input_presets = crate::gestures::PresetLibrary::load();
            let (calibration, note) = crate::controller_calibration::ControllerCalibration::load_with_report();
            match note {
                crate::controller_calibration::LoadNote::Loaded => {
                    s.push_log("controller calibration loaded from disk".into());
                }
                crate::controller_calibration::LoadNote::ResetToDefaults => {
                    s.push_log("controller calibration was corrupt and was reset to defaults (kept as .bad.json)".into());
                }
                crate::controller_calibration::LoadNote::Clamped => {
                    s.push_log("controller calibration offsets were out of range and were clamped (.clamped.bak.json kept)".into());
                }
                crate::controller_calibration::LoadNote::Defaults => {}
            }
            s.controller_calibration = calibration;
            s.push_log(format!("bridge build {}", bridge_core::driver_install::BUILD_COUNT));
            s.push_log(format!(
                "driver discovery: sending BRIDGE_HELLO on udp {DRIVER_DISCOVERY_PORT} (waits for BRIDGE_ACK protocol support)"
            ));
            s.push_log(format!("video stays direct: PC -> phone on udp {VIDEO_PORT}"));
            s.push_log(format!("camera receiver on udp {}", crate::net::CAMERA_PORT));
        }
        net::driver::spawn(state.clone());
        net::phone::spawn(state.clone());
        // The pad poller owns evdev/XInput scanning and the 0x14 keepalive. It
        // no-ops while the mode is hand tracking, so it is always running.
        crate::gamepad::runtime::spawn(state.clone());
        {
            let shm_state = state.clone();
            thread::spawn(move || {
                let mut svc: Option<bridge_core::shm::ShmService> = None;
                loop {
                    if svc.is_none() {
                        match bridge_core::shm::ShmService::open(
                            bridge_shm::protocol::DEFAULT_REGION_SIZE,
                        ) {
                            Ok(s) => {
                                svc = Some(s);
                                if let Ok(mut st) = shm_state.lock() {
                                    st.push_log("shm: attached to driver status region".into());
                                }
                            }
                            Err(_) => {
                                std::thread::sleep(std::time::Duration::from_secs(1));
                                continue;
                            }
                        }
                    }
                    if let Some(s) = svc.as_mut() {
                        let msgs = s.drain();
                        if !msgs.is_empty() {
                            crate::debug_log!(
                                &shm_state,
                                "[shm] drained {} msgs (write_seq={})",
                                msgs.len(),
                                s.last_write_seq
                            );
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            });
        }
        log_ffmpeg_version(&state);
        let (mediapipe_client, mediapipe_proc) = spawn_mediapipe_server(&state);
        // Shared with the camera detect loop so it can replace a sidecar that
        // died mid-session; the old handle is reaped before a new one lands.
        let mediapipe_proc = Arc::new(Mutex::new(mediapipe_proc));
        net::camera::spawn(
            state.clone(),
            mediapipe_client.clone(),
            mediapipe_proc.clone(),
        );
        // Settings v2 supervisor: owns the TCP control connection and folds
        // schema/state/broadcasts into the shared state.
        let settings_tx = net::settings_service::spawn(state.clone());
        // Audio: persistent settings load first, then both transport loops
        // start unconditionally — they self-gate on phone connection and the
        // user's switches, so a disabled feature costs one idle thread.
        let (audio_settings, audio_note) = crate::audio_settings::AudioSettings::load(&audio_settings_dir());
        {
            let mut s = state.lock().expect("state lock");
            s.audio_playback_enabled = audio_settings.playback_enabled;
            s.phone_mic_enabled = audio_settings.phone_mic_enabled;
            s.bandwidth_management = audio_settings.bandwidth_management;
            s.network_monitor = audio_settings.network_monitor;
            s.audio_bitrate_bps = audio_settings.quality().downlink_bitrate();
            s.audio_capture_endpoint = audio_settings.capture_endpoint.clone();
            let line = format!(
                "audio settings: playback {} / mic {} / quality {} / bandwidth {} / monitor {} / capture {}",
                on_off(s.audio_playback_enabled),
                on_off(s.phone_mic_enabled),
                audio_settings.quality().as_str(),
                on_off(s.bandwidth_management),
                on_off(s.network_monitor),
                if s.audio_capture_endpoint.is_empty() { "system default" } else { s.audio_capture_endpoint.as_str() },
            );
            s.push_log(line);
            if let Some(note) = audio_note {
                s.push_log(note);
            }
        }
        let audio_downlink = Arc::new(Mutex::new(Some(crate::audio::downlink::AudioDownlink::start(state.clone()))));
        let mic_uplink = Arc::new(Mutex::new(Some(crate::audio::uplink::MicUplink::start(state.clone()))));
        let allocator = Arc::new(Mutex::new(crate::bandwidth::BandwidthAllocator::new()));
        spawn_network_thread(state.clone(), allocator.clone());
        let setup_log_state = state.clone();
        let vbcable = Arc::new(crate::audio::vbcable_setup::SetupService::new(
            crate::audio::setup_platform::NEEDS_CABLE,
            &audio_settings_dir(),
            crate::audio::setup_platform::downloads_dir(),
            crate::audio::setup_platform::boot_time,
            Arc::new(move |line| {
                if let Ok(mut s) = setup_log_state.lock() {
                    s.push_log(line);
                }
            }),
        ));
        let device_monitor_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        spawn_device_monitor(state.clone(), vbcable.clone(), device_monitor_stop.clone());
        let core = Arc::new(Self {
            state,
            preview_frame: Arc::new(Mutex::new(None)),
            preview_decode: Arc::new(Mutex::new(None)),
            mediapipe_proc,
            mediapipe_client: Arc::new(Mutex::new(mediapipe_client)),
            settings_tx,
            audio_updates: Arc::new(Mutex::new(())),
            audio_downlink,
            mic_uplink,
            allocator,
            vbcable,
            device_monitor_stop,
        });
        core.start_preview_decode();
        core
    }
    /// Thread-safe log append for background workers that only hold &self.
    pub fn push_log(&self, line: String) {
        if let Ok(mut s) = self.state.lock() {
            s.push_log(line);
        }
    }
    /// The persisted audio settings (from live state), for REST and UI seeding.
    pub fn audio_settings(&self) -> crate::audio_settings::AudioSettings {
        self.state.lock().map(|s| crate::audio_settings::AudioSettings {
            version: crate::audio_settings::SCHEMA_VERSION,
            playback_enabled: s.audio_playback_enabled,
            phone_mic_enabled: s.phone_mic_enabled,
            quality: crate::audio::Quality::from_bitrate(s.audio_bitrate_bps).unwrap_or_default().as_str().to_string(),
            bandwidth_management: s.bandwidth_management,
            network_monitor: s.network_monitor,
            capture_endpoint: s.audio_capture_endpoint.clone(),
        }).unwrap_or_default()
    }
    /// Applies a partial audio settings change from the UI or REST: merges
    /// against the current values, persists first (a failed save must not
    /// half-apply), then updates live state and coordinates the phone.
    /// Returns the resulting settings or a user-readable error.
    pub fn update_audio_settings(&self, patch: crate::audio_settings::AudioPatch) -> Result<crate::audio_settings::AudioSettings, crate::audio_settings::UpdateError> {
        use crate::audio_settings::UpdateError;
        let _update = self.audio_updates.lock().map_err(|_| UpdateError::Save("audio settings state unavailable".into()))?;
        let mut settings = self.audio_settings();
        let mut send_mic = None;
        if let Some(v) = patch.playback_enabled { settings.playback_enabled = v; }
        if let Some(v) = patch.phone_mic_enabled {
            if v != settings.phone_mic_enabled { send_mic = Some(v); }
            settings.phone_mic_enabled = v;
        }
        if let Some(q) = patch.quality.as_deref() {
            let quality = crate::audio::Quality::parse(q)
                .ok_or_else(|| UpdateError::Invalid(format!("unknown audio quality \"{q}\" (expected auto, low, medium or high)")))?;
            settings.quality = quality.as_str().to_string();
        }
        if let Some(v) = patch.bandwidth_management { settings.bandwidth_management = v; }
        if let Some(v) = patch.network_monitor { settings.network_monitor = v; }
        if let Some(id) = patch.capture_endpoint {
            // Only a device the backend currently lists (or "" = system
            // default) can be chosen; keeping the current, now-missing
            // selection is allowed so unrelated changes still save.
            if !id.is_empty() && id != settings.capture_endpoint {
                let known = self.state.lock().map(|s| s.audio_outputs.iter().any(|d| d.id == id)).unwrap_or(false);
                if !known {
                    return Err(UpdateError::Invalid(format!("output device \"{id}\" is not available")));
                }
            }
            settings.capture_endpoint = id;
        }
        settings.version = crate::audio_settings::SCHEMA_VERSION;
        let dir = audio_settings_dir();
        settings.save(&dir).map_err(|e| UpdateError::Save(format!("saving audio settings failed: {e}")))?;
        if let Ok(mut s) = self.state.lock() {
            s.audio_playback_enabled = settings.playback_enabled;
            s.phone_mic_enabled = settings.phone_mic_enabled;
            s.bandwidth_management = settings.bandwidth_management;
            s.network_monitor = settings.network_monitor;
            s.audio_bitrate_bps = settings.quality().downlink_bitrate();
            s.audio_capture_endpoint = settings.capture_endpoint.clone();
            let line = format!(
                "audio settings: playback {} / mic {} / quality {} / bandwidth {} / monitor {} / capture {}",
                on_off(s.audio_playback_enabled),
                on_off(s.phone_mic_enabled),
                settings.quality.as_str(),
                on_off(s.bandwidth_management),
                on_off(s.network_monitor),
                if s.audio_capture_endpoint.is_empty() { "system default" } else { s.audio_capture_endpoint.as_str() },
            );
            s.push_log(line);
        }
        if let Some(enabled) = send_mic {
            crate::net::phone::send_mic_control(&self.state, enabled);
        }
        Ok(settings)
    }
    /// What the audio subsystem supports on this machine right now, from
    /// live enumeration: codecs, rates, channel layouts, quality presets,
    /// output devices (with the current selection and whether it is still
    /// present), the capture status and the microphone backend.
    pub fn audio_capabilities(&self) -> serde_json::Value {
        let s = match self.state.lock() {
            Ok(s) => s,
            Err(_) => return serde_json::json!({"error": "state unavailable"}),
        };
        let selected = s.audio_capture_endpoint.clone();
        let selected_present = selected.is_empty() || s.audio_outputs.iter().any(|d| d.id == selected);
        let qualities: Vec<serde_json::Value> = crate::audio::Quality::ALL
            .iter()
            .map(|q| serde_json::json!({"id": q.as_str(), "bitrate_bps": q.downlink_bitrate(), "wire_bps": q.downlink_wire_bps()}))
            .collect();
        serde_json::json!({
            "downlink": {
                "codecs": ["opus"],
                "sample_rate_hz": crate::audio::opus::SAMPLE_RATE,
                "channels": 2,
                "frame_ms": 20,
                "qualities": qualities,
                "outputs": s.audio_outputs,
                "outputs_error": s.audio_outputs_error,
                "selected_endpoint": selected,
                "selected_present": selected_present,
                "capture": s.audio_capture,
                "limitations": DOWNLINK_LIMITATIONS,
            },
            "uplink": {
                "codecs": ["opus"],
                "sample_rate_hz": crate::audio::opus::SAMPLE_RATE,
                "channels": 1,
                "frame_ms": 20,
                "bitrate_bps": 24_000,
                "backend": s.mic_backend,
                "virtual_mic_name": s.virtual_mic_name,
                "limitations": UPLINK_LIMITATIONS,
            },
        })
    }
    /// VB-CABLE setup progress for the UI and REST.
    pub fn vbcable_view(&self) -> crate::audio::vbcable_setup::SetupView {
        self.vbcable.view()
    }
    /// Device/capture/backend state for the hub's audio section, read in one
    /// lock so the pieces are consistent with each other.
    pub fn audio_ui(&self) -> AudioUiState {
        self.state.lock().map(|s| AudioUiState {
            capture_endpoint: s.audio_capture_endpoint.clone(),
            outputs: s.audio_outputs.clone(),
            outputs_error: s.audio_outputs_error.clone(),
            capture: s.audio_capture.clone(),
            mic_backend: s.mic_backend.clone(),
        }).unwrap_or_default()
    }
    /// Runs one explicit user action of the VB-CABLE tutorial. Every action
    /// is user-initiated; nothing here runs automatically.
    pub fn vbcable_action(&self, action: &str) -> Result<(), String> {
        use crate::audio::setup_platform as platform;
        let result = match action {
            #[cfg(target_os = "windows")]
            "download" => self.vbcable.start_download(Arc::new(platform::WinHttp), Arc::new(platform::Authenticode)),
            #[cfg(not(target_os = "windows"))]
            "download" => Err("VB-CABLE is only used on Windows".into()),
            "cancel" => {
                if self.vbcable.cancel_download() { Ok(()) } else { Err("no download is running".into()) }
            }
            "open_installer" => self.vbcable.open_installer(&platform::ExplorerShell),
            "open_folder" => self.vbcable.reveal_download(&platform::ExplorerShell),
            "open_website" => platform::open_url(crate::audio::vbcable_download::OFFICIAL_PAGE),
            "open_sound_settings" => open_sound_settings(),
            "install_finished" => {
                self.vbcable.install_finished();
                Ok(())
            }
            "restart_later" => {
                self.vbcable.restart_later();
                Ok(())
            }
            "start_over" => {
                self.vbcable.start_over();
                Ok(())
            }
            other => Err(format!("unknown action \"{other}\"")),
        };
        if let Err(e) = &result {
            self.push_log(format!("vb-cable setup: {action}: {e}"));
        }
        result
    }
    /// Pops the next pending popup alert for the UI.
    pub fn pop_alert(&self) -> Option<crate::alerts::AlertEvent> {
        self.state.lock().ok().and_then(|mut s| s.alerts.pop())
    }
    /// Submits a settings change from UI text. The text is parsed against the
    /// driver's schema for that setting (never against bridge-side defaults);
    /// parse failures land in the settings status line, not a panic. The
    /// command is fire-and-forget: the UI renders the authoritative outcome
    /// from the folded state.
    pub fn settings_set_text(&self, id: &str, text: &str) {
        self.settings_set_common(id, |rows, id| {
            rows.iter().find(|r| r.cap.id == id).map(|r| {
                crate::net::settings_service::parse_value_text(&r.cap, text)
            })
        });
    }

    /// Submits a settings change with a wire JSON value (REST path). The
    /// driver validates; a value that does not parse against the schema here
    /// is refused before touching the wire.
    pub fn settings_set_json(&self, id: &str, value: serde_json::Value) {
        self.settings_set_common(id, move |rows, id| {
            rows.iter().find(|r| r.cap.id == id).map(|r| {
                crate::net::settings_service::check_json_value(&r.cap, &value)
            })
        });
    }

    fn settings_set_common<F>(&self, id: &str, parse: F)
    where
        F: FnOnce(&[crate::app::SettingsRow], &str) -> Option<Result<serde_json::Value, String>>,
    {
        let parsed = {
            match self.state.lock() {
                Ok(s) => parse(&s.settings.rows, id),
                Err(_) => Some(Err("bridge state unavailable".into())),
            }
        };
        match parsed {
            None => {
                self.note_settings_rejection(id, format!("unknown setting '{id}' (schema not loaded?)"));
            }
            Some(Err(reason)) => {
                self.note_settings_rejection(id, reason);
            }
            Some(Ok(value)) => {
                if let Err(reason) = crate::net::settings_service::enqueue_ui_edit(
                    &self.state, &self.settings_tx, id, value,
                ) {
                    self.note_settings_rejection(id, reason);
                }
            }
        }
    }

    /// Records a successful informational settings event (exports, imports)
    /// into the settings status line.
    pub fn note_settings_info(&self, id: &str, text: String) {
        if let Ok(mut s) = self.state.lock() {
            s.settings.last_result = Some(crate::app::SettingsOpResult {
                id: id.to_string(),
                ok: true,
                text,
                at: std::time::Instant::now(),
            });
        }
    }

    fn note_settings_rejection(&self, id: &str, reason: String) {
        if let Ok(mut s) = self.state.lock() {
            s.settings.last_result = Some(crate::app::SettingsOpResult {
                id: id.to_string(),
                ok: false,
                text: reason.clone(),
                at: std::time::Instant::now(),
            });
            s.push_log(format!("[settings] {id}: {reason}"));
        }
    }

    /// Driver-authoritative reset to defaults. Fire-and-forget from the UI.
    pub fn settings_reset(&self) {
        let _ = self.settings_tx.send(crate::net::settings_service::SettingsCommand::ResetDefaults { reply: None });
    }

    /// Applies a driver-owned preset by name. Fire-and-forget from the UI.
    pub fn settings_preset(&self, name: &str) {
        let _ = self.settings_tx.send(crate::net::settings_service::SettingsCommand::SetPreset {
            name: name.to_string(),
            reply: None,
        });
    }

    /// Submits a settings change with a wire JSON value and waits for the
    /// authoritative ack. REST-only path: the HTTP thread can block.
    pub fn settings_set_json_blocking(
        &self,
        id: &str,
        value: serde_json::Value,
    ) -> Result<crate::net::settings_client::SetOutcome, String> {
        let parsed = match self.state.lock() {
            Ok(s) => s
                .settings
                .rows
                .iter()
                .find(|r| r.cap.id == id)
                .map(|r| crate::net::settings_service::check_json_value(&r.cap, &value)),
            Err(_) => Some(Err("bridge state unavailable".into())),
        };
        let value = match parsed {
            None => return Err(format!("unknown setting '{id}' (schema not loaded?)")),
            Some(Err(reason)) => return Err(reason),
            Some(Ok(v)) => v,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self
            .settings_tx
            .send(crate::net::settings_service::SettingsCommand::Set { id: id.to_string(), value, reply: Some(tx) });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| "settings supervisor did not answer (offline or busy)".to_string())?
            .map_err(|e| e.to_string())
    }

    /// Submits a settings change from a UI callback, without waiting for the
    /// ack. The callback runs on the UI thread, so it must never block; the
    /// authoritative value arrives later through the normal `changed` event
    /// and updates the row and the pad mode mirror on its own.
    pub fn settings_set_json_async(&self, id: &str, value: serde_json::Value) {
        let parsed = match self.state.lock() {
            Ok(s) => s
                .settings
                .rows
                .iter()
                .find(|r| r.cap.id == id)
                .map(|r| crate::net::settings_service::check_json_value(&r.cap, &value)),
            Err(_) => None,
        };
        // Unknown id or an invalid value: drop it rather than pushing a value
        // the driver's schema would reject. The REST plane reports the reason.
        let Some(Ok(value)) = parsed else { return };
        let _ = self.settings_tx.send(
            crate::net::settings_service::SettingsCommand::Set {
                id: id.to_string(),
                value,
                reply: None,
            },
        );
    }

    /// reset_defaults with a blocking ack for the REST plane.
    pub fn settings_reset_blocking(&self) -> Result<crate::net::settings_client::SetOutcome, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self
            .settings_tx
            .send(crate::net::settings_service::SettingsCommand::ResetDefaults { reply: Some(tx) });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| "settings supervisor did not answer".to_string())?
            .map_err(|e| e.to_string())
    }

    /// Applies a preset with a blocking ack for the REST plane.
    pub fn settings_preset_blocking(&self, name: &str) -> Result<crate::net::settings_client::SetOutcome, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self
            .settings_tx
            .send(crate::net::settings_service::SettingsCommand::SetPreset { name: name.to_string(), reply: Some(tx) });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| "settings supervisor did not answer".to_string())?
            .map_err(|e| e.to_string())
    }

    /// Exports the driver profile. Blocking: REST-only path.
    pub fn settings_export_profile(&self) -> Result<serde_json::Value, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self
            .settings_tx
            .send(crate::net::settings_service::SettingsCommand::ExportProfile { reply: Some(tx) });
        rx.recv_timeout(std::time::Duration::from_secs(8))
            .map_err(|_| "settings supervisor did not answer".to_string())?
            .map_err(|e| e.to_string())
    }

    /// Imports a profile document. Blocking: REST-only path.
    pub fn settings_import_profile(&self, profile: serde_json::Value) -> Result<(), String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self
            .settings_tx
            .send(crate::net::settings_service::SettingsCommand::ImportProfile { profile, reply: Some(tx) });
        rx.recv_timeout(std::time::Duration::from_secs(8))
            .map_err(|_| "settings supervisor did not answer".to_string())?
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Applies Stream-tab settings: pushes CARDBOARD_CAP + BRIDGE_CFG to the
    /// driver, records them for partial merges, and returns the echo for
    /// POST /settings. Called from the hub callback and the REST handler.
    pub fn apply_settings(
        &self,
        width: i32,
        height: i32,
        fps: i32,
        bitrate_mbps: i32,
        encoder: &str,
    ) -> AppliedSettings {
        let choice = EncoderChoice::from_name(encoder);
        net::driver::send_config(width, height, fps, bitrate_mbps, choice);
        if let Ok(mut s) = self.state.lock() {
            s.encoder_name = choice.as_str().to_string();
            s.record_applied_settings(width, height, fps, bitrate_mbps);
            // The push is intent, not evidence: the pill lights up when the
            // driver's BRIDGE_STATS frames show the encoder actually running.
            s.mark_encoder_config_pushed();
            s.push_log(format!(
                "config applied: {width}x{height} @{fps}fps {bitrate_mbps}mbps encoder={}",
                choice.as_str()
            ));
        }
        AppliedSettings {
            width,
            height,
            fps,
            bitrate_mbps,
            encoder: choice.as_str().to_string(),
        }
    }
    /// Toggles the MediaPipe detect path in the camera thread. The phone's
    /// hand-presence hints keep flowing regardless.
    pub fn set_hand_enabled(&self, enabled: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.hand_enabled = enabled;
            s.push_log(format!(
                "hand tracking {}",
                if enabled { "enabled" } else { "disabled" }
            ));
        }
    }
    /// Toggles painting the skeleton onto the camera preview. Detection still
    /// runs and counts hands when off: only the drawing stops.
    pub fn set_hand_overlay(&self, enabled: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.hand_overlay = enabled;
        }
    }
    /// Retunes detection/presence/tracking thresholds (1-100) and the palm
    /// re-scan interval (0-120 frames) from the Hand Tracking tab: stores
    /// them, then pushes to the live sidecar without a restart. The interval
    /// decides how often the expensive palm detector runs to find or drop a
    /// second hand (0 = every frame). When the sidecar is down the values
    /// wait for the next bridge start.
    pub fn apply_hand_model(&self, det: i32, pres: i32, track: i32, palm_every: i32) {
        let (d, p, t, mh) = {
            let mut s = self.state.lock().expect("state lock");
            s.hand_min_detection = det.clamp(1, 100);
            s.hand_min_presence = pres.clamp(1, 100);
            s.hand_min_tracking = track.clamp(1, 100);
            s.hand_palm_every = palm_every.clamp(1, 4);
            let (di, pi, ti, pe) = (s.hand_min_detection, s.hand_min_presence, s.hand_min_tracking, s.hand_palm_every);
            s.push_log(format!(
                "hand model: detection {di}%, presence {pi}%, tracking {ti}%, palm scan every {pe} frame(s)"
            ));
            (
                di as f32 / 100.0,
                pi as f32 / 100.0,
                ti as f32 / 100.0,
                pe as f32,
            )
        };
        let live = self
            .mediapipe_client
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .map(|cli| cli.set_config(d, p, t, mh))
            .unwrap_or(false);
        self.push_log(if live {
            "hand model updated live".into()
        } else {
            "sidecar not running — model applies on next bridge start".into()
        });
    }
    // ---- Controls-tab gesture store --------------------------------------
    // Bridge-side persistence only: no protocol carries gesture bindings or
    // the input mode to the driver.

    /// Row summary for the bindings list (`"unbound"` sentinel included).
    pub fn gesture_summary(&self, hand: i32, target: i32) -> String {
        self.state
            .lock()
            .map(|s| s.gestures.summary(hand, target))
            .unwrap_or_else(|_| "unbound".into())
    }

    /// Whether a row has any live clause (main or alternate).
    pub fn gesture_bound(&self, hand: i32, target: i32) -> bool {
        self.state.lock().map(|s| s.gestures.is_bound(hand, target)).unwrap_or(false)
    }

    /// Reads one binding as (kinds, threshes) arrays for the `sel-*` props.
    pub fn gesture_binding(&self, hand: i32, target: i32) -> ([i32; 5], [i32; 5]) {
        self.state
            .lock()
            .map(|s| s.gestures.binding_kinds(hand, target))
            .unwrap_or(([-1; 5], [70; 5]))
    }

    /// Writes the edited binding (called by `set-gesture-target`).
    fn input_change(&self,change:impl FnOnce(&mut crate::gestures::GestureStore)) {
        if let Ok(mut s)=self.state.lock() {
            let before=s.gestures.clone();let mut next=before.clone();change(&mut next);
            if next!=before {
                next.preset="custom".into();
                if let Err(e)=next.save() {s.input_error=e.to_string();return;}
                s.input_undo.push(before);if s.input_undo.len()>32 {s.input_undo.remove(0);}
                s.gestures=next;s.input_error.clear();
            }
        }
    }
    pub fn gesture_set(&self,hand:i32,target:i32,kinds:[i32;5],threshes:[i32;5]) {
        self.input_change(|s| {s.set_binding(hand,target,kinds,threshes);if s.mirror {s.mirror_from(hand.clamp(0,1) as usize);}});
    }
    pub fn gesture_set_mirror(&self,on:bool) {self.input_change(|s|s.set_mirror(on));}
    pub fn gesture_reset(&self) {self.input_change(|s|s.reset_defaults());}
    pub fn input_undo(&self) {
        if let Ok(mut s)=self.state.lock() {if let Some(old)=s.input_undo.last() {
            if let Err(e)=old.save() {s.input_error=e.to_string();return;}
            s.gestures=s.input_undo.pop().expect("undo entry exists");s.input_error.clear();
        }}
    }
    pub fn input_caps(&self,capacitive:bool,full:bool) {
        self.input_change(|s| {s.capacitive=capacitive;s.full=full;});
    }

    /// Applies a built-in or user-saved preset by name. Restart/live parity:
    /// both paths produce the same store (`builtin_preset` for built-ins, the
    /// persisted library for customs). Pushes undo and autosaves.
    pub fn input_preset_apply(&self,name:&str)->Result<(),String> {
        if let Ok(mut s)=self.state.lock() {
            let store=crate::gestures::builtin_preset(name)
                .map(Ok)
                .unwrap_or_else(|| s.input_presets.get(name).ok_or_else(|| "unknown preset".to_string()))?;
            // Persist before publishing the new profile. A disk failure must
            // neither report "applied" nor replace the working in-memory one.
            if let Err(e)=store.save() {
                s.input_error=e.to_string(); return Err(s.input_error.clone());
            }
            let before=s.gestures.clone();
            if store!=before {
                s.input_undo.push(before);if s.input_undo.len()>32 {s.input_undo.remove(0);}
                s.gestures=store;
            }
            s.input_profile_revision+=1;
            s.input_error.clear();
            return Ok(());
        }
        Err("state lock".into())
    }

    /// Dropdown content: (name, is_builtin) plus the currently applied preset
    /// name. Built from the in-memory library — no disk IO on the UI tick.
    pub fn input_presets_ui(&self)->(Vec<(String,bool)>,String) {
        let s=self.state.lock().unwrap();
        let mut names:Vec<(String,bool)>=crate::gestures::BUILTIN_PRESETS.iter().map(|n|((*n).to_string(),true)).collect();
        names.extend(s.input_presets.presets.iter().map(|p|(p.name.clone(),false)));
        (names,s.gestures.preset.clone())
    }

    /// Saves the current store as a named custom preset and makes it current.
    pub fn input_preset_save_as(&self,name:&str)->Result<(),String> {
        let name=crate::gestures::valid_preset_name(name)?;
        if let Ok(mut s)=self.state.lock() {
            let mut store=s.gestures.clone();store.preset=name;
            let mut library=s.input_presets.clone();
            library.upsert(store.clone())?;
            library.save_to(&bridge_core::paths::input_presets_path()).map_err(|e|e.to_string())?;
            s.input_presets=library;
            if let Err(e)=store.save() {
                s.input_error=format!("preset saved, but activation could not be persisted: {e}");
                return Err(s.input_error.clone());
            }
            s.gestures=store;s.input_error.clear();
            return Ok(());
        }
        Err("state lock".into())
    }

    /// Deletes a custom preset. If it was the current one the store is marked
    /// `custom` (its content stays applied until something else is applied).
    pub fn input_preset_delete(&self,name:&str)->Result<bool,String> {
        if let Ok(mut s)=self.state.lock() {
            let mut library=s.input_presets.clone();
            let removed=library.remove(name)?;
            library.save_to(&bridge_core::paths::input_presets_path()).map_err(|e|e.to_string())?;
            s.input_presets=library;
            if removed && s.gestures.preset==name {
                let mut store=s.gestures.clone();store.preset="custom".into();
                if let Err(e)=store.save() {
                    s.input_error=format!("preset deleted, but applied draft could not be persisted: {e}");
                    return Err(s.input_error.clone());
                }
                s.gestures=store;s.input_error.clear();
            }
            return Ok(removed);
        }
        Err("state lock".into())
    }

    /// Export/import share one transfer file under the temp dir, mirroring the
    /// settings profile Import/Export buttons (no file dialog in the hub UI).
    pub fn input_preset_export(&self)->Result<(usize,String),String> {
        let path=input_presets_transfer_path();
        if let Ok(s)=self.state.lock() {
            let n=s.input_presets.export_to(Some(&s.gestures),&path).map_err(|e|e.to_string())?;
            return Ok((n,path.display().to_string()));
        }
        Err("state lock".into())
    }

    pub fn input_preset_import(&self)->Result<(usize,usize),String> {
        let path=input_presets_transfer_path();
        if let Ok(mut s)=self.state.lock() {
            let mut library=s.input_presets.clone();
            let (imported,skipped)=library.import_from(&path)?;
            library.save_to(&bridge_core::paths::input_presets_path()).map_err(|e|e.to_string())?;
            s.input_presets=library;
            return Ok((imported,skipped));
        }
        Err("state lock".into())
    }
    pub fn input_set_joystick(&self, clutch:i32, radius:i32, deadzone:i32, smoothing:i32, hold:i32) {
        if smoothing<0 || hold<0 {
            if let Ok(mut s)=self.state.lock() {s.input_error="invalid joystick timing".into();}
            return;
        }
        let config = crate::gestures::JoystickConfig {
            clutch, radius_pct:radius, deadzone_pct:deadzone,
            smoothing_ms:smoothing.max(0) as u32, hold_ms:hold.max(0) as u32,
        };
        if let Err(e) = config.validate() {
            if let Ok(mut s)=self.state.lock() {s.input_error=e;}
            return;
        }
        self.input_change(|s|s.joystick=config);
    }
    pub fn input_options(&self,hand:i32,target:i32)->crate::gestures::Binding {
        self.state.lock().map(|s|s.gestures.bindings[hand.clamp(0,1) as usize][target.clamp(0,24) as usize]).unwrap_or_default()
    }
    pub fn input_set_options(&self,hand:i32,target:i32,source:i32,hysteresis:i32,debounce:i32,deadzone:i32,gain:i32,edge:bool) {
        self.input_change(|s| {let h=hand.clamp(0,1) as usize;let t=target.clamp(0,24) as usize;
            let b=&mut s.bindings[h][t]; b.source=source.clamp(-1,11);b.hysteresis=hysteresis.clamp(0,50);
            b.debounce_ms=debounce.clamp(0,500) as u32;b.deadzone=deadzone.clamp(0,95);b.gain=gain.clamp(-200,200);b.edge=edge;
            if s.mirror {s.mirror_from(h);}});
    }
    /// Snapshot of the controller mount calibration for the UI.
    pub fn controller_calibration_ui(&self) -> crate::controller_calibration::ControllerCalibration {
        self.state.lock().map(|s| s.controller_calibration.clone()).unwrap_or_default()
    }

    pub fn input_ui(&self)->(crate::gestures::GestureStore,Vec<f32>,String,bool,bool) {
        let s=self.state.lock().unwrap();let live=s.input_seen.is_some_and(|t|t.elapsed().as_millis()<350);
        (s.gestures.clone(),if live {s.input_live.iter().flatten().copied().collect()}else{vec![0.;50]},s.input_error.clone(),live,!s.input_undo.is_empty())
    }
    // ---- Controller Mode: gamepad pipeline -------------------------------

    /// Persists the pad binding set and keeps the engine in sync. Every editor
    /// callback goes through here, so the file is written once per change.
    fn pad_commit(&self, next: crate::gamepad::bindings::PadBindingSet) -> Result<(), String> {
        next.save_to(&bridge_core::paths::gamepad_bindings_path())?;
        if let Ok(mut s) = self.state.lock() {
            s.pad_engine.set_bindings(next);
        }
        Ok(())
    }

    fn pad_change(
        &self,
        change: impl FnOnce(&mut crate::gamepad::bindings::PadBindingSet),
    ) -> Result<(), String> {
        let mut next = self
            .state
            .lock()
            .map_err(|e| e.to_string())?
            .pad_engine
            .bindings()
            .clone();
        change(&mut next);
        self.pad_commit(next)
    }

    /// Binds a detected input to one target. Applied to the shared row set and,
    /// when a device is active, to that device's override so picking a different
    /// controller later does not inherit this choice.
    pub fn pad_bind(
        &self,
        target: i32,
        input: crate::gamepad::schema::PadInput,
        mode: crate::gamepad::bindings::PadMode,
        deadzone: i32,
        threshold: i32,
        hysteresis: i32,
        invert: bool,
        gain: i32,
        curve: crate::gamepad::bindings::PadCurve,
        per_device: bool,
    ) -> Result<(), String> {
        let target = target.clamp(0, 24) as usize;
        self.pad_change(|set| {
            let mut row = set.row(target);
            row.input = input;
            row.mode = mode;
            row.deadzone = deadzone.clamp(0, 95) as u8;
            row.threshold = threshold.clamp(1, 95) as u8;
            row.hysteresis = hysteresis.clamp(0, 50) as u8;
            row.invert = invert;
            row.gain = gain.clamp(-200, 200) as i16;
            row.curve = curve;
            if per_device {
                set.set_device_row(&set.active_device.clone(), target, row);
            } else {
                set.set_row(target, row);
            }
        })
    }

    /// Clears one row (both halves: shared and the active device's override).
    pub fn pad_unbind(&self, target: i32) -> Result<(), String> {
        let target = target.clamp(0, 24) as usize;
        self.pad_change(|set| {
            set.set_row(target, crate::gamepad::bindings::PadBinding::unbound());
            let key = set.active_device.clone();
            set.clear_device_row(&key, target);
        })
    }

    /// Restores the stock mapping for one row, or for every row when
    /// `target` is negative.
    pub fn pad_reset(&self, target: i32) -> Result<(), String> {
        self.pad_change(|set| {
            if target < 0 {
                set.reset_to_defaults();
            } else {
                set.reset_row(target.clamp(0, 24) as usize);
            }
        })
    }

    /// The user picked a device in the Device list.
    pub fn pad_select_device(&self, list_key: String) -> bool {
        // The choice is remembered in the bindings file (`active_device`), not
        // in the driver settings: it belongs with the mapping it affects.
        let Ok(mut s) = self.state.lock() else {
            return false;
        };
        if !s.pad_engine.registry_mut().select(&list_key) {
            return false;
        }
        let preferred = s
            .pad_engine
            .registry()
            .active()
            .map(|e| e.key())
            .unwrap_or_default();
        s.pad_engine.registry_mut().set_preferred(preferred.clone());
        let mut next = s.pad_engine.bindings().clone();
        next.active_device = preferred;
        match next.save_to(&bridge_core::paths::gamepad_bindings_path()) {
            Ok(()) => {
                s.pad_engine.set_bindings(next);
                true
            }
            Err(e) => {
                s.push_log(format!("gamepad bindings save failed: {e}"));
                false
            }
        }
    }

    /// Which hand(s) the pad drives. `0` left, `1` right, `2` both.
    pub fn pad_set_hand(&self, hand: i32) {
        if let Ok(mut s) = self.state.lock() {
            let hand = match hand {
                0 => crate::gamepad::map::PadHand::Left,
                2 => crate::gamepad::map::PadHand::Both,
                _ => crate::gamepad::map::PadHand::Right,
            };
            s.pad_engine.set_hand(hand);
        }
    }

    /// Starts a Listen-for-input session for one target.
    pub fn pad_listen_start(&self, target: i32, block_already_bound: bool) {
        if let Ok(mut s) = self.state.lock() {
            let target = target.clamp(0, 24) as usize;
            let baseline = s.pad_engine.view().active_state.unwrap_or_else(|| {
                crate::gamepad::schema::PadState::neutral(
                    crate::gamepad::schema::PadSource::Pc,
                    0,
                    0,
                )
            });
            s.pad_listen = Some(crate::gamepad::listen::ListenSession::start(
                target,
                &baseline,
                now_monotonic_us(),
                block_already_bound,
            ));
            s.pad_listen_status = Some(crate::gamepad::listen::ListenStatus::Waiting);
            s.pad_listen_target = target;
        }
    }

    pub fn pad_listen_cancel(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.pad_listen = None;
            s.pad_listen_status = None;
        }
    }

    /// Accepts the candidate a finished listen session reported.
    pub fn pad_listen_accept(&self) -> Result<(), String> {
        let (target, input) = {
            let mut s = self.state.lock().map_err(|e| e.to_string())?;
            let Some(mut session) = s.pad_listen.take() else {
                return Ok(());
            };
            let status = session.accept();
            s.pad_listen_status = Some(status.clone());
            match status {
                crate::gamepad::listen::ListenStatus::Assigned { input, target } => (target, input),
                _ => {
                    // Not a candidate, so the session is still live: put it back
                    // and let the next sample decide.
                    s.pad_listen = Some(session);
                    return Ok(());
                }
            }
        };
        let existing = self
            .state
            .lock()
            .map_err(|e| e.to_string())?
            .pad_engine
            .bindings()
            .row(target);
        let mode = existing.mode;
        self.pad_bind(
            target as i32,
            input,
            mode,
            existing.deadzone as i32,
            existing.threshold as i32,
            existing.hysteresis as i32,
            existing.invert,
            existing.gain as i32,
            existing.curve,
            false,
        )
    }

    /// Target indices that share an input, for the conflict warning.
    pub fn pad_conflicts(&self) -> Vec<usize> {
        self.state
            .lock()
            .map(|s| {
                let mut targets: Vec<usize> = s
                    .pad_engine
                    .bindings()
                    .conflicts()
                    .into_iter()
                    .flat_map(|c| c.targets)
                    .collect();
                targets.sort_unstable();
                targets.dedup();
                targets
            })
            .unwrap_or_default()
    }

    /// Everything the Controller Mode page renders, plus the two scalars the
    /// page reads directly (mode and hand).
    ///
    /// Runs the "listen for input" session forward on the current sample before
    /// building the view, so a finished listen state is visible in the same
    /// frame the input arrived in rather than one poll later.
    #[allow(clippy::type_complexity)]
    pub fn pad_page_ui(&self) -> (i32, crate::gamepad::ui_model::GamepadPageUi, i32, bool) {
        let now = now_monotonic_us();
        let mut s = match self.state.lock() {
            Ok(s) => s,
            Err(_) => {
                let page = crate::gamepad::ui_model::page_ui(
                    &Default::default(),
                    &crate::gamepad::bindings::default_rows(),
                    crate::gamepad::device::PadFamily::Xbox,
                    crate::gamepad::device::PadCaps::default(),
                    0,
                    1,
                    None,
                    0,
                    None,
                );
                return (0, page, 1, false);
            }
        };
        let mode = if s.gamepad_mode { 1 } else { 0 };
        let hand = match s.pad_engine.hand() {
            crate::gamepad::map::PadHand::Left => 0,
            crate::gamepad::map::PadHand::Right => 1,
            crate::gamepad::map::PadHand::Both => 2,
        };
        // Advance the listen session on the freshest sample. The session is
        // moved out for the update because it needs the binding table at the
        // same time, and both live behind the same guard.
        if let Some(mut session) = s.pad_listen.take() {
            let sample = s
                .pad_engine
                .view()
                .active_state
                .or_else(|| s.pad_engine.registry().active().and_then(|e| e.last_state))
                .unwrap_or_else(|| {
                    crate::gamepad::schema::PadState::neutral(
                        crate::gamepad::schema::PadSource::Pc,
                        0,
                        now,
                    )
                });
            let bindings = s.pad_engine.bindings().clone();
            let status = session.update(&sample, now, |input| {
                bindings.rows.iter().position(|r| r.input == input)
            });
            s.pad_listen_status = Some(status);
            if !session.is_finished() {
                s.pad_listen = Some(session);
            }
        }
        // The view the pad thread published, not the live engine view: the
        // engine's one-shot fields are already resolved there.
        let view = s.pad_view.clone();
        let active_caps = s
            .pad_engine
            .registry()
            .active()
            .map(|e| e.caps)
            .unwrap_or_default();
        let family = s
            .pad_engine
            .registry()
            .active()
            .map(|e| e.identity.family)
            .unwrap_or(crate::gamepad::device::PadFamily::Xbox);
        let rows = s.pad_engine.bindings().rows_for(&s.pad_engine.registry().preferred().to_string());
        let listening = s.pad_listen_target;
        let (listen_active, listen_state) = match (&s.pad_listen, &s.pad_listen_status) {
            (Some(_), Some(status)) => (true, crate::gamepad::listen_state_code(status)),
            _ => (false, 0),
        };
        let mut page = crate::gamepad::ui_model::page_ui(
            &view,
            &rows,
            family,
            active_caps,
            mode,
            hand,
            if listen_active { Some(listening as i32) } else { None },
            listen_state,
            None,
        );
        if !s.pad_cleared_rows.is_empty() {
            page.cleared_rows = s.pad_cleared_rows.iter().map(|r| *r as i32).collect();
            s.pad_cleared_rows.clear();
        }
        // One-shot notices are consumed here, so they show for exactly one push.
        page.notice = s.pad_notice_pending;
        s.pad_notice_pending = false;
        // `editing_target` is owned by the page (it is what the user clicked),
        // so the poller leaves it alone; pushing -1 every 50 ms would close the
        // inline controls as fast as they open.
        (mode, page, hand, listen_active)
    }

    /// The current binding row for one target, for pure UI reads that cannot
    /// mutate anything (mirrors of `pad_row_ui` that tolerate a missing row).
    pub fn pad_row_for(&self, target: i32) -> Option<crate::gamepad::ui_model::PadRowUi> {
        self.pad_row_ui(target)
    }

    /// The binding on one row, for edits that reshape it. Returns `None` when
    /// the state lock is poisoned.
    pub fn pad_binding(&self, target: i32) -> Option<crate::gamepad::bindings::PadBinding> {
        let s = self.state.lock().ok()?;
        let target = target.clamp(0, 24) as usize;
        Some(s.pad_engine.bindings().row(target))
    }

    /// One row's live state for the editor: label, value, bound target, and the
    /// value after the binding pipeline (what the driver will receive).
    pub fn pad_row_ui(&self, target: i32) -> Option<crate::gamepad::ui_model::PadRowUi> {
        let s = self.state.lock().ok()?;
        let target = target.clamp(0, 24) as usize;
        let set = s.pad_engine.bindings();
        let row = set.row(target);
        let state = s.pad_engine.view().active_state;
        let raw = state.and_then(|st| crate::gamepad::bindings::source_magnitude(
            &row,
            &st.axes,
            st.buttons,
        ));
        Some(crate::gamepad::ui_model::PadRowUi::new(target, row, raw))
    }

    // ---- end Controller Mode ---------------------------------------------

    pub fn gesture_persist(&self,mirror:bool)->Result<(),String> {
        self.gesture_set_mirror(mirror);
        self.state.lock().map_err(|e|e.to_string())?.gestures.save().map_err(|e|e.to_string())
    }

    /// Commits a mutation of the controller mount calibration: validate,
    /// persist atomically, then publish in-memory. On failure nothing is
    /// half-applied: the in-memory copy only moves after a successful save.
    pub fn update_controller_calibration<F>(&self, mutate: F) -> Result<crate::controller_calibration::ControllerCalibration, String>
    where
        F: FnOnce(&mut crate::controller_calibration::ControllerCalibration) -> Result<(), String>,
    {
        let mut s = self.state.lock().map_err(|e| e.to_string())?;
        let mut next = s.controller_calibration.clone();
        mutate(&mut next)?;
        next.save()?;
        s.controller_calibration = next.clone();
        Ok(next)
    }


    /// Refreshes whether the compiled driver DLL exists at the expected path.
    /// Polled by the wizard watcher and hub slow loop for the install pill.
    pub fn refresh_driver_present(&self) -> bool {
        let present = std::path::Path::new(&driver_target_dll()).exists();
        if let Ok(mut s) = self.state.lock() {
            s.driver_present = present;
        }
        present
    }
    /// Installs the driver on a worker thread with progress reports: refuses
    /// while SteamVR runs (locked DLLs), then copies DLL + resources + FFmpeg
    /// runtime into the SteamVR slot. Re-entrant calls while busy are ignored.
    pub fn install_driver(&self) {
        {
            let Ok(mut s) = self.state.lock() else {
                return;
            };
            if s.install_busy {
                return;
            }
            let running = steamvr_running_now();
            if !running.is_empty() {
                s.steamvr_running = true;
                s.install_note = format!(
                    "SteamVR is running ({}) — close it first (status window → menu → Quit SteamVR), then install again",
                    running.join(", ")
                );
                let note = s.install_note.clone();
                s.push_log(format!("driver install blocked: {note}"));
                return;
            }
            s.steamvr_running = false;
            s.install_busy = true;
            s.install_progress = 0.0;
            s.install_note = "installing…".into();
            s.push_log("installing SteamVR driver…".into());
        }
        let state = self.state.clone();
        thread::spawn(move || {
            let report = |progress: f32, stage: &str| {
                if let Ok(mut s) = state.lock() {
                    s.install_progress = progress.clamp(0.0, 1.0);
                    s.install_note = stage.into();
                }
            };
            let result = install_driver_files(&report);
            if let Ok(mut s) = state.lock() {
                s.install_busy = false;
                s.install_note = match &result {
                    Ok(out) => {
                        s.install_progress = 1.0;
                        format!("done — {out}")
                    }
                    Err(e) => format!("failed — {e}"),
                };
                s.driver_present = std::path::Path::new(&driver_target_dll()).exists();
                let note = s.install_note.clone();
                s.push_log(format!("driver install: {note}"));
            }
        });
    }
    /// Clears a stale "SteamVR running" banner after the user quits it.
    /// Called from the wizard's dismiss button.
    pub fn clear_steamvr_running(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.steamvr_running = false;
        }
    }
    /// Launches SteamVR via `steam -applaunch 250820` on a worker thread.
    /// Reports "already running" immediately instead of double-launching, and
    /// tells the user where Steam lives when it cannot be found.
    pub fn start_steamvr(&self) {
        let running = steamvr_running_now();
        if !running.is_empty() {
            if let Ok(mut s) = self.state.lock() {
                s.steamvr_running = true;
                s.steamvr_note = format!(
                    "SteamVR is already running ({}) — close it first (status window → menu → Quit SteamVR), then open again",
                    running.join(", ")
                );
                let note = s.steamvr_note.clone();
                s.push_log(format!("open SteamVR blocked: {note}"));
            }
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.steamvr_running = false;
        }
        let state = self.state.clone();
        thread::spawn(move || {
            let launched = match steam_launch_command() {
                Some((launcher, args)) => match Command::new(&launcher).args(&args).spawn() {
                    Ok(mut child) => {
                        // Own the child until it exits so the kernel reaps it;
                        // dropping Child alone leaves a zombie vrmonitor.
                        thread::spawn(move || {
                            let _ = child.wait();
                        });
                        format!("opening SteamVR via {launcher}")
                    }
                    Err(e) => format!("failed to start SteamVR via {launcher}: {e}"),
                },
                None => {
                    if cfg!(windows) {
                        "Steam not found (HKCU SteamPath / Program Files) — open Steam and start SteamVR from Library → Tools".into()
                    } else {
                        "vrmonitor.sh not found — install SteamVR or run scripts/install-steamvr-linux.sh".into()
                    }
                }
            };
            if let Ok(mut s) = state.lock() {
                s.steamvr_note = launched.clone();
                s.push_log(launched.clone());
            }
            // Readiness poll: a protocol launch returns before SteamVR is
            // actually up (Steam starts, loads the runtime, spawns vrserver).
            // Report the real outcome instead of leaving the user guessing.
            if launched.starts_with("opening SteamVR") {
                const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
                let deadline = std::time::Instant::now() + READY_TIMEOUT;
                loop {
                    if !steamvr_running_now().is_empty() {
                        if let Ok(mut s) = state.lock() {
                            s.steamvr_running = true;
                            s.steamvr_note = "SteamVR is running".into();
                            s.push_log("SteamVR is up (readiness confirmed)".into());
                        }
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        if let Ok(mut s) = state.lock() {
                            s.steamvr_note =
                                "SteamVR has not started yet (60s) — check the Steam window for prompts, or start it from Library → Tools".into();
                            let note = s.steamvr_note.clone();
                            s.push_log(note);
                        }
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        });
    }
    /// Stops the sidecar child (if this bridge spawned it) and the preview
    /// ffmpeg child at event-loop exit. Net threads are daemon-style and end
    /// with the process.
    pub fn shutdown(&self) {
        // Audio loops own OS resources (capture devices, the virtual
        // microphone source) that must be released before exit; Drop would
        // also handle them, but explicit shutdown keeps the order
        // deterministic relative to the sidecar reaping below.
        self.device_monitor_stop.store(true, std::sync::atomic::Ordering::Release);
        self.vbcable.shutdown();
        if let Ok(mut slot) = self.audio_downlink.lock() {
            if let Some(mut down) = slot.take() {
                down.stop();
            }
        }
        if let Ok(mut slot) = self.mic_uplink.lock() {
            if let Some(mut up) = slot.take() {
                up.stop();
            }
        }
        if let Ok(mut proc) = self.mediapipe_proc.lock() {
            if let Some(mut child) = proc.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        // The preview decoder is a long-lived ffmpeg holding UDP 42069;
        // leaking it past bridge exit keeps the port busy (next bridge start
        // logs "port held by PID") and leaves an orphan process on Windows
        // where there is no parent-reaping.
        if let Ok(mut decode) = self.preview_decode.lock() {
            if let Some(mut handle) = decode.take() {
                let _ = handle.child.kill();
                let _ = handle.child.wait();
            }
        }
        self.push_log("bridge shutting down".into());
    }
    /// Swaps the latest decoded preview frame out for the hub poller,
    /// converting it to a Slint image. None when no frame arrived yet.
    pub fn take_preview_frame(&self) -> Option<slint::Image> {
        let (w, h, rgba) = self.preview_frame.lock().expect("preview frame lock").take()?;
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
        Some(slint::Image::from_rgba8(buffer))
    }
    /// Swaps the latest camera frame out for the hub poller after a liveness
    /// check: returns None (and clears the pill) when the camera went quiet.
    pub fn take_camera_frame(&self) -> Option<slint::Image> {
        let mut state = self.state.lock().expect("state lock");
        state.check_camera_liveness();
        if !state.camera_connected {
            return None;
        }
        let (w, h, rgba) = state.camera_frame.take()?;
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
        Some(slint::Image::from_rgba8(buffer))
    }
    /// Starts the localhost preview pipeline: binds UDP 42069 (the driver's
    /// Annex-B copy), pipes datagrams into ffmpeg stdin, and publishes each
    /// decoded PREVIEW_W x PREVIEW_H RGBA frame to the slot the hub polls.
    /// Restarts automatically when ffmpeg exits; a held port logs its PID.
    /// Called once from new(); the pump threads never touch bridge memory
    /// beyond the single latest-frame slot.
    fn start_preview_decode(self: &Arc<Self>) {
        {
            let mut decode = self.preview_decode.lock().expect("preview decode lock");
            if let Some(handle) = decode.as_mut() {
                match handle.child.try_wait() {
                    Ok(None) => {
                        self.push_log("embedded preview already running".into());
                        return;
                    }
                    _ => {
                        let _ = handle.child.kill();
                        *decode = None;
                    }
                }
            }
        }
        let frame_slot = self.preview_frame.clone();
        let socket = {
            let mut bound = None;
            for attempt in 0..6 {
                match UdpSocket::bind("127.0.0.1:42069") {
                    Ok(s) => {
                        bound = Some(s);
                        break;
                    }
                    Err(e) => {
                        if attempt == 5 {
                            let holder = crate::net::mediapipe::listen_pid(VIDEO_PORT)
                                .map(|pid| format!(" (held by PID {pid})"))
                                .unwrap_or_default();
                            self.push_log(format!(
                                "preview bind failed (port 42069): {e}{holder} — free the port and restart"
                            ));
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                }
            }
            bound.expect("preview socket bound above")
        };
        socket.set_nonblocking(true).ok();
        // The driver bursts a whole frame (~30+ datagrams, up to several
        // hundred KB on IDRs) within a millisecond; OS-default receive buffers
        // overflow, the kernel silently drops mid-frame datagrams and ffmpeg
        // decodes with concealment stripes. Size the buffer for the burst.
        match crate::net::set_recv_buffer_size(&socket, 4 << 20) {
            Some(actual) => self.push_log(format!("preview recv buffer set to {actual} bytes")),
            None => self.push_log("preview recv buffer bump unsupported (using OS default)".into()),
        }
        let vf = format!("scale={PREVIEW_W}:{PREVIEW_H}");
        let mut child = match Command::new("ffmpeg")
            .args([
                "-f", "h264",
                "-probesize", "32768",
                "-analyzeduration", "0",
                "-i", "pipe:0",
                "-vf",
            ])
            .arg(&vf)
            .args([
                "-f", "rawvideo",
                "-pix_fmt", "rgba",
                "-v", "0",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                self.push_log(format!("ffmpeg not available for preview: {e}"));
                return;
            }
        };
        let mut stdin = child.stdin.take().expect("ffmpeg stdin");
        let mut stdout = child.stdout.take().expect("ffmpeg stdout");
        let frame_w: u32 = PREVIEW_W;
        let frame_h: u32 = PREVIEW_H;
        let frame_bytes = (frame_w * frame_h * 4) as usize;
        thread::spawn(move || {
            let mut buf = vec![0u8; 65536];
            loop {
                loop {
                    match socket.recv(&mut buf) {
                        Ok(n) if n > 0 => {
                            if stdin.write_all(&buf[..n]).is_err() {
                                return;
                            }
                        }
                        _ => break,
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        });
        let preview_decode_cleanup = self.preview_decode.clone();
        let preview_log = self.clone();
        thread::spawn(move || {
            let mut rgba = vec![0u8; frame_bytes];
            let mut off = 0usize;
            // Decoded-frame observability: surfaced through the log so tests
            // (and users) can tell a healthy preview decode from a stalled
            // pipe without touching the UI slot.
            let decoded_frames = std::sync::atomic::AtomicU64::new(0);
            loop {
                if rgba.len() < frame_bytes {
                    rgba.resize(frame_bytes, 0);
                }
                match stdout.read(&mut rgba[off..]) {
                    Ok(0) => break,
                    Ok(n) => {
                        off += n;
                        if off >= frame_bytes {
                            off = 0;
                            let decoded =
                                decoded_frames.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                            if decoded == 1 || decoded % 60 == 0 {
                                preview_log.push_log(format!("[preview] decoded {decoded} preview frames"));
                            }
                            if let Ok(mut slot) = frame_slot.lock() {
                                match slot.as_mut() {
                                    Some((_, _, old)) => std::mem::swap(&mut rgba, old),
                                    None => {
                                        *slot = Some((
                                            frame_w,
                                            frame_h,
                                            std::mem::replace(&mut rgba, Vec::new()),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            if let Ok(mut decode) = preview_decode_cleanup.lock() {
                if decode.take().is_some() {
                    eprintln!("[preview] ffmpeg exited, handle cleared");
                }
            }
        });
        {
            let mut decode = self.preview_decode.lock().expect("preview decode lock");
            *decode = Some(PreviewDecodeHandle { child });
        }
        self.push_log("embedded preview started (UDP 42069 → ffmpeg → UI)".into());
        self.spawn_preview_watchdog();
    }
    /// Watchdog that restarts the preview pipeline once ffmpeg exits: the
    /// pump thread clears the decode handle, this thread notices the cleared
    /// slot, waits out any in-flight restart, then re-enters
    /// start_preview_decode.
    ///
    /// The Weak must be downgraded from the live `Arc<Self>`. A Weak taken
    /// from a temporary Arc never upgrades, so the watchdog would never
    /// restart the preview after an ffmpeg exit.
    fn spawn_preview_watchdog(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let preview_decode = self.preview_decode.clone();
        thread::spawn(move || {
            let child_exited = {
                let decode = preview_decode.lock().expect("preview decode lock");
                decode.as_ref().map(|h| h.child.id())
            };
            let Some(_pid) = child_exited else { return };
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let decode = preview_decode.lock().expect("preview decode lock");
                if decode.is_none() {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
            if let Some(core) = weak.upgrade() {
                core.push_log("preview auto-restarting...".into());
                core.start_preview_decode();
            }
        });
    }
    /// Full state snapshot for GET /status and the hub pollers.
    pub fn status(&self) -> StatusSnapshot {
        let s = self.state.lock().expect("state lock");
        StatusSnapshot::from(s.deref())
    }
    /// Live stream settings for partial merges (REST/UI). Falls back to
    /// APPLIED_DEFAULTS when the lock is poisoned.
    pub fn applied_settings(&self) -> (i32, i32, i32, i32, String) {
        match self.state.lock() {
            Ok(s) => (
                s.applied_width,
                s.applied_height,
                s.applied_fps,
                s.applied_bitrate_mbps,
                s.encoder_name.clone(),
            ),
            Err(_) => (
                APPLIED_DEFAULTS.0,
                APPLIED_DEFAULTS.1,
                APPLIED_DEFAULTS.2,
                APPLIED_DEFAULTS.3,
                "gpu".into(),
            ),
        }
    }
    /// Newest-first ring-log lines for GET /logs and the hub log view.
    pub fn logs(&self, n: usize) -> Vec<String> {
        let s = self.state.lock().expect("state lock");
        s.log.iter().rev().take(n).cloned().collect()
    }
}
/// Steam app id used to launch SteamVR, and the process names whose presence
/// blocks driver installs (locked DLLs) and gates the "already running" path.
const STEAMVR_APP_ID: u32 = 250820;
#[cfg(windows)]
const STEAMVR_PROCS: [&str; 2] = ["vrserver.exe", "vrmonitor.exe"];
#[cfg(not(windows))]
const STEAMVR_PROCS: [&str; 2] = ["vrserver", "vrmonitor"];
/// Windows: steam.exe via HKCU `SteamPath` first (Steam often lives outside
/// Program Files: another drive, a per-user install), then the Program
/// Files fallbacks. Linux: SteamVR's vrmonitor.sh in the native, Flatpak or
/// Snap Steam layout.
#[cfg(windows)]
fn find_steam_exe() -> Option<String> {
    // HKCU\Software\Valve\Steam\SteamPath is where Steam itself records its
    // install root; reg query avoids a winreg dependency.
    if let Some(root) = bridge_core::steam_discovery::query_hkcu_steam_path() {
        let p = std::path::PathBuf::from(root).join("steam.exe");
        if p.exists() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    let dirs = [
        std::env::var("ProgramFiles(x86)").ok(),
        std::env::var("ProgramFiles").ok(),
    ];
    for dir in dirs.into_iter().flatten() {
        let p = std::path::PathBuf::from(dir).join("Steam").join("steam.exe");
        if p.exists() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}
/// True when a path lives inside a Flatpak Steam app home (the host-visible
/// data root of the sandboxed Steam). Binaries there must be launched
/// through the Flatpak runtime, not run directly as host processes.
#[cfg(not(windows))]
fn is_flatpak_steam_path(p: &std::path::Path) -> bool {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(fp) = std::env::var("FLATPAK_HOME") {
        roots.push(std::path::PathBuf::from(fp));
    }
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(std::path::PathBuf::from(home).join(".var/app/com.valvesoftware.Steam"));
    }
    roots.iter().any(|r| p.starts_with(r))
}

/// Launch command for a discovered steam binary. On Linux, a binary inside a
/// Flatpak app dir must go through the Flatpak runtime: running it directly
/// starts a host-side Steam that uses the host SteamVR tree — a different
/// instance from the user's Flatpak Steam, which is why the driver never
/// showed up.
#[cfg(not(windows))]
fn launch_for_steam_binary(p: &std::path::Path) -> (String, Vec<String>) {
    if is_flatpak_steam_path(p) && std::path::Path::new("/usr/bin/flatpak").exists() {
        return ("flatpak".into(), vec!["run".into(), "com.valvesoftware.Steam".into()]);
    }
    (p.to_string_lossy().into_owned(), Vec::new())
}

#[cfg(windows)]
fn launch_for_steam_binary(p: &std::path::Path) -> (String, Vec<String>) {
    (p.to_string_lossy().into_owned(), Vec::new())
}

/// Steam client executable on Linux. SteamVR normally runs inside the Steam
/// client, so launching the client (`-applaunch`) works even when Steam is
/// cold; `vrmonitor.sh` only works when Steam is already running.
#[cfg(not(windows))]
fn find_steam_client_exe() -> Option<(String, Vec<String>)> {
    let home = std::env::var_os("HOME")?;
    let home = std::path::PathBuf::from(home);
    let mut native = vec![
        home.join(".steam/steam/steam"),
        home.join(".local/share/Steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.steam/steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steam"),
    ];
    if let Ok(fp) = std::env::var("FLATPAK_HOME") {
        let fp = std::path::PathBuf::from(fp);
        native.push(fp.join(".steam/steam/steam"));
        native.push(fp.join(".local/share/Steam/steam"));
    }
    if let Some(p) = native.into_iter().find(|p| p.is_file()) {
        return Some(launch_for_steam_binary(&p));
    }
    // Packaged clients: the wrapper is on PATH, the real install is hidden.
    if std::path::Path::new("/usr/bin/flatpak").exists() {
        return Some(("flatpak".into(), vec!["run".into(), "com.valvesoftware.Steam".into()]));
    }
    if std::path::Path::new("/usr/bin/snap").exists() {
        return Some(("snap".into(), vec!["run".into(), "steam".into()]));
    }
    None
}

/// Direct SteamVR monitor for Linux when the Steam client cannot be found.
/// This path requires Steam to already be running.
#[cfg(not(windows))]
fn find_steam_exe() -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let home = std::path::PathBuf::from(home);
    let mut candidates = vec![
        home.join(".steam/steam/steamapps/common/SteamVR/bin/vrmonitor.sh"),
        home.join(".local/share/Steam/steamapps/common/SteamVR/bin/vrmonitor.sh"),
        home.join(".var/app/com.valvesoftware.Steam/.steam/steam/steamapps/common/SteamVR/bin/vrmonitor.sh"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/SteamVR/bin/vrmonitor.sh"),
        home.join("snap/steam/common/SteamVR/bin/vrmonitor.sh"),
    ];
    if let Ok(fp) = std::env::var("FLATPAK_HOME") {
        let fp = std::path::PathBuf::from(fp);
        candidates.push(fp.join(".steam/steam/steamapps/common/SteamVR/bin/vrmonitor.sh"));
        candidates.push(fp.join(".local/share/Steam/steamapps/common/SteamVR/bin/vrmonitor.sh"));
    }
    candidates.into_iter().find(|p| p.is_file()).and_then(|p| {
        // A vrmonitor.sh inside a Flatpak app dir belongs to the sandboxed
        // SteamVR; running it from the host would start a mismatched
        // SteamVR instance. The Steam client path is preferred anyway, so
        // treat this fallback as unavailable for Flatpak layouts.
        if is_flatpak_steam_path(&p) {
            return None;
        }
        Some(p.to_string_lossy().into_owned())
    })
}

/// Chooses the Linux SteamVR launch command. The Steam client is preferred
/// because `-applaunch` also starts Steam when it is cold; `vrmonitor.sh` is
/// a fallback that only works with an already-running Steam.
#[cfg(not(windows))]
fn linux_steamvr_launch_command(
    steam_client: Option<(String, Vec<String>)>,
    vrmonitor: Option<String>,
) -> Option<(String, Vec<String>)> {
    if let Some((launcher, mut args)) = steam_client {
        args.push("-applaunch".into());
        args.push(STEAMVR_APP_ID.to_string());
        return Some((launcher, args));
    }
    vrmonitor.map(|launcher| (launcher, Vec::new()))
}
/// Command line for starting SteamVR on this platform.
///
/// Windows passes the `steam://rungameid/<id>` protocol URI to the
/// discovered steam.exe instead of `-applaunch`: `-applaunch` only works
/// when Steam is already running (a cold Steam swallows the argument and
/// just opens the window), while the URI is honored by the Steam client
/// either way and follows the registry-resolved install root.
fn steam_launch_command() -> Option<(String, Vec<String>)> {
    #[cfg(windows)]
    {
        let exe = find_steam_exe()?;
        let uri = format!("steam://rungameid/{STEAMVR_APP_ID}");
        Some((exe, vec![uri]))
    }
    #[cfg(not(windows))]
    {
        linux_steamvr_launch_command(find_steam_client_exe(), find_steam_exe())
    }
}
/// Matches tasklist CSV output against the SteamVR process names (first
/// column, case-insensitive). Pure function so tests cover it without
/// spawning tasklist.
#[cfg(windows)]
fn detect_steamvr_in_tasklist(output: &str) -> Vec<&'static str> {
    STEAMVR_PROCS
        .iter()
        .filter(|proc_| {
            output.lines().any(|line| {
                line.split(',')
                    .next()
                    .unwrap_or(line)
                    .trim()
                    .trim_matches('"')
                    .eq_ignore_ascii_case(proc_)
            })
        })
        .copied()
        .collect()
}
/// Live check, which SteamVR processes run right now. Windows parses tasklist,
/// Linux asks pgrep. Empty on failure so installs can still proceed.
#[cfg(windows)]
fn steamvr_running_now() -> Vec<&'static str> {
    match std::process::Command::new("tasklist")
        .args(["/NH", "/FO", "CSV"])
        .output()
    {
        Ok(o) if o.status.success() => {
            detect_steamvr_in_tasklist(&String::from_utf8_lossy(&o.stdout))
        }
        _ => Vec::new(),
    }
}
#[cfg(not(windows))]
fn steamvr_running_now() -> Vec<&'static str> {
    let mut running = Vec::new();
    for proc_ in STEAMVR_PROCS {
        let Ok(out) = std::process::Command::new("pgrep").args(["-x", proc_]).output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        for pid in String::from_utf8_lossy(&out.stdout).split_whitespace() {
            // A zombie is a dead child waiting to be reaped; it cannot hold a
            // driver .so or block a new launch, so it must not count as running.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let state = stat.rsplit_once(')').and_then(|(_, tail)| tail.trim().chars().next());
            if state != Some('Z') {
                running.push(proc_);
                break;
            }
        }
    }
    running
}
/// SteamVR driver slot, its root, and the installed DLL path. Thin wrappers
/// over bridge_core::paths used across install/presence checks.
fn steamvr_drivers_dir() -> String {
    paths::default_steamvr_drivers_dir()
}
/// SteamVR root derived from the driver slot (Windows install flow only).
#[cfg(windows)]
fn steamvr_root() -> String {
    paths::steamvr_root_from_drivers_dir(&steamvr_drivers_dir())
}
/// Shared input-preset transfer file for the Export/Import buttons (same
/// pattern as the settings profile transport in main.rs).
fn input_presets_transfer_path() -> std::path::PathBuf {
    std::env::temp_dir().join("cbpp-input-presets.json")
}
/// Installed driver artifact: <slot>/bin/win64/<dll> or bin/linux64/<so>.
/// Presence of this file drives the install pill.
fn driver_target_dll() -> String {
    #[cfg(windows)]
    let (folder, name) = ("win64", "driver_cardboardplusplus.dll");
    #[cfg(not(windows))]
    let (folder, name) = ("linux64", "driver_cardboardplusplus.so");
    std::path::Path::new(&steamvr_drivers_dir())
        .join("bin")
        .join(folder)
        .join(name)
        .to_string_lossy()
        .into_owned()
}
/// Linux: install directly from the staged driver bundle (or a checkout build)
/// so an installed bridge works without a repo, scripts/ or a shell installer.
#[cfg(not(windows))]
fn install_driver_files(report: &dyn Fn(f32, &str)) -> Result<String, String> {
    use bridge_core::driver_deps::{
        ensure_origin_runpath, replace_locked, stage_linux_driver_dependencies,
    };
    use bridge_core::driver_install::{force_driver_enabled, install_resources};
    use std::path::PathBuf;

    let drivers_dir = PathBuf::from(steamvr_drivers_dir());
    let target_bin = drivers_dir.join("bin").join("linux64");
    report(0.08, "preparing folders… (1/7)");
    std::fs::create_dir_all(&target_bin)
        .map_err(|e| format!("mkdir {}: {e}", target_bin.display()))?;

    let source = std::env::var_os("CBPP_DRIVER_SO")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            paths::repo_root()
                .map(|r| r.join("driver_cardboardplusplus/build/libdriver_cardboardplusplus.so"))
                .filter(|p| p.is_file())
        })
        .or_else(|| {
            let bundled = paths::user_data_dir().join("driver/driver_cardboardplusplus.so");
            bundled.is_file().then_some(bundled)
        })
        .ok_or_else(|| {
            "driver .so not found — reinstall the bridge with `bash scripts/install-linux.sh --bridge` so the driver bundle is staged".to_string()
        })?;

    let target = PathBuf::from(driver_target_dll());
    report(0.20, "backing up current driver… (2/7)");
    if target.is_file() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let backup = PathBuf::from(format!("{}.bak-{stamp}", target.display()));
        std::fs::copy(&target, &backup)
            .map_err(|e| format!("backup {}: {e}", backup.display()))?;
    }
    report(0.45, "copying driver… (3/7)");
    let tmp = PathBuf::from(format!("{}.tmp-{}", target.display(), std::process::id()));
    if let Err(e) = std::fs::copy(&source, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("copy {}: {e}", tmp.display()));
    }
    replace_locked(&tmp, &target)?;

    report(0.55, "staging runtime libraries… (4/7)");
    let staged = stage_linux_driver_dependencies(&source, &target_bin)?;
    ensure_origin_runpath(&target);

    report(0.65, "installing resources… (5/7)");
    install_resources(&drivers_dir)?;
    report(0.85, "enabling and registering driver… (6/7)");
    let root = paths::steamvr_root_from_drivers_dir(&steamvr_drivers_dir());
    let forced = force_driver_enabled(&root)?;
    let dir = steamvr_drivers_dir();
    if !paths::register_driver(&dir) {
        return Err(format!(
            "could not register {dir} with SteamVR (vrpathreg inside Flatpak when present); close SteamVR and retry"
        ));
    }
    report(1.0, "done… (7/7)");
    Ok(format!(
        "installed Linux driver into {} (+{} libraries; vrsettings enabled: {}, registered: true)",
        target_bin.display(), staged, forced
    ))
}
/// Six-stage Windows install with progress reports: prepare folders, back up
/// the current DLL, resolve the new DLL, atomic swap-in, FFmpeg runtime,
/// resources + vrsettings force-on. Called on the install_driver worker thread.
#[cfg(windows)]
fn install_driver_files(report: &dyn Fn(f32, &str)) -> Result<String, String> {
    use bridge_core::driver_install::{
        DriverDllSource, download_to, driver_dll_source, force_driver_enabled,
        install_ffmpeg_standalone, install_resources,
    };
    use std::path::Path;
    report(0.05, "preparing folders… (1/6)");
    let target_dir = format!("{}\\bin\\win64", steamvr_drivers_dir());
    std::fs::create_dir_all(&target_dir).map_err(|e| format!("mkdir {target_dir}: {e}"))?;
    let target_dll = driver_target_dll();
    report(0.15, "backing up current driver… (2/6)");
    if Path::new(&target_dll).exists() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let backup = format!("{target_dll}.bak-{stamp}");
        std::fs::copy(&target_dll, &backup).map_err(|e| format!("backup {backup}: {e}"))?;
    }
    report(0.30, "resolving driver… (3/6)");
    let mut downloaded: Option<std::path::PathBuf> = None;
    let src = match driver_dll_source()? {
        DriverDllSource::Local(p) => {
            report(0.40, "copying local driver… (3/6)");
            p
        }
        DriverDllSource::Download(url) => {
            report(0.40, "downloading driver… (3/6)");
            let tmp = std::env::temp_dir()
                .join(format!("cb-driver-{}.dll", std::process::id()));
            download_to(&url, &tmp)?;
            downloaded = Some(tmp.clone());
            report(0.50, "driver downloaded… (3/6)");
            tmp
        }
    };
    report(0.55, "installing driver… (4/6)");
    let tmp_dll = format!("{target_dll}.tmp-{}", std::process::id());
    if let Err(e) = std::fs::copy(&src, &tmp_dll) {
        let _ = std::fs::remove_file(&tmp_dll);
        return Err(format!("copy to {tmp_dll}: {e}"));
    }
    let installed = bridge_core::driver_deps::replace_locked(
        std::path::Path::new(&tmp_dll),
        std::path::Path::new(&target_dll),
    );
    if let Some(tmp) = downloaded {
        let _ = std::fs::remove_file(tmp);
    }
    installed?;
    report(0.65, "installing FFmpeg runtimes… (5/6)");
    let ffmpeg_dlls = install_ffmpeg_standalone(Path::new(&target_dir), false)?;
    report(0.80, "FFmpeg runtimes ready… (5/6)");
    report(0.88, "installing resources… (6/6)");
    let drivers_dir = steamvr_drivers_dir();
    install_resources(Path::new(&drivers_dir))?;
    report(0.95, "enabling driver… (6/6)");
    let forced = force_driver_enabled(&steamvr_root())?;
    Ok(format!(
        "installed driver into {target_dir} (+ {} FFmpeg {} DLLs: {}{})",
        ffmpeg_dlls.len(),
        bridge_core::driver_deps::ffmpeg_version(),
        ffmpeg_dlls.join(", "),
        if forced { "; vrsettings forced on" } else { "" },
    ))
}

/// Dashboard contract: the telemetry strip must report the values the driver
/// is *actually running*, never the configured-but-unapplied (staged) ones.
///
/// Priority per metric: settings-row `effective` (runtime truth: when a change
/// is pending, `effective` still holds the old running value) → the last values
/// pushed over the legacy UDP path (`applied_*`) → `0`, which the UI renders as
/// "—" while the driver is offline.
pub fn active_stream_stats(snap: &StatusSnapshot) -> (i32, i32, i32, i32) {
    if !snap.driver_connected {
        return (0, 0, 0, 0);
    }
    let mut width = snap.applied_width;
    let mut height = snap.applied_height;
    let mut fps = snap.applied_fps;
    let mut bitrate_kbps = snap.applied_bitrate_mbps.saturating_mul(1000);
    for row in &snap.settings_rows {
        let effective = row.effective_text.trim();
        match row.id.as_str() {
            "stream.width" => width = effective.parse().unwrap_or(width),
            "stream.height" => height = effective.parse().unwrap_or(height),
            "stream.fps" => fps = effective.parse().unwrap_or(fps),
            "stream.bitrate_kbps" => bitrate_kbps = effective.parse().unwrap_or(bitrate_kbps),
            _ => {}
        }
    }
    (width, height, fps, bitrate_kbps)
}

/// Restart-required modal bookkeeping: at most one interruption per
/// pending SteamVR-restart episode. Dismissal hides the modal without ever
/// touching the pending settings, and suppresses re-shows until the pending
/// state clears (which re-arms the next change).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RestartModal {
    episode_active: bool,
    dismissed: bool,
}

impl RestartModal {
    /// Feed the current sample (`needs_steamvr_restart`) and get back whether
    /// the modal should be visible now.
    pub fn update(&mut self, needs_steamvr_restart: bool) -> bool {
        if !needs_steamvr_restart {
            // Episode over: re-arm so the next change can announce itself.
            self.episode_active = false;
            self.dismissed = false;
        } else if !self.episode_active {
            // Rising edge: a change just required a SteamVR restart.
            self.episode_active = true;
            self.dismissed = false;
        }
        self.episode_active && !self.dismissed
    }

    /// User dismissed the modal. Pending settings are deliberately untouched.
    pub fn dismiss(&mut self) {
        self.dismissed = true;
    }
}

/// Parses a digits-only value, scales it by `num / den` (aspect
/// derivation), snap to the driver's grid, and clamp to its range.
/// `None` means the text was not a number (UI shows "Enter a number").
/// Slint has no string→number conversion, so every typed resolution value
/// funnels through here.
pub fn snap_dim(text: &str, num: &str, den: &str, min: f64, max: f64, step: f64) -> Option<i64> {
    let parse_digits = |s: &str| -> Option<f64> {
        let t = s.trim();
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        t.parse::<f64>().ok()
    };
    let v = parse_digits(text)?;
    let n = parse_digits(num)?;
    let d = parse_digits(den)?;
    if d == 0.0 {
        return None;
    }
    let raw = v * n / d;
    let st = if step > 0.0 { step } else { 1.0 };
    let snapped = min + ((raw - min) / st).round() * st;
    Some(snapped.clamp(min, max) as i64)
}

#[cfg(test)]
mod tests {
    // Core contract tests: snapshot mirrors state 1:1 with stable JSON field
    // order (hub bindings depend on it), tasklist parsing finds SteamVR
    // processes case-insensitively, defaults merge, logs read newest-first,
    // preview stats flow through, and the preset CRUD lifecycle
    // (apply/save-as/delete/export/import + migration) runs end-to-end
    // against a redirected user dir. Test names read as the spec.
    use super::*;
    use crate::gestures::{builtin_preset, CustomPreset, GestureStore, PresetLibrary};

    /// Redirects LOCALAPPDATA / XDG_DATA_HOME / HOME to a fresh temp dir so
    /// `AppCore::new()` and every preset path it touches (gesture bindings,
    /// input_presets.json, the VB-CABLE record) never read or write the real
    /// user profile. Previous values restore on drop, even under panic. The
    /// suite is serialized by CI's `--test-threads=1`; the flatpak HOME tests
    /// already rely on that for their own env mutation.
    struct UserDirRedirect {
        tmp: std::path::PathBuf,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl UserDirRedirect {
        fn new(tag: &str) -> Self {
            let tmp = std::env::temp_dir().join(format!("cbpp-preset-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            std::fs::create_dir_all(&tmp).expect("temp user dir");
            let mut saved = Vec::new();
            for key in ["LOCALAPPDATA", "XDG_DATA_HOME", "HOME"] {
                saved.push((key, std::env::var_os(key)));
                std::env::set_var(key, &tmp);
            }
            Self { tmp, saved }
        }
    }

    impl Drop for UserDirRedirect {
        fn drop(&mut self) {
            for (key, val) in self.saved.drain(..) {
                match val {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            let _ = std::fs::remove_dir_all(&self.tmp);
        }
    }
    #[test]
    fn status_snapshot_reflects_state() {
        let state: SharedState = Arc::new(Mutex::new(AppState::default()));
        {
            let mut s = state.lock().unwrap();
            s.driver_connected = true;
            s.encoder_active = true;
            s.phone_connected = true;
            s.phone_ip = "10.0.0.1".into();
            s.gyro_fps = 1000;
            s.hands_detected = 2;
        }
        let snapshot = StatusSnapshot::from(state.lock().unwrap().deref());
        assert!(snapshot.driver_connected);
        assert!(snapshot.encoder_active);
        assert!(snapshot.phone_connected);
        assert_eq!(snapshot.phone_ip, "10.0.0.1");
        assert_eq!(snapshot.gyro_fps, 1000);
        assert_eq!(snapshot.hands_detected, 2);
        assert_eq!(snapshot.hands_detected as usize, snapshot.camera_detected_hands);
    }

    /// A steam binary inside the Flatpak app home must be recognized as a
    /// Flatpak path and (when flatpak is installed) launched through the
    /// Flatpak runtime; a native binary must keep the direct launch.
    #[cfg(not(windows))]
    #[test]
    fn flatpak_steam_binary_launches_through_flatpak_runtime() {
        let tmp = std::env::temp_dir().join(format!("cbpp-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let app_home = tmp.join(".var/app/com.valvesoftware.Steam");
        let steam_bin = app_home.join(".steam/steam/steam");
        std::fs::create_dir_all(steam_bin.parent().unwrap()).unwrap();
        std::fs::write(&steam_bin, b"x").unwrap();
        let native_bin = tmp.join(".steam/steam/steam");
        std::fs::create_dir_all(native_bin.parent().unwrap()).unwrap();
        std::fs::write(&native_bin, b"x").unwrap();

        let old_home = std::env::var("HOME").ok();
        let old_fp = std::env::var("FLATPAK_HOME").ok();
        std::env::set_var("HOME", &tmp);
        std::env::remove_var("FLATPAK_HOME");
        let res = (
            is_flatpak_steam_path(&steam_bin),
            is_flatpak_steam_path(&native_bin),
            launch_for_steam_binary(&steam_bin),
            launch_for_steam_binary(&native_bin),
        );
        if let Some(h) = old_home {
            std::env::set_var("HOME", h);
        } else {
            std::env::remove_var("HOME");
        }
        if let Some(f) = old_fp {
            std::env::set_var("FLATPAK_HOME", f);
        } else {
            std::env::remove_var("FLATPAK_HOME");
        }
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(res.0, "steam binary under the Flatpak app home is a Flatpak path");
        assert!(!res.1, "native steam binary is not a Flatpak path");
        if std::path::Path::new("/usr/bin/flatpak").exists() {
            assert_eq!(res.2 .0, "flatpak");
            assert_eq!(res.2 .1, vec!["run", "com.valvesoftware.Steam"]);
        } else {
            assert_eq!(res.2 .0, steam_bin.to_string_lossy());
            assert!(res.2 .1.is_empty());
        }
        assert_eq!(res.3 .0, native_bin.to_string_lossy());
        assert!(res.3 .1.is_empty());
    }

    /// The bridge must find the Flatpak Steam client at the path Steam
    /// actually writes (~/.var/app/com.valvesoftware.Steam/.local/share/Steam/steam)
    /// and launch it through the Flatpak runtime — the .steam/steam layout was
    /// the only Flatpak path probed before, so a .local/share Flatpak install
    /// was never discovered and SteamVR could not be started.
    #[cfg(not(windows))]
    #[test]
    fn flatpak_steam_client_found_at_local_share_path() {
        let tmp = std::env::temp_dir().join(format!("cbpp-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let steam_bin = tmp
            .join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steam");
        std::fs::create_dir_all(steam_bin.parent().unwrap()).unwrap();
        std::fs::write(&steam_bin, b"x").unwrap();

        let old_home = std::env::var("HOME").ok();
        let old_fp = std::env::var("FLATPAK_HOME").ok();
        std::env::set_var("HOME", &tmp);
        std::env::remove_var("FLATPAK_HOME");
        let res = find_steam_client_exe();
        if let Some(h) = old_home {
            std::env::set_var("HOME", h);
        } else {
            std::env::remove_var("HOME");
        }
        if let Some(f) = old_fp {
            std::env::set_var("FLATPAK_HOME", f);
        } else {
            std::env::remove_var("FLATPAK_HOME");
        }
        let _ = std::fs::remove_dir_all(&tmp);

        let (launcher, args) = res.expect("flatpak steam client must be discovered");
        if std::path::Path::new("/usr/bin/flatpak").exists() {
            assert_eq!(launcher, "flatpak");
            assert_eq!(args, vec!["run", "com.valvesoftware.Steam"]);
        } else {
            assert_eq!(launcher, steam_bin.to_string_lossy());
            assert!(args.is_empty());
        }
    }

    #[test]
    fn status_snapshot_field_order_is_stable() {
        let state: SharedState = Arc::new(Mutex::new(AppState::default()));
        let snapshot = StatusSnapshot::from(state.lock().unwrap().deref());
        let json = serde_json::to_string(&snapshot).unwrap();
        let app_ver_pos = json.find("app_version").unwrap();
        let driver_pos = json.find("driver_connected").unwrap();
        let encoder_pos = json.find("encoder_active").unwrap();
        let phone_pos = json.find("phone_connected").unwrap();
        let preview_pos = json.find("preview_driver_fps").unwrap();
        let camera_pos = json.find("camera_connected").unwrap();
        assert!(app_ver_pos < driver_pos);
        assert!(driver_pos < encoder_pos);
        assert!(encoder_pos < phone_pos);
        assert!(phone_pos < preview_pos);
        assert!(preview_pos < camera_pos);
        let net_pos = json.find("net_frames_decoded").unwrap();
        let test_pos = json.find("audio_playback_enabled").unwrap();
        assert!(camera_pos < net_pos);
        assert!(net_pos < test_pos);
        let hand_pos = json.find("hand_min_tracking").unwrap();
        let install_pos = json.find("install_busy").unwrap();
        let present_pos = json.find("driver_present").unwrap();
        assert!(test_pos < hand_pos);
        assert!(hand_pos < install_pos);
        assert!(install_pos < present_pos);
        let applied_w = json.find("applied_width").unwrap();
        let applied_h = json.find("applied_height").unwrap();
        let applied_fps = json.find("applied_fps").unwrap();
        assert!(present_pos < applied_w);
        assert!(applied_w < applied_h);
        assert!(applied_h < applied_fps);
        let driver_ver = json.find("driver_version").unwrap();
        let phone_ver = json.find("phone_version").unwrap();
        assert!(applied_fps < driver_ver);
        assert!(driver_ver < phone_ver);
        let progress_pos = json.find("install_progress").unwrap();
        assert!(phone_ver < progress_pos);
        let running_pos = json.find("steamvr_running").unwrap();
        assert!(progress_pos < running_pos);
    }
    #[cfg(windows)]
    #[test]
    fn steamvr_app_id_matches_store_page() {
        assert_eq!(STEAMVR_APP_ID, 250820);
    }
    #[cfg(windows)]
    #[test]
    fn tasklist_csv_detects_steamvr_procs() {
        let out = "\"steam.exe\",\"1234\",\"Console\",\"1\",\"10,000 K\"\r\n\
                   \"vrserver.exe\",\"5678\",\"Console\",\"1\",\"50,000 K\"\r\n\
                   \"vrmonitor.exe\",\"9012\",\"Console\",\"1\",\"20,000 K\"\r\n";
        assert_eq!(detect_steamvr_in_tasklist(out), vec!["vrserver.exe", "vrmonitor.exe"]);
    }
    #[cfg(windows)]
    #[test]
    fn tasklist_output_without_steamvr_is_empty() {
        let out = "\"steam.exe\",\"1234\",\"Console\",\"1\",\"10,000 K\"\r\n\
                   \"explorer.exe\",\"42\",\"Console\",\"1\",\"30,000 K\"\r\n";
        assert!(detect_steamvr_in_tasklist(out).is_empty());
        assert!(detect_steamvr_in_tasklist("").is_empty());
    }
    #[cfg(windows)]
    #[test]
    fn tasklist_match_is_case_insensitive() {
        assert_eq!(detect_steamvr_in_tasklist("\"VRSERVER.EXE\",\"1\",\"X\",\"1\",\"1 K\""), vec!["vrserver.exe"]);
    }
    #[test]
    fn applied_settings_defaults_merge_correctly() {
        let width = APPLIED_DEFAULTS.0;
        let height = APPLIED_DEFAULTS.1;
        let fps = APPLIED_DEFAULTS.2;
        let bitrate = APPLIED_DEFAULTS.3;
        assert_eq!(width, 2880);
        assert_eq!(height, 1620);
        assert_eq!(fps, 60);
        assert_eq!(bitrate, 20);
    }
    #[test]
    fn logs_returns_newest_first() {
        let state: SharedState = Arc::new(Mutex::new(AppState::default()));
        {
            let mut s = state.lock().unwrap();
            s.push_log("first".into());
            s.push_log("second".into());
            s.push_log("third".into());
        }
        let core = AppCore {
            state,
            preview_frame: Arc::new(Mutex::new(None)),
            preview_decode: Arc::new(Mutex::new(None)),
            mediapipe_proc: Arc::new(Mutex::new(None)),
            mediapipe_client: Arc::new(Mutex::new(None)),
            settings_tx: std::sync::mpsc::channel().0,
            audio_updates: Arc::new(Mutex::new(())),
            audio_downlink: Arc::new(Mutex::new(None)),
            mic_uplink: Arc::new(Mutex::new(None)),
            allocator: Arc::new(Mutex::new(crate::bandwidth::BandwidthAllocator::new())),
            vbcable: Arc::new(crate::audio::vbcable_setup::SetupService::new(
                false,
                &std::env::temp_dir(),
                std::env::temp_dir(),
                || None,
                Arc::new(|_| {}),
            )),
            device_monitor_stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let logs = core.logs(10);
        assert_eq!(logs[0], "third");
        assert_eq!(logs[1], "second");
        assert_eq!(logs[2], "first");
    }
    #[test]
    fn preview_payload_reflects_driver_stats() {
        let state: SharedState = Arc::new(Mutex::new(AppState::default()));
        {
            let mut s = state.lock().unwrap();
            s.preview_driver_fps = 60;
            s.preview_bitrate_kbps = 20000;
            s.preview_frames = 5000;
            s.preview_drops = 10;
        }
        let snapshot = StatusSnapshot::from(state.lock().unwrap().deref());
        assert_eq!(snapshot.preview_driver_fps, 60);
        assert_eq!(snapshot.preview_bitrate_kbps, 20000);
        assert_eq!(snapshot.preview_frames, 5000);
        assert_eq!(snapshot.preview_drops, 10);
    }
    #[cfg(not(windows))]
    #[test]
    fn linux_driver_install_works_without_repo_scripts() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!("cbpp-install-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("data/driver")).unwrap();
        let artifact = tmp.join("driver.so");
        std::fs::write(&artifact, b"fake driver").unwrap();
        let bin = tmp.join(".local/share/Steam/steamapps/common/SteamVR/bin");
        std::fs::create_dir_all(bin.join("linux64")).unwrap();
        std::fs::write(bin.join("linux64/openvr_api.so"), b"x").unwrap();
        let slot = tmp.join(".local/share/SteamVR/drivers/cardboardplusplus");
        let reg_log = tmp.join("registered.txt");
        let reg = bin.join("vrpathreg.sh");
        std::fs::write(
            &reg,
            format!(
                "#!/bin/sh\ncase \"$1\" in\n  finddriver) echo '{}';;\n  adddriver) echo \"$2\" > '{}';;\nesac\nexit 0\n",
                slot.display(), reg_log.display()
            ),
        ).unwrap();
        std::fs::set_permissions(&reg, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_home = std::env::var_os("HOME");
        let old_so = std::env::var_os("CBPP_DRIVER_SO");
        std::env::set_var("HOME", &tmp);
        std::env::set_var("CBPP_DRIVER_SO", &artifact);
        let result = install_driver_files(&|_, _| {});
        let target = slot.join("bin/linux64/driver_cardboardplusplus.so");
        let installed = target.is_file();
        let registered = std::fs::read_to_string(&reg_log).unwrap_or_default();
        if let Some(v) = old_home { std::env::set_var("HOME", v); } else { std::env::remove_var("HOME"); }
        if let Some(v) = old_so { std::env::set_var("CBPP_DRIVER_SO", v); } else { std::env::remove_var("CBPP_DRIVER_SO"); }
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(result.is_ok(), "install failed: {result:?}");
        assert!(installed, "driver .so was not installed without a checkout");
        assert_eq!(registered.trim(), slot.to_string_lossy(), "driver was not registered");
    }
    #[cfg(not(windows))]
    #[test]
    #[ignore = "runs the real installer against the local SteamVR; set CBPP_LIVE_INSTALL_TEST=1"]
    fn linux_driver_install_registers_the_real_slot() {
        if std::env::var("CBPP_LIVE_INSTALL_TEST").ok().as_deref() != Some("1") { return; }
        let result = install_driver_files(&|p, s| println!("{p:.2} {s}"));
        assert!(result.is_ok(), "live install failed: {result:?}");
        assert!(std::path::Path::new(&driver_target_dll()).is_file());
        let dir = steamvr_drivers_dir();
        assert!(paths::register_driver(&dir), "driver must be in the OpenVR registry");
    }
    #[test]
    fn sidecar_spawn_policy_blocks_test_runs_and_allows_production() {
        assert!(sidecar_spawn_allowed(None, false), "production spawns the sidecar");
        assert!(!sidecar_spawn_allowed(Some("1".into()), false), "harness-launched bridges never spawn");
        assert!(!sidecar_spawn_allowed(None, true), "lib unittest AppCore builds never spawn");
        assert!(!sidecar_spawn_allowed(Some("1".into()), true), "both guards together still refuse");
        assert!(sidecar_spawn_allowed(Some("0".into()), false), "only the exact sentinel disables the spawn");
    }
    #[cfg(not(windows))]
    #[test]
    fn linux_steamvr_launch_prefers_steam_client_applaunch() {
        let client = Some(("/usr/bin/steam".into(), Vec::new()));
        let vrmonitor = Some("/home/u/.local/share/Steam/steamapps/common/SteamVR/bin/vrmonitor.sh".into());
        let (launcher, args) = linux_steamvr_launch_command(client, vrmonitor).unwrap();
        assert_eq!(launcher, "/usr/bin/steam");
        assert_eq!(args, vec!["-applaunch".to_string(), STEAMVR_APP_ID.to_string()]);
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_steamvr_launch_falls_back_to_vrmonitor() {
        let vrmonitor: String = "/home/u/.local/share/Steam/steamapps/common/SteamVR/bin/vrmonitor.sh".into();
        let (launcher, args) = linux_steamvr_launch_command(None, Some(vrmonitor.clone())).unwrap();
        assert_eq!(launcher, vrmonitor);
        assert!(args.is_empty());
    }

    #[test]
    fn appcore_test_builds_never_spawn_the_real_sidecar() {
        let state: SharedState = Arc::new(std::sync::Mutex::new(crate::app::AppState::default()));
        let (client, child) = spawn_mediapipe_server(&state);
        assert!(client.is_none() && child.is_none(), "test builds must return no sidecar client and no child");
    }
    #[test]
    fn preview_watchdog_restarts_after_decode_handle_clears() {
        // A Weak taken from a temporary Arc never upgrades; the watchdog must
        // hold one from the live core. Once the decode handle clears, the
        // "preview auto-restarting..." log MUST appear.
        let core = AppCore::new();
        let sleeper = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "ping", "-n", "30", "127.0.0.1", ">NUL"])
                .spawn()
        } else {
            std::process::Command::new("sleep").arg("30").spawn()
        }
        .expect("sleeper child spawned");
        {
            let mut decode = core.preview_decode.lock().expect("preview decode lock");
            // Occupy the slot with our own child so the watchdog deterministically
            // captures its PID (on ffmpeg machines a real handle may already sit
            // there; the extra restart is harmless and still logs the same line).
            *decode = Some(PreviewDecodeHandle { child: sleeper });
        }
        core.spawn_preview_watchdog();
        std::thread::sleep(std::time::Duration::from_millis(700)); // watchdog captures the pid first
        {
            let mut decode = core.preview_decode.lock().expect("preview decode lock");
            *decode = None; // simulate the pump thread clearing the dead ffmpeg handle
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut restarted = false;
        while std::time::Instant::now() < deadline {
            if core
                .state
                .lock()
                .expect("state lock")
                .log
                .iter()
                .any(|l| l.contains("preview auto-restarting"))
            {
                restarted = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        assert!(
            restarted,
            "watchdog never restarted the preview (its Weak no longer upgrades)"
        );
    }

    #[test]
    fn settings_row_snapshot_preserves_locales_pending_and_offline_gating() {
        use crate::net::settings_client::{ApplyMode, SettingCap, SettingKind, SettingOption};
        let row = crate::app::SettingsRow {
            cap: SettingCap {
                id: "encoder.name".into(),
                label: "Video encoder".into(),
                label_pt_br: "Codificador de vídeo".into(),
                description: "Hardware or software H.264 backend.".into(),
                description_pt_br: "Codificador H.264 por hardware ou software.".into(),
                kind: SettingKind::Enum,
                apply_mode: ApplyMode::StreamRestart,
                read_only: false,
                min: 0.0,
                max: 0.0,
                step: 0.0,
                recommended: serde_json::json!("auto"),
                options: vec![
                    SettingOption {
                        value: "h264_nvenc".into(),
                        supported: true,
                        reason: String::new(),
                    },
                    SettingOption {
                        value: "h264_amf".into(),
                        supported: false,
                        reason: "AMD AMF not detected".into(),
                    },
                ],
                depends_on: None,
            },
            requested: serde_json::json!("libx264"),
            effective: serde_json::json!("h264_nvenc"),
            pending: true,
            last_req: 0,
        };

        let online = settings_row_snapshot(&row, true);
        assert_eq!(online.label, "Video encoder");
        assert_eq!(online.label_pt_br, "Codificador de vídeo");
        assert_eq!(online.description, "Hardware or software H.264 backend.");
        assert_eq!(
            online.description_pt_br,
            "Codificador H.264 por hardware ou software."
        );
        assert_eq!(online.value_text, "libx264");
        assert_eq!(online.effective_text, "h264_nvenc");
        assert!(online.pending);
        assert!(online.editable);
        assert_eq!(online.apply_mode, "stream_restart");
        assert!(online.options_note.contains("h264_amf unavailable"));

        let offline = settings_row_snapshot(&row, false);
        assert!(
            !offline.editable,
            "stale or disconnected driver snapshots must not be editable"
        );
    }

    /// The dashboard reads runtime state: effective rows first (a pending
    /// change must keep showing the old running value), then the last UDP
    /// push, and nothing at all while the driver is offline. Staged UI props
    /// (video-width/fps/bitrate) never participate.
    #[test]
    fn active_stream_stats_prefers_effective_rows_then_applied_then_offline() {
        use crate::net::settings_client::{ApplyMode, SettingCap, SettingKind};
        let base = {
            let state: SharedState = Arc::new(Mutex::new(AppState::default()));
            let mut s = state.lock().unwrap();
            s.driver_connected = true;
            s.applied_width = 2880;
            s.applied_height = 1620;
            s.applied_fps = 60;
            s.applied_bitrate_mbps = 20;
            StatusSnapshot::from(s.deref())
        };

        // Connected with no settings rows yet: last pushed values stand in.
        let (w, h, fps, kbps) = active_stream_stats(&base);
        assert_eq!((w, h, fps, kbps), (2880, 1620, 60, 20_000));

        // Effective rows win, including when requested ≠ effective (pending):
        // the dashboard must keep reporting the running (effective) value.
        let mut with_rows = base.clone();
        with_rows.settings_rows = ["stream.width", "stream.height", "stream.fps", "stream.bitrate_kbps"]
            .iter()
            .map(|id| crate::app::SettingsRow {
                cap: SettingCap {
                    id: (*id).into(),
                    label: String::new(),
                    label_pt_br: String::new(),
                    description: String::new(),
                    description_pt_br: String::new(),
                    kind: SettingKind::Int,
                    apply_mode: ApplyMode::StreamRestart,
                    read_only: false,
                    min: 0.0,
                    max: 4096.0,
                    step: 16.0,
                    recommended: serde_json::json!(0),
                    options: vec![],
                    depends_on: None,
                },
                requested: serde_json::json!(1920),
                effective: serde_json::json!(1280),
                pending: true,
                last_req: 0,
            })
            .map(|row| settings_row_snapshot(&row, true))
            .collect();
        let (w, h, fps, kbps) = active_stream_stats(&with_rows);
        assert_eq!((w, h, fps, kbps), (1280, 1280, 1280, 1280));
        assert_ne!(
            w, 1920,
            "configured/requested value must never surface as runtime state"
        );

        // Offline: everything zeroes out so the UI shows "—", not stale or
        // configured numbers.
        let mut offline = with_rows.clone();
        offline.driver_connected = false;
        assert_eq!(active_stream_stats(&offline), (0, 0, 0, 0));
    }

    /// One modal per pending episode: dismiss suppresses repeats, the
    /// pending state re-arms the next change, dismissal never blocks.
    #[test]
    fn restart_modal_shows_once_per_episode_and_rearms_after_pending_clears() {
        let mut m = RestartModal::default();
        // Quiet: nothing pending → never visible.
        assert!(!m.update(false));
        // A change requires a SteamVR restart → visible.
        assert!(m.update(true));
        // Still pending (next poll) → stays visible, no flicker.
        assert!(m.update(true));
        // User dismisses → hidden; further polls with pending stay hidden
        // (multiple restart-required changes must not re-interrupt).
        m.dismiss();
        assert!(!m.update(true));
        assert!(!m.update(true));
        // Pending clears (applied / restart happened) → re-armed…
        assert!(!m.update(false));
        // …and the next change announces itself again.
        assert!(m.update(true));
    }

    /// Grid snap + clamp + aspect scaling + numeric validation.
    #[test]
    fn snap_dim_snaps_scales_and_clamps_to_driver_bounds() {
        // Plain snap onto the stream grid (min 320, step 16).
        assert_eq!(snap_dim("1927", "1", "1", 320.0, 4096.0, 16.0), Some(1920));
        // Below range clamps to min; above range clamps to max.
        assert_eq!(snap_dim("10", "1", "1", 320.0, 4096.0, 16.0), Some(320));
        assert_eq!(snap_dim("99999", "1", "1", 320.0, 4096.0, 16.0), Some(4096));
        // Aspect derivation: new height from width × oldH/oldW, H grid.
        assert_eq!(
            snap_dim("2560", "1072", "1920", 160.0, 4096.0, 16.0),
            Some(1424)
        );
        // Non-numeric / empty / trailing junk is rejected, not guessed.
        assert_eq!(snap_dim("abc", "1", "1", 320.0, 4096.0, 16.0), None);
        assert_eq!(snap_dim("", "1", "1", 320.0, 4096.0, 16.0), None);
        assert_eq!(snap_dim("12a", "1", "1", 320.0, 4096.0, 16.0), None);
        // Zero denominator is invalid.
        assert_eq!(snap_dim("100", "1", "0", 320.0, 4096.0, 16.0), None);
    }

    /// Slice 4 (INPUT_REDESIGN_FOLLOWUP.md, Failure B): the whole preset
    /// CRUD lifecycle through AppCore — apply (builtin, idempotent,
    /// unknown), save-as validation + persistence, delete (protected
    /// builtin, current -> custom), dropdown row shape, restart parity from
    /// the redirected user dir, and undo restoring the pre-apply identity.
    #[test]
    fn preset_crud_lifecycle_apply_save_delete() {
        let _dir = UserDirRedirect::new("crud");
        let core = AppCore::new();

        // Fresh install: three built-ins in order, shipped default current.
        let (names, current) = core.input_presets_ui();
        assert_eq!(
            names,
            vec![
                ("full_hand".to_string(), true),
                ("gesture_controller".to_string(), true),
                ("glove_index".to_string(), true),
            ]
        );
        assert_eq!(current, "full_hand");
        assert!(!core.input_ui().4, "fresh state must have no undo");

        // Apply a built-in: identity switches, the store persists where a
        // restart reads it back, and undo becomes available.
        core.input_preset_apply("gesture_controller").expect("apply builtin");
        assert_eq!(core.input_presets_ui().1, "gesture_controller");
        assert_eq!(GestureStore::load(), core.input_ui().0, "restart parity");
        assert!(core.input_ui().4, "apply must push undo");

        // Idempotent re-apply: same content, no second undo entry.
        let undo_len = core.state.lock().unwrap().input_undo.len();
        core.input_preset_apply("gesture_controller").expect("re-apply");
        assert_eq!(core.state.lock().unwrap().input_undo.len(), undo_len);

        // Unknown preset: error, state untouched.
        assert_eq!(core.input_preset_apply("nope"), Err("unknown preset".to_string()));
        assert_eq!(core.input_presets_ui().1, "gesture_controller");

        // Save-as trims, becomes the current identity, and lands on disk.
        core.input_preset_save_as("  my gloves  ").expect("save-as");
        let (names, current) = core.input_presets_ui();
        assert_eq!(current, "my gloves");
        assert_eq!(names.len(), 4);
        assert_eq!(names[3], ("my gloves".to_string(), false));
        assert!(
            PresetLibrary::load().get("my gloves").is_some(),
            "library must persist save-as"
        );

        // Name contract: built-ins protected, empty and oversized rejected —
        // and a rejected save changes nothing.
        assert!(core.input_preset_save_as("full_hand").is_err());
        assert!(core.input_preset_save_as("   ").is_err());
        assert!(core.input_preset_save_as(&"x".repeat(65)).is_err());
        assert_eq!(core.input_presets_ui().1, "my gloves");

        // Delete: built-ins protected; deleting the current custom keeps its
        // content applied but releases the identity to `custom`.
        assert!(core.input_preset_delete("glove_index").is_err());
        assert_eq!(core.input_preset_delete("my gloves"), Ok(true));
        let (names, current) = core.input_presets_ui();
        assert_eq!(names.len(), 3, "custom must leave the dropdown");
        assert_eq!(current, "custom");
        assert_eq!(core.input_ui().0.preset, "custom");
        assert_eq!(
            GestureStore::load().preset,
            "custom",
            "delete must persist the identity release"
        );
        assert!(
            PresetLibrary::load().get("my gloves").is_none(),
            "delete must persist"
        );
        assert_eq!(
            core.input_preset_delete("my gloves"),
            Ok(false),
            "second delete reports unknown"
        );

        // Undo restores the pre-apply store and its identity.
        assert!(core.input_ui().4);
        core.input_undo();
        assert_eq!(core.input_presets_ui().1, "full_hand");
        assert_eq!(GestureStore::load(), core.input_ui().0);
        assert!(!core.input_ui().4, "undo stack drains");
    }

    /// Slice 4: export/import through the shared transfer file plus
    /// migration of a pre-v3 library at the real (redirected) path —
    /// customs travel, built-in-named entries are skipped by the importer,
    /// missing exchange files error without touching the library, and
    /// legacy identities migrate without data loss.
    #[test]
    fn preset_export_import_and_legacy_migration_on_real_paths() {
        let _dir = UserDirRedirect::new("transfer");
        // Exchange files live in the shared temp dir: drop stale ones from
        // earlier runs before asserting on their absence.
        let _ = std::fs::remove_file(input_presets_transfer_path());
        let core = AppCore::new();

        core.input_preset_save_as("traveler").expect("save-as");
        assert!(PresetLibrary::load().get("traveler").is_some());

        // Custom applied: only the library entry travels.
        let (n, path) = core.input_preset_export().expect("export");
        assert_eq!(n, 1);
        assert!(std::path::Path::new(&path).is_file(), "exchange file must exist");

        // Drop it locally, then import it back; the library persists.
        assert_eq!(core.input_preset_delete("traveler"), Ok(true));
        assert_eq!(core.input_preset_import(), Ok((1, 0)));
        assert!(PresetLibrary::load().get("traveler").is_some());

        // Built-in applied: it travels under its own name and the importer
        // skips it (code wins over a stale file copy).
        core.input_preset_apply("glove_index").expect("apply builtin");
        let (n, _) = core.input_preset_export().expect("export builtin");
        assert_eq!(n, 2, "customs + applied built-in");
        assert_eq!(
            core.input_preset_import(),
            Ok((1, 1)),
            "traveler upserted, glove_index skipped"
        );

        // Missing exchange file: error, library untouched.
        std::fs::remove_file(input_presets_transfer_path()).expect("remove exchange");
        assert!(core.input_preset_import().is_err());
        assert!(PresetLibrary::load().get("traveler").is_some());

        // Migration at the real path: a pre-v4 library keeps the custom
        // entry (identity rewritten) and drops the legacy built-in-named
        // entry (its content lives in the code-defined presets).
        let mut legacy = PresetLibrary::default();
        legacy.version = 2;
        legacy.presets.push(CustomPreset {
            name: "my old gloves".into(),
            store: builtin_preset("gesture_controller").unwrap(),
        });
        legacy.presets.push(CustomPreset {
            name: "vrchat".into(),
            store: builtin_preset("full_hand").unwrap(),
        });
        std::fs::write(
            paths::input_presets_path(),
            serde_json::to_vec(&legacy).expect("serialize legacy library"),
        )
        .expect("write legacy library");
        let loaded = PresetLibrary::load();
        assert_eq!(loaded.version, 4);
        assert_eq!(loaded.presets.len(), 1, "legacy built-in-named entry collapses");
        assert_eq!(loaded.presets[0].name, "my old gloves");
        assert_eq!(loaded.presets[0].store.preset, "my old gloves");
    }
    #[test]
    fn joystick_profiles_edit_save_switch_restart_and_invalid_config() {
        let _dir=UserDirRedirect::new("joystick");let core=AppCore::new();
        core.input_preset_apply("glove_index").unwrap();
        core.input_set_joystick(0,150,20,15,150);
        core.gesture_set(0,0,[2,-1,-1,-1,-1],[60,70,70,70,70]);
        core.input_preset_save_as("comfortable").unwrap();
        let desired=core.input_ui().0;
        core.input_preset_apply("gesture_controller").unwrap();
        assert_ne!(core.input_ui().0,desired);
        core.input_preset_apply("comfortable").unwrap();
        assert_eq!(core.input_ui().0,desired);
        assert_eq!(GestureStore::load(),desired,"applied store survives restart");
        assert_eq!(PresetLibrary::load().get("comfortable"),Some(desired.clone()));
        core.input_set_joystick(3,0,999,1000,0);
        assert_eq!(core.input_ui().0,desired,"invalid config must not alter profile");
        assert!(!core.input_ui().2.is_empty(),"invalid config is visible");
        // Editing a saved preset makes an explicit draft, never mutates another
        // library entry. Save As is the existing named-profile commit action.
        core.gesture_set(0,0,[4,-1,-1,-1,-1],[55,70,70,70,70]);
        assert_eq!(core.input_ui().0.preset,"custom");
        assert_eq!(PresetLibrary::load().get("comfortable"),Some(desired));
    }

    #[test]
    fn profile_persistence_failure_is_not_reported_as_success() {
        let _dir=UserDirRedirect::new("profile-error");let core=AppCore::new();
        core.input_preset_apply("glove_index").unwrap(); // creates an undo entry
        let before=core.input_ui().0;
        let path=bridge_core::paths::gesture_bindings_path();
        let _=std::fs::remove_file(&path);
        std::fs::create_dir_all(&path).unwrap(); // atomic replace cannot replace a directory
        assert!(core.input_preset_apply("gesture_controller").is_err());
        assert_eq!(core.input_ui().0,before);
        core.input_set_joystick(0,150,20,15,150);
        assert_eq!(core.input_ui().0,before,"failed edit cannot publish an unsaved draft");
        core.input_undo();
        assert_eq!(core.input_ui().0,before,"failed Undo must retain working profile");
        assert!(core.input_ui().4,"failed Undo must retain its undo entry");
        assert!(!core.input_ui().2.is_empty());
    }

    #[test]
    fn profile_library_failures_never_publish_unpersisted_crud() {
        let _dir=UserDirRedirect::new("library-error");let core=AppCore::new();
        core.input_preset_save_as("kept").unwrap();
        let before=core.input_presets_ui();let applied=core.input_ui().0;
        let mut incoming=PresetLibrary::default();
        let mut store=GestureStore::defaults();store.preset="incoming".into();
        incoming.upsert(store).unwrap();
        incoming.export_to(None,&input_presets_transfer_path()).unwrap();
        let path=bridge_core::paths::input_presets_path();
        std::fs::remove_file(&path).unwrap();std::fs::create_dir_all(&path).unwrap();
        assert!(core.input_preset_delete("kept").is_err());
        assert_eq!(core.input_presets_ui(),before);
        assert!(core.input_preset_save_as("not saved").is_err());
        assert_eq!(core.input_presets_ui(),before);
        assert!(core.input_preset_import().is_err());
        assert_eq!(core.input_presets_ui(),before);
        assert_eq!(core.input_ui().0,applied);
    }

    #[test]
    fn concurrent_audio_bitrate_and_unrelated_edits_merge_and_persist() {
        use crate::audio_settings::{AudioPatch,AudioSettings};
        let _dir=UserDirRedirect::new("audio-merge");let core=AppCore::new();
        for _ in 0..12 {
            core.update_audio_settings(AudioPatch{quality:Some("low".into()),playback_enabled:Some(true),..Default::default()}).unwrap();
            let barrier=Arc::new(std::sync::Barrier::new(2));
            let a=core.clone();let b=barrier.clone();
            let first=std::thread::spawn(move||{b.wait();a.update_audio_settings(AudioPatch{quality:Some("high".into()),..Default::default()}).unwrap();});
            let a=core.clone();let b=barrier.clone();
            let second=std::thread::spawn(move||{b.wait();a.update_audio_settings(AudioPatch{playback_enabled:Some(false),..Default::default()}).unwrap();});
            first.join().unwrap();second.join().unwrap();
            let current=core.audio_settings();
            assert_eq!(current.quality,"high");assert!(!current.playback_enabled);
            assert_eq!(AudioSettings::load(&audio_settings_dir()).0,current);
        }
        let before=core.audio_settings();
        assert!(core.update_audio_settings(AudioPatch{quality:Some("unsupported".into()),..Default::default()}).is_err());
        assert_eq!(core.audio_settings(),before);
    }

}
