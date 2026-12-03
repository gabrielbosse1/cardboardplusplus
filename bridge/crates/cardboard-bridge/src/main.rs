slint::include_modules!();
mod server;
use cardboard_bridge::{app, core, gestures, net};
use std::sync::Arc;
use std::time::Duration;
use core::AppCore;
use net::EncoderChoice;
use slint::{Timer, TimerMode};
/// Bridge entry: parses --headless/--debug (or CARDBOARD_DEBUG=1), builds the
/// UI-independent AppCore, starts the REST plane, then runs headless or opens
/// the wizard window. Debug builds always enable verbose logging.
fn main() {
    let headless = std::env::args().any(|a| a == "--headless");
    let debug = cfg!(debug_assertions)
        || std::env::args().any(|a| a == "--debug")
        || std::env::var("CARDBOARD_DEBUG").map(|v| v == "1").unwrap_or(false);
    app::set_debug_enabled(debug);
    let core = AppCore::new();
    server::start(core.clone()).expect("failed to start REST control plane");
    println!("[bridge] control plane: http://127.0.0.1:8567 (GET / for the endpoint index)");
    if headless {
        keep_alive_without_ui();
    } else {
        run_window(core);
    }
}
/// Headless park: the core + REST plane keep running with no windows.
/// Used by CI smoke runs and driver-only machines. Never returns.
fn keep_alive_without_ui() -> ! {
    println!("[bridge] headless mode — press Ctrl+C to quit");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
/// Opens the one-time setup wizard (skipped to the done step when
/// setup.done exists), wires its install/SteamVR buttons, and runs the Slint
/// event loop. Closing the wizard quits unless the hub is already open.
fn run_window(core: Arc<AppCore>) {
    let initial_prefs = bridge_core::paths::load_ui_preferences();
    let wizard = WizardWindow::new().expect("failed to build the setup wizard");
    wizard
        .global::<BridgeState>()
        .set_theme_name(initial_prefs.theme.as_str().into());
    wizard
        .global::<BridgeState>()
        .set_language(initial_prefs.language.as_str().into());
    if bridge_core::paths::is_setup_done() {
        wizard.global::<BridgeState>().set_wizard_step(3);
    }
    let wizard_open = std::rc::Rc::new(std::cell::Cell::new(true));
    let hub_open = std::rc::Rc::new(std::cell::Cell::new(false));
    let reopen = WizardHandle {
        weak: wizard.as_weak(),
        open: wizard_open.clone(),
    };
    {
        let core = core.clone();
        let weak = wizard.as_weak();
        let reopen = reopen.clone();
        let hub_open = hub_open.clone();
        wizard.global::<BridgeState>().on_wizard_done(move || {
            if let Some(w) = weak.upgrade() {
                advance_from_wizard(&w, &core, &reopen, &hub_open);
            }
        });
    }
    {
        let c = core.clone();
        wizard.global::<BridgeState>().on_install_driver(move || {
            c.install_driver();
        });
        let c = core.clone();
        wizard.global::<BridgeState>().on_open_steamvr(move || {
            c.start_steamvr();
        });
        let c = core.clone();
        wizard.global::<BridgeState>().on_dismiss_steamvr_running(move || {
            c.clear_steamvr_running();
        });
    }
    {
        let weak = wizard.as_weak();
        wizard.global::<BridgeState>().on_set_theme(move |theme| {
            let norm = bridge_core::paths::normalize_theme(theme.as_str());
            let mut prefs = bridge_core::paths::load_ui_preferences();
            prefs.theme = norm.to_string();
            let _ = bridge_core::paths::save_ui_preferences(&prefs);
            if let Some(w) = weak.upgrade() {
                w.global::<BridgeState>().set_theme_name(norm.into());
            }
        });
        let weak = wizard.as_weak();
        wizard.global::<BridgeState>().on_set_language(move |lang| {
            let norm = bridge_core::paths::normalize_language(lang.as_str());
            let mut prefs = bridge_core::paths::load_ui_preferences();
            prefs.language = norm.to_string();
            let _ = bridge_core::paths::save_ui_preferences(&prefs);
            if let Some(w) = weak.upgrade() {
                w.global::<BridgeState>().set_language(norm.into());
            }
        });
    }
    {
        let wizard_open = wizard_open.clone();
        let hub_open = hub_open.clone();
        wizard.window().on_close_requested(move || {
            if hub_open.get() {
                wizard_open.set(false);
                slint::CloseRequestResponse::HideWindow
            } else {
                let _ = slint::quit_event_loop();
                slint::CloseRequestResponse::HideWindow
            }
        });
    }
    start_wizard_watcher(core.clone(), reopen.clone(), hub_open.clone());
    push_status_snapshot(&core, &wizard.global::<BridgeState>());
    wizard.show().expect("show setup wizard");
    println!("[bridge] running — press Ctrl+C to quit");
    slint::run_event_loop_until_quit().expect("bridge event loop failed");
    core.shutdown();
}
/// Reopenable handle to the wizard window: a weak ref plus the open flag the
/// watcher and close-handler coordinate through.
#[derive(Clone)]
struct WizardHandle {
    weak: slint::Weak<WizardWindow>,
    open: std::rc::Rc<std::cell::Cell<bool>>,
}
/// Finishes the wizard exactly once: marks setup done, opens the hub on first
/// completion, and hides the wizard. Re-entrant calls are no-ops.
fn advance_from_wizard(
    w: &WizardWindow,
    core: &Arc<AppCore>,
    reopen: &WizardHandle,
    hub_open: &std::rc::Rc<std::cell::Cell<bool>>,
) {
    if reopen.open.replace(false) {
        bridge_core::paths::mark_setup_done();
        if !hub_open.replace(true) {
            eprintln!("[bridge] setup done — opening hub…");
            open_main(core, reopen);
        }
        let _ = w.hide();
        eprintln!("[bridge] hub shown");
    }
}
/// Copies the shared status snapshot into any window's BridgeState. The
/// wizard watcher and the hub poller both call this, so their status pills
/// read the same core state and refresh on the same cadence.
fn push_status_snapshot(core: &AppCore, state: &BridgeState) -> core::StatusSnapshot {
    core.refresh_driver_present();
    let snap = core.status();
    state.set_driver_connected(snap.driver_connected);
    state.set_driver_present(snap.driver_present);
    state.set_install_busy(snap.install_busy);
    state.set_install_note(snap.install_note.clone().into());
    state.set_install_progress(snap.install_progress);
    state.set_steamvr_note(snap.steamvr_note.clone().into());
    state.set_steamvr_running(snap.steamvr_running);
    state.set_phone_connected(snap.phone_connected);
    state.set_phone_ip(snap.phone_ip.clone().into());
    snap
}
/// 50ms wizard refresher: uses the same snapshot source as the hub and
/// auto-advances when the phone connects on the final step. Leaked on purpose:
/// it lives as long as the event loop.
fn start_wizard_watcher(core: Arc<AppCore>, reopen: WizardHandle, hub_open: std::rc::Rc<std::cell::Cell<bool>>) {
    let timer = slint::Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        if !reopen.open.get() {
            return;
        }
        let Some(w) = reopen.weak.upgrade() else {
            reopen.open.set(false);
            return;
        };
        let global = w.global::<BridgeState>();
        let snap = push_status_snapshot(&core, &global);
        if snap.phone_connected && global.get_wizard_step() == 3 {
            advance_from_wizard(&w, &core, &reopen, &hub_open);
        }
    });
    Box::leak(Box::new(timer));
}
/// Builds and shows the main hub window: stamps the version, restores UI
/// preferences, wires all callbacks, and starts the state pollers. Leaked like
/// the watcher: the window outlives this call.
fn open_main(core: &Arc<AppCore>, reopen: &WizardHandle) {
    let prefs = bridge_core::paths::load_ui_preferences();
    let ui = MainWindow::new().expect("failed to build the bridge UI");
    // Human-facing build identity: the bare commit number (or "dev"), not the
    // Cargo package version, which is a tool-required placeholder.
    ui.global::<BridgeState>()
        .set_app_version(bridge_core::driver_install::BUILD_COUNT.into());
    ui.global::<BridgeState>()
        .set_theme_name(prefs.theme.as_str().into());
    ui.global::<BridgeState>()
        .set_language(prefs.language.as_str().into());
    ui.global::<BridgeState>().set_audio_playback_enabled(core.audio_playback_enabled());
    wire_callbacks(core, &ui, reopen);
    start_state_poller(core.clone(), ui.as_weak());
    ui.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    ui.show().expect("show bridge UI");
    Box::leak(Box::new(ui));
}
/// Connects every hub callback to the core: wizard reopen, driver install,
/// stream settings apply, hand-tracking toggles, model retune, and
/// persisted theme/language preferences. One closure per callback.
fn wire_callbacks(core: &std::sync::Arc<AppCore>, ui: &MainWindow, reopen: &WizardHandle) {
    {
        let core = Arc::clone(core);
        let ui_weak = ui.as_weak();
        ui.global::<BridgeState>().on_set_audio_playback(move |enabled| {
            match core.set_audio_playback_enabled(enabled) {
                Ok(()) => if let Some(ui) = ui_weak.upgrade() {
                    ui.global::<BridgeState>().set_audio_playback_enabled(enabled);
                },
                Err(err) => core.push_log(format!("audio settings could not be saved: {err}")),
            }
        });
    }
    // Restart-required modal: record the dismissal (Slint already hid it) so
    // the current pending episode stays quiet. SteamVR launch is wired for
    // the main window as well as the wizard (the preview's "Launch SteamVR"
    // action uses it).
    {
        let ui_weak = ui.as_weak();
        ui.global::<BridgeState>().on_dismiss_restart_modal(move || {
            RESTART_MODAL.with(|m| m.borrow_mut().dismiss());
            if let Some(u) = ui_weak.upgrade() {
                u.global::<BridgeState>().set_restart_modal_open(false);
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_open_steamvr(move || {
            core.start_steamvr();
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_dismiss_steamvr_running(move || {
            core.clear_steamvr_running();
        });
    }
    // Typed resolution values: Slint cannot parse strings, so the UI
    // routes every parse/snap/clamp through this pure callback.
    ui.global::<BridgeState>().on_snap_dim(|text, num, den, min, max, step| {
        // Slint floats are f32 in generated code; snap_dim works in f64.
        match core::snap_dim(
            text.as_str(),
            num.as_str(),
            den.as_str(),
            min as f64,
            max as f64,
            step as f64,
        ) {
            Some(v) => slint::SharedString::from(v.to_string()),
            None => slint::SharedString::default(),
        }
    });
    {
        let ui_weak = ui.as_weak();
        let wiz_handle = reopen.clone();
        ui.global::<BridgeState>().on_set_theme(move |theme| {
            let norm = bridge_core::paths::normalize_theme(theme.as_str());
            let mut prefs = bridge_core::paths::load_ui_preferences();
            prefs.theme = norm.to_string();
            let _ = bridge_core::paths::save_ui_preferences(&prefs);
            if let Some(u) = ui_weak.upgrade() {
                u.global::<BridgeState>().set_theme_name(norm.into());
            }
            if let Some(w) = wiz_handle.weak.upgrade() {
                w.global::<BridgeState>().set_theme_name(norm.into());
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let wiz_handle = reopen.clone();
        ui.global::<BridgeState>().on_set_language(move |lang| {
            let norm = bridge_core::paths::normalize_language(lang.as_str());
            let mut prefs = bridge_core::paths::load_ui_preferences();
            prefs.language = norm.to_string();
            let _ = bridge_core::paths::save_ui_preferences(&prefs);
            if let Some(u) = ui_weak.upgrade() {
                u.global::<BridgeState>().set_language(norm.into());
            }
            if let Some(w) = wiz_handle.weak.upgrade() {
                w.global::<BridgeState>().set_language(norm.into());
            }
        });
    }
    {
        let handle = reopen.clone();
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_reopen_wizard(move |step| {
            if let Some(w) = handle.weak.upgrade() {
                let prefs = bridge_core::paths::load_ui_preferences();
                w.global::<BridgeState>()
                    .set_theme_name(prefs.theme.as_str().into());
                w.global::<BridgeState>()
                    .set_language(prefs.language.as_str().into());
                w.global::<BridgeState>().set_wizard_step(step);
                push_status_snapshot(&core, &w.global::<BridgeState>());
                handle.open.set(true);
                let _ = w.show();
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_install_driver(move || {
            core.install_driver();
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>()
            .on_apply_settings(move |width, height, fps, bitrate, encoder_index| {
                let encoder = EncoderChoice::from(encoder_index);
                core.apply_settings(width, height, fps, bitrate, encoder.as_str());
                let snap = core.status();
                if snap.settings_status == "ready" {
                    core.settings_set_text("stream.width", &width.to_string());
                    core.settings_set_text("stream.height", &height.to_string());
                    core.settings_set_text("stream.fps", &fps.to_string());
                    core.settings_set_text("stream.bitrate_kbps", &(bitrate * 1000).to_string());
                }
            });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_hand_toggled(move |enabled| {
            core.set_hand_enabled(enabled);
            if core.status().settings_status == "ready" {
                core.settings_set_text("hands.enabled", if enabled { "on" } else { "off" });
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>()
            .on_overlay_toggled(move |enabled| {
                core.set_hand_overlay(enabled);
            });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>()
            .on_apply_hand_model(move |det, pres, track| {
                core.apply_hand_model(det, pres, track);
            });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_settings_edit(move |id, value| {
            core.settings_set_text(id.as_str(), value.as_str());
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_settings_reset(move || {
            core.settings_reset();
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>()
            .on_settings_preset(move |name| {
                core.settings_preset(name.as_str());
            });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_settings_export_profile(move || {
            let core = core.clone();
            std::thread::spawn(move || {
                let path = settings_profile_path();
                match core.settings_export_profile() {
                    Ok(profile) => {
                        let text = serde_json::to_string_pretty(&profile).unwrap_or_else(|_| "{}".into());
                        match std::fs::write(&path, text) {
                            Ok(()) => {
                                core.note_settings_info(
                                    "export",
                                    format!("profile exported to {}", path.display()),
                                );
                                core.push_log(format!("[settings] profile exported to {}", path.display()));
                            }
                            Err(e) => {
                                core.push_log(format!("[settings] profile export failed: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        core.push_log(format!("[settings] profile export failed: {e}"));
                    }
                }
            });
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_settings_import_profile(move || {
            let core = core.clone();
            std::thread::spawn(move || {
                let path = settings_profile_path();
                let text = match std::fs::read_to_string(&path) {
                    Ok(t) => t,
                    Err(e) => {
                        core.push_log(format!("[settings] profile import failed: {} ({e})", path.display()));
                        return;
                    }
                };
                let profile: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(p) => p,
                    Err(e) => {
                        core.push_log(format!("[settings] profile import failed: not JSON ({e})"));
                        return;
                    }
                };
                match core.settings_import_profile(profile) {
                    Ok(()) => {
                        core.note_settings_info("import", format!("profile imported from {}", path.display()));
                        core.push_log(format!("[settings] profile imported from {}", path.display()));
                    }
                    Err(e) => {
                        core.push_log(format!("[settings] profile import failed: {e}"));
                    }
                }
            });
        });
    }
    // ---- Controls tab: gesture store callbacks --------------------------
    // Bridge-side persistence only: nothing here reaches the driver.
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>()
            .on_row_summary(move |hand, target, _gen| {
                slint::SharedString::from(core.gesture_summary(hand, target))
            });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>()
            .on_row_bound(move |hand, target| core.gesture_bound(hand, target));
    }
    ui.global::<BridgeState>()
        .on_target_part(move |target| gestures::GestureStore::target_part(target));
    ui.global::<BridgeState>()
        .on_target_name(move |target| slint::SharedString::from(gestures::GestureStore::target_name(target)));
    {
        let core = std::sync::Arc::clone(core);
        let ui_weak = ui.as_weak();
        ui.global::<BridgeState>()
            .on_select_gesture_target(move |hand, target| {
                let (kinds, threshes) = core.gesture_binding(hand, target);
                if let Some(u) = ui_weak.upgrade() {
                    let s = u.global::<BridgeState>();
                    s.set_sel_hand(hand);
                    s.set_sel_target(target);
                    s.set_sel_c0_kind(kinds[0]);
                    s.set_sel_c0_thresh(threshes[0]);
                    s.set_sel_c1_kind(kinds[1]);
                    s.set_sel_c1_thresh(threshes[1]);
                    s.set_sel_c2_kind(kinds[2]);
                    s.set_sel_c2_thresh(threshes[2]);
                    s.set_sel_c3_kind(kinds[3]);
                    s.set_sel_c3_thresh(threshes[3]);
                    s.set_sel_alt_kind(kinds[4]);
                    s.set_sel_alt_thresh(threshes[4]);
                    s.set_editor_open(true);
                }
            });
    }
    {
        let core = std::sync::Arc::clone(core);
        let ui_weak = ui.as_weak();
        ui.global::<BridgeState>().on_set_gesture_target(
            move |c0k, c0t, c1k, c1t, c2k, c2t, c3k, c3t, ak, at| {
                if let Some(u) = ui_weak.upgrade() {
                    let s = u.global::<BridgeState>();
                    core.gesture_set(
                        s.get_sel_hand(),
                        s.get_sel_target(),
                        [c0k, c1k, c2k, c3k, ak],
                        [c0t, c1t, c2t, c3t, at],
                    );
                    s.set_gesture_generation(s.get_gesture_generation() + 1);
                    s.set_controls_applied(false);
                }
            },
        );
    }
    {
        let core = std::sync::Arc::clone(core);
        let ui_weak = ui.as_weak();
        ui.global::<BridgeState>().on_mirror_gestures(move |on| {
            core.gesture_set_mirror(on);
            if let Some(u) = ui_weak.upgrade() {
                let s = u.global::<BridgeState>();
                s.set_gesture_generation(s.get_gesture_generation() + 1);
                s.set_controls_applied(false);
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        let ui_weak = ui.as_weak();
        ui.global::<BridgeState>().on_reset_gestures(move || {
            core.gesture_reset();
            if let Some(u) = ui_weak.upgrade() {
                let s = u.global::<BridgeState>();
                s.set_gesture_generation(s.get_gesture_generation() + 1);
                s.set_controls_applied(false);
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        let ui_weak = ui.as_weak();
        ui.global::<BridgeState>().on_apply_controls(move || {
            if let Some(u) = ui_weak.upgrade() {
                let s = u.global::<BridgeState>();
                match core.gesture_persist(s.get_input_mode(), s.get_gesture_mirror()) {
                    Ok(()) => s.set_controls_applied(true),
                    Err(e) => core.push_log(format!("gestures: save failed ({e})")),
                }
            }
        });
    }
    seed_staged_ui(ui, core);
}

/// Shared hand-off file for the profile export/import buttons (REST covers
/// real flows; the buttons give the rough UI a working path without a file
/// dialog).
fn settings_profile_path() -> std::path::PathBuf {
    std::env::temp_dir().join("cbpp-driver-profile.json")
}

/// One-time seed for every value the user edits. The 50ms poller must not write these
/// or the control under the cursor snaps back to the applied value mid-edit.
fn seed_staged_ui(ui: &MainWindow, core: &AppCore) {
    let state = ui.global::<BridgeState>();
    let snap = core.status();
    state.set_hand_det(snap.hand_min_detection);
    state.set_hand_pres(snap.hand_min_presence);
    state.set_hand_track(snap.hand_min_tracking);
    // Controls tab: persisted gesture store → UI (loaded state = applied).
    let (input_mode, mirror) = core.gesture_seed();
    state.set_input_mode(input_mode);
    state.set_gesture_mirror(mirror);
    state.set_controls_applied(true);
}
/// Starts the two hub pollers: a 50ms fast loop for stats/preview frames and
/// a 1s slow loop for the log view plus driver presence. Both leaked timers.
fn start_state_poller(core: Arc<AppCore>, weak: slint::Weak<MainWindow>) {
    let fast = Timer::default();
    {
        let weak = weak.clone();
        let fast_core = core.clone();
        fast.start(TimerMode::Repeated, Duration::from_millis(50), move || {
            poll_stats(&fast_core, &weak);
        });
    }
    Box::leak(Box::new(fast));
    let slow = Timer::default();
    {
        let weak = weak.clone();
        let slow_core = core.clone();
        slow.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let Some(ui) = weak.upgrade() else { return };
            slow_core.refresh_driver_present();
            ui.global::<BridgeState>()
                .set_log_text(slow_core.logs(200).join("\n").into());
            push_settings_snapshot(&slow_core, &ui.global::<BridgeState>());
            let health = slow_core.status().network_health;
            let state = ui.global::<BridgeState>();
            state.set_network_fresh(health.fresh);
            state.set_network_fps_latest(health.fps_latest.unwrap_or(0.0));
            state.set_network_fps_min(health.fps_min.unwrap_or(0.0));
            state.set_network_fps_max(health.fps_max.unwrap_or(0.0));
            state.set_network_stalls(health.stalls_in_window.min(i32::MAX as u64) as i32);
            state.set_network_fps_history(slint::ModelRc::new(slint::VecModel::from(health.fps_history)));
        });
    }
    Box::leak(Box::new(slow));
}
/// One fast-poll tick: copies the whole status snapshot into the hub UI and
/// swaps in fresh preview/camera frames when the core has them.
fn poll_stats(core: &Arc<AppCore>, weak: &slint::Weak<MainWindow>) {
    let Some(ui) = weak.upgrade() else { return };
    let global = ui.global::<BridgeState>();
    let snap = push_status_snapshot(core, &global);
    global.set_encoder_active(snap.encoder_active);
    global.set_encoder_name(snap.encoder_name.clone().into());
    global.set_stream_fps(snap.stream_fps);
    global.set_latency_ms(snap.latency_ms);
    global.set_packets_total(snap.packets_total.min(i32::MAX as u64) as i32);
    global.set_gyro_fps(snap.gyro_fps);
    global.set_hand_fps(snap.hand_fps);
    global.set_hands_detected(snap.hands_detected);
    global.set_preview_driver_fps(snap.preview_driver_fps);
    global.set_preview_bitrate_kbps(snap.preview_bitrate_kbps);
    global.set_preview_frames(snap.preview_frames.min(i32::MAX as u64) as i32);
    global.set_preview_drops(snap.preview_drops.min(i32::MAX as u64) as i32);
    global.set_camera_connected(snap.camera_connected);
    global.set_camera_fps(snap.camera_fps);
    global.set_hand_enabled(snap.hand_enabled);
    global.set_hand_overlay(snap.hand_overlay);
    // Staged form values are deliberately NOT written here. This loop runs every 50ms,
    // so anything it sets bounces straight back and the steppers/pills a user is
    // dragging snap to the applied value. They are seeded once at startup instead.
    global.set_net_decoded_fps(snap.net_decoded_fps);
    global.set_net_stalls(snap.net_stalls as i32);
    // Dashboard: runtime stream stats (effective rows → last UDP push → 0
    // offline). Guarded so the 50 ms poll only dirties the property on change.
    let (active_w, active_h, active_fps, active_kbps) = core::active_stream_stats(&snap);
    if global.get_active_width() != active_w {
        global.set_active_width(active_w);
    }
    if global.get_active_height() != active_h {
        global.set_active_height(active_h);
    }
    if global.get_active_fps() != active_fps {
        global.set_active_fps(active_fps);
    }
    if global.get_active_bitrate_kbps() != active_kbps {
        global.set_active_bitrate_kbps(active_kbps);
    }
    global.set_gyro_x(format!("{:.2}", snap.latest_gyro_x).into());
    global.set_gyro_y(format!("{:.2}", snap.latest_gyro_y).into());
    global.set_gyro_z(format!("{:.2}", snap.latest_gyro_z).into());
    global.set_accel_x(format!("{:.2}", snap.latest_accel_x).into());
    global.set_accel_y(format!("{:.2}", snap.latest_accel_y).into());
    global.set_accel_z(format!("{:.2}", snap.latest_accel_z).into());
    global.set_mag_x(format!("{:.2}", snap.latest_mag_x).into());
    global.set_mag_y(format!("{:.2}", snap.latest_mag_y).into());
    global.set_mag_z(format!("{:.2}", snap.latest_mag_z).into());
    if !snap.driver_connected && !snap.encoder_active {
        global.set_preview_has_frame(false);
    }
    if let Some(img) = core.take_preview_frame() {
        global.set_preview_frame(img);
        global.set_preview_has_frame(true);
    }
    if !snap.camera_connected {
        global.set_camera_has_frame(false);
    }
    if let Some(img) = core.take_camera_frame() {
        global.set_camera_frame(img);
        global.set_camera_has_frame(true);
    }
}

/// Copies the settings-plane snapshot into the UI: status machine, banners,
/// and the schema-driven rows. The rows model is only swapped when content
/// actually changed (fingerprint compare) so a user typing into a value box
/// is not reset by the 1s poll.
fn push_settings_snapshot(core: &AppCore, state: &BridgeState) {
    let snap = core.status();
    state.set_settings_status(snap.settings_status.as_str().into());
    state.set_settings_stale(snap.settings_stale);
    state.set_settings_error(snap.settings_error.clone().into());
    state.set_settings_restart_level(snap.settings_restart_level.clone().into());
    state.set_settings_recovered(snap.settings_recovered_from_corrupt);
    state.set_settings_driver_version(snap.settings_driver_version.clone().into());
    match &snap.settings_last_result {
        Some((_id, ok, text)) => {
            state.set_settings_last_ok(*ok);
            state.set_settings_last_note(text.clone().into());
        }
        None => {
            state.set_settings_last_ok(true);
            state.set_settings_last_note("".into());
        }
    }
    let mut fingerprint = String::new();
    let rows: Vec<SettingsRowModel> = snap
        .settings_rows
        .iter()
        .map(|r| {
            fingerprint.push_str(&r.id);
            fingerprint.push('\x1f');
            fingerprint.push_str(&r.value_text);
            fingerprint.push('\x1f');
            fingerprint.push_str(&r.effective_text);
            fingerprint.push(r.pending as u8 as char);
            fingerprint.push(r.editable as u8 as char);
            let options: Vec<SettingsOptionModel> = r
                .options
                .iter()
                .map(|o| SettingsOptionModel {
                    value: o.value.clone().into(),
                    supported: o.supported,
                    reason: o.reason.clone().into(),
                    current: o.value == r.value_text,
                })
                .collect();
            SettingsRowModel {
                id: r.id.clone().into(),
                label: r.label.clone().into(),
                label_pt_br: r.label_pt_br.clone().into(),
                description: r.description.clone().into(),
                description_pt_br: r.description_pt_br.clone().into(),
                kind: r.kind.clone().into(),
                value: r.value_text.clone().into(),
                effective: r.effective_text.clone().into(),
                pending: r.pending,
                editable: r.editable,
                read_only: r.read_only,
                apply_mode: r.apply_mode.clone().into(),
                restart_note: r.restart_note.clone().into(),
                depends_note: r.depends_note.clone().into(),
                min: r.min_text.clone().into(),
                max: r.max_text.clone().into(),
                step: r.step_text.clone().into(),
                options_note: r.options_note.clone().into(),
                options: slint::ModelRc::new(slint::VecModel::from(options)),
                // Slint struct floats are f32; the snapshot keeps f64.
                min_value: r.min_value as f32,
                max_value: r.max_value as f32,
                step_value: r.step_value as f32,
            }
        })
        .collect();
    if fingerprint != SETTINGS_FINGERPRINT.with(|f| f.borrow().clone()) {
        SETTINGS_FINGERPRINT.with(|f| *f.borrow_mut() = fingerprint.clone());
        state.set_settings_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
    }

    // Open the restart-required modal once per pending SteamVR-restart
    // episode (edge detection lives in RestartModal; see core.rs).
    let needs_steamvr_restart = snap.settings_restart_level == "steamvr"
        && snap
            .settings_rows
            .iter()
            .any(|r| r.pending && r.apply_mode == "steamvr_restart");
    let show_modal = RESTART_MODAL.with(|m| m.borrow_mut().update(needs_steamvr_restart));
    if state.get_restart_modal_open() != show_modal {
        state.set_restart_modal_open(show_modal);
    }
}
thread_local! {
    static SETTINGS_FINGERPRINT: std::cell::RefCell<String> = std::cell::RefCell::new(String::new());
    /// One restart-required modal per pending episode (see core::RestartModal).
    static RESTART_MODAL: std::cell::RefCell<core::RestartModal> =
        std::cell::RefCell::new(core::RestartModal::default());
}
