slint::include_modules!();
mod server;
use cardboard_bridge::{app, audio_settings, core, gestures, net};
use std::sync::Arc;
use std::time::{Duration, Instant};
use core::AppCore;
use net::EncoderChoice;
use slint::{Model, ModelRc, Timer, TimerMode, VecModel};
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
    wire_callbacks(core, &ui, reopen);
    start_state_poller(core.clone(), ui.as_weak());
    start_alert_popup(core.clone(), ui.as_weak());
    ui.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    ui.show().expect("show bridge UI");
    start_ui_scale_tracker(&ui);
    Box::leak(Box::new(ui));
}

/// Keeps the UI scale factor (the `BridgeState.ui-scale-factor` Slint global, which the
/// font sizes are bound to) in sync with the live window width so text scales
/// with the window instead of reflowing onto extra lines. Slint 1.17 cannot
/// derive a dimensionless ratio from `root.width` (no length/length division),
/// so the factor is computed here from the physical window size and the DPI
/// scale factor. The timer is leaked: it runs for the whole event loop.
fn start_ui_scale_tracker(ui: &MainWindow) {
    let weak = ui.as_weak();
    let timer = Box::leak(Box::new(slint::Timer::default()));
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(200),
        move || {
            let Some(ui) = weak.upgrade() else { return; };
            let window = ui.window();
            let scale = window.scale_factor();
            if scale > 0.0 {
                let logical_width = window.size().width as f32 / scale;
                let factor = (logical_width / 1180.0).clamp(0.82, 1.15);
                ui.global::<BridgeState>().set_ui_scale_factor(factor);
            }
        },
    );
}
/// Connects every hub callback to the core: wizard reopen, driver install,
/// stream settings apply, audio switches, hand-tracking toggles, model retune, and
/// persisted theme/language preferences. One closure per callback.
fn wire_callbacks(core: &std::sync::Arc<AppCore>, ui: &MainWindow, reopen: &WizardHandle) {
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
    // ---- Audio subsystem callbacks (persisted via audio_settings.rs) -----
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_audio_playback_toggled(move |enabled| {
            if let Err(e) = core.update_audio_settings(audio_settings::AudioPatch {
                playback_enabled: Some(enabled),
                ..Default::default()
            }) {
                core.push_log(format!("audio: {e}"));
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        let setup_core = core.clone();
        let weak = ui.as_weak();
        ui.global::<BridgeState>().on_open_virtual_mic_setup(move || open_virtual_mic_setup(&setup_core, &weak));
        ui.global::<BridgeState>().on_phone_mic_toggled(move |enabled| {
            // Opt-in only: this is the sole path that ever asks the phone to
            // request the RECORD_AUDIO permission (a bridge control datagram;
            // the dialog itself is Android's, shown in the app, not here).
            if let Err(e) = core.update_audio_settings(audio_settings::AudioPatch {
                phone_mic_enabled: Some(enabled),
                ..Default::default()
            }) {
                core.push_log(format!("audio: {e}"));
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        let weak = ui.as_weak();
        ui.global::<BridgeState>().on_audio_quality_set(move |quality| {
            let result = core.update_audio_settings(audio_settings::AudioPatch {
                quality: Some(quality.to_string()),
                ..Default::default()
            });
            report_audio_change(&core, &weak, result);
        });
    }
    {
        // Capture device: the id comes from the backend's own enumeration;
        // the backend re-validates it against the live list before saving.
        let core = std::sync::Arc::clone(core);
        let weak = ui.as_weak();
        ui.global::<BridgeState>().on_audio_output_set(move |id| {
            let result = core.update_audio_settings(audio_settings::AudioPatch {
                capture_endpoint: Some(id.to_string()),
                ..Default::default()
            });
            report_audio_change(&core, &weak, result);
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        let weak = ui.as_weak();
        ui.global::<BridgeState>().on_vbc_action(move |action| {
            let result = core.vbcable_action(action.as_str());
            if let Some(ui) = weak.upgrade() {
                let state = ui.global::<BridgeState>();
                push_vbcable_state(&core, &state);
                if let Err(e) = result {
                    state.set_vbc_detail(e.into());
                }
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_bandwidth_toggled(move |enabled| {
            if let Err(e) = core.update_audio_settings(audio_settings::AudioPatch {
                bandwidth_management: Some(enabled),
                ..Default::default()
            }) {
                core.push_log(format!("audio: {e}"));
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        ui.global::<BridgeState>().on_monitor_toggled(move |enabled| {
            if let Err(e) = core.update_audio_settings(audio_settings::AudioPatch {
                network_monitor: Some(enabled),
                ..Default::default()
            }) {
                core.push_log(format!("audio: {e}"));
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
            .on_apply_hand_model(move |det, pres, track, palm_every| {
                core.apply_hand_model(det, pres, track, palm_every);
            });
    }
    {
        let core = std::sync::Arc::clone(core);
        let weak = ui.as_weak();
        ui.global::<BridgeState>().on_settings_edit(move |id, value| {
            core.settings_set_text(id.as_str(), value.as_str());
            // Settings state must react now, not on the next 1 Hz tick
            // (pending/effective, restart level, status banner).
            if let Some(u) = weak.upgrade() {
                push_settings_snapshot(&core, &u.global::<BridgeState>());
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        let weak = ui.as_weak();
        ui.global::<BridgeState>().on_settings_reset(move || {
            core.settings_reset();
            if let Some(u) = weak.upgrade() {
                push_settings_snapshot(&core, &u.global::<BridgeState>());
            }
        });
    }
    {
        let core = std::sync::Arc::clone(core);
        let weak = ui.as_weak();
        ui.global::<BridgeState>()
            .on_settings_preset(move |name| {
                core.settings_preset(name.as_str());
                if let Some(u) = weak.upgrade() {
                    push_settings_snapshot(&core, &u.global::<BridgeState>());
                }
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
    // Shared live bindings; the camera evaluator and settings supervisor consume this store.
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
            .on_row_bound(move |hand, target, _generation| core.gesture_bound(hand, target));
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
                let options=core.input_options(hand,target);
                if let Some(u) = ui_weak.upgrade() {
                    let s = u.global::<BridgeState>();
                    s.set_sel_source(options.source);s.set_sel_hysteresis(options.hysteresis);
                    s.set_sel_debounce(options.debounce_ms as i32);s.set_sel_deadzone(options.deadzone);
                    s.set_sel_gain(options.gain);s.set_sel_edge(options.edge);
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
                    s.set_input_has_selection(true);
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
                match core.gesture_persist(s.get_gesture_mirror()) {
                    Ok(()) => s.set_controls_applied(true),
                    Err(e) => core.push_log(format!("gestures: save failed ({e})")),
                }
            }
        });
    }
    ui.global::<BridgeState>().on_source_kind(|s|s.parse::<i32>().unwrap_or(-1).clamp(-1,11));
    ui.global::<BridgeState>().on_cal_index(|s|s.parse::<i32>().unwrap_or(0).clamp(0,23));
    {
        let core=core.clone();
        ui.global::<BridgeState>().on_row_kind(move|h,t,_|core.input_ui().0.row_kind(h.clamp(0,1) as usize,t.clamp(0,24) as usize));
    }
    // Controller calibration (Controls tab, "Offsets & Calibration"). Every
    // mutation goes through AppCore::update_controller_calibration: validate,
    // atomic save, then publish in-memory; the UI is refreshed from the
    // committed copy by push_calibration_state on the next tick / immediately
    // here so a rejected edit never lingers on screen.
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_cal_remap_changed(move|idx| {
            let idx=(idx.clamp(0,23)) as usize;
            let result=core.update_controller_calibration(move|c| c.set_remap(idx));
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                s.set_cal_error(result.err().unwrap_or_default().into());
                push_calibration_state(&core,&s);
            }
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_cal_offset_changed(move|field,value| {
            let result=core.update_controller_calibration(move|c| {
                match field.as_str() {
                    "pos-x"|"pos-y"|"pos-z" => {
                        let mut p=c.position_offset;
                        let i=if field.as_str()=="pos-x"{0}else if field.as_str()=="pos-y"{1}else{2};
                        p[i]=(value as f32)/100.0;
                        c.set_position_offset(p)
                    }
                    "rot-x"|"rot-y"|"rot-z" => {
                        let mut r=c.rotation_offset_deg;
                        let i=if field.as_str()=="rot-x"{0}else if field.as_str()=="rot-y"{1}else{2};
                        r[i]=value as f32;
                        c.set_rotation_offset_deg(r)
                    }
                    other => Err(format!("unknown calibration field '{other}'")),
                }
            });
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                s.set_cal_error(result.err().unwrap_or_default().into());
                push_calibration_state(&core,&s);
            }
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_cal_reset(move|| {
            let result=core.update_controller_calibration(|c| { c.reset(); Ok(()) });
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                s.set_cal_error(result.err().unwrap_or_default().into());
                push_calibration_state(&core,&s);
            }
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_capabilities(move|c,f| {
            core.input_caps(c,f);
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                // Enabling Full locks the gesture-derived rows: close the
                // editor if the row being edited just became locked (its
                // binding is preserved and re-enables when Full turns off).
                if f {
                    let t=s.get_sel_target();
                    if !(t==12||t==13||t>=20) {s.set_editor_open(false);}
                }
                s.set_input_info_open(false);s.set_input_info_pinned(false);
                push_input_state(&core,&s);
            }
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_undo(move|| {
            core.input_undo();
            // The editor may be open on the row that just reverted: re-seed its
            // staged fields from the restored store, then refresh the page.
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                let (kinds,threshes)=core.gesture_binding(s.get_sel_hand(),s.get_sel_target());
                let options=core.input_options(s.get_sel_hand(),s.get_sel_target());
                s.set_sel_source(options.source);s.set_sel_hysteresis(options.hysteresis);
                s.set_sel_debounce(options.debounce_ms as i32);s.set_sel_deadzone(options.deadzone);
                s.set_sel_gain(options.gain);s.set_sel_edge(options.edge);
                s.set_sel_c0_kind(kinds[0]);s.set_sel_c0_thresh(threshes[0]);
                s.set_sel_c1_kind(kinds[1]);s.set_sel_c1_thresh(threshes[1]);
                s.set_sel_c2_kind(kinds[2]);s.set_sel_c2_thresh(threshes[2]);
                s.set_sel_c3_kind(kinds[3]);s.set_sel_c3_thresh(threshes[3]);
                s.set_sel_alt_kind(kinds[4]);s.set_sel_alt_thresh(threshes[4]);
                push_input_state(&core,&s);}
        });
    }
    register_pad_pure_callbacks(&ui);
    // ---- Controller Mode: pad page wiring --------------------------------
    // Every handler follows the same shape: mutate through AppCore (which owns
    // persistence), then push the rebuilt view models. No handler keeps its own
    // copy of the binding set.
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_set_controller_mode(move|mode| {
            // The mode is a driver setting like any other: the bridge pushes it
            // and the driver's hot-apply hook flips the selected variant. Hand
            // tracking is never touched by this: it is the other value of the
            // same enum.
            let name = cardboard_bridge::gamepad::index_to_mode(mode);
            core.settings_set_json_async("input.controller_mode", serde_json::json!(name));
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_hand_changed(move|hand| {
            core.pad_set_hand(hand);
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_select_device(move|key| {
            core.pad_select_device(key.to_string());
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_hover(move|kind,id,direction| {
            // Hover only repaints: the tooltip reads the region back through
            // `pad-region-for`, so the numbers it shows are the same ones the
            // tester drew, not a second computation.
            if kind < 0 { if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                s.set_pad_hover_kind(-1);s.set_pad_hover_id(-1);s.set_pad_hover_direction(0);} return; }
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                s.set_pad_hover_kind(kind);s.set_pad_hover_id(id);s.set_pad_hover_direction(direction);}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_listen_start(move|target| {
            core.pad_listen_start(target, true);
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_listen_accept(move|| {
            let _ = core.pad_listen_accept();
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_listen_cancel(move|| {
            core.pad_listen_cancel();
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_unbind_row(move|target| {
            let _ = core.pad_unbind(target);
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_reset_row(move|target| {
            let _ = core.pad_reset(target);
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_reset_all(move|| {
            let _ = core.pad_reset(-1);
            if let Some(u)=weak.upgrade(){push_pad_state(&core,&u.global::<BridgeState>());}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_row_options(move|target,mode,deadzone,invert,gain,curve| {
            // A shape edit never rebinds: the row keeps its physical source and
            // only the transform changes, so a user tuning a deadzone cannot
            // accidentally clear the binding.
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                let Some(binding)=core.pad_binding(target) else {return;};
                let _=core.pad_bind(target, binding.input,
                    if mode==1 {cardboard_bridge::gamepad::bindings::PadMode::Analog} else {cardboard_bridge::gamepad::bindings::PadMode::Digital},
                    deadzone, binding.threshold as i32, binding.hysteresis as i32, invert,
                    gain as i32,
                    cardboard_bridge::gamepad::ui_model::curve_from_index(curve), false);
                push_pad_state(&core,&s);}
        });
    }
    // ---- end Controller Mode wiring -------------------------------------

    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_preset_apply(move|name| {
            let (key,detail)=match core.input_preset_apply(name.as_str()) {
                Ok(())=>(1,name.to_string()),
                Err(e)=>(6,e),
            };
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();s.set_input_preset_status_key(key);s.set_input_preset_status_detail(detail.into());push_input_state(&core,&s);}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_preset_save_as(move|name| {
            let (key,detail)=match core.input_preset_save_as(name.as_str()) {
                Ok(())=>(2,name.trim().to_string()),
                Err(e)=>(6,e),
            };
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();s.set_input_preset_status_key(key);s.set_input_preset_status_detail(detail.into());push_input_state(&core,&s);}
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_preset_delete(move|| {
            let Some(u)=weak.upgrade() else {return};
            let s=u.global::<BridgeState>();
            let idx=s.get_input_preset_index();
            let name=if idx>=0 {s.get_input_preset_options().row_data(idx as usize).map(|c|c.id.to_string())}else{None};
            let (key,detail)=match name {
                Some(name)=>match core.input_preset_delete(&name) {
                    Ok(true)=>(3,name),
                    Ok(false)=>(6,"unknown preset".into()),
                    Err(e)=>(6,e),
                },
                None=>(6,if s.get_language()=="pt-BR" {"Selecione uma predefinição primeiro.".to_string()}else{"Select a preset first.".to_string()}),
            };
            s.set_input_preset_status_key(key);s.set_input_preset_status_detail(detail.into());
            push_input_state(&core,&s);
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_preset_export(move|| {
            let Some(u)=weak.upgrade() else {return};
            let s=u.global::<BridgeState>();
            let pt=s.get_language()=="pt-BR";
            let (key,detail)=match core.input_preset_export() {
                Ok((_,path))=>(4,format!("{} {path}",if pt {"Predefinições exportadas para"}else{"Presets exported to"})),
                Err(e)=>(6,e),
            };
            s.set_input_preset_status_key(key);s.set_input_preset_status_detail(detail.into());
            push_input_state(&core,&s);
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_preset_import(move|| {
            let Some(u)=weak.upgrade() else {return};
            let s=u.global::<BridgeState>();
            let pt=s.get_language()=="pt-BR";
            let (key,detail)=match core.input_preset_import() {
                Ok((imported,skipped))=>(5,if pt {format!("{imported} predefinições importadas · {skipped} ignoradas")}else{format!("{imported} presets imported · {skipped} skipped")}),
                Err(e)=>(6,e),
            };
            s.set_input_preset_status_key(key);s.set_input_preset_status_detail(detail.into());
            push_input_state(&core,&s);
        });
    }
    {
        let core=core.clone();let weak=ui.as_weak();
        ui.global::<BridgeState>().on_input_options(move|source,hyst,debounce,deadzone,gain,edge| {
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                core.input_set_options(s.get_sel_hand(),s.get_sel_target(),source,hyst,debounce,deadzone,gain,edge);
                s.set_gesture_generation(s.get_gesture_generation()+1);}
        });
    }
    {
        let weak=ui.as_weak();
        ui.global::<BridgeState>().on_diagram_select(move|hand,part| {
            if let Some(u)=weak.upgrade(){let s=u.global::<BridgeState>();
                // Structural Full-ownership: skeleton-locked rows (everything
                // except system 12/13 and curls 20..24) are skipped while
                // Full is active so the editor never opens on a locked row.
                let full=s.get_input_full();
                let rows:Vec<i32>=(0..25).filter(|&t|gestures::GestureStore::target_part(t)==part)
                    .filter(|&t|!full||(t==12||t==13||t>=20)).collect();
                let next=if s.get_sel_hand()==hand && s.get_input_has_selection() {
                    rows.iter().position(|&t|t==s.get_sel_target()).map(|i|rows[(i+1)%rows.len()])
                }else{None};
                if let Some(t)=next.or_else(||rows.first().copied()) {s.invoke_select_gesture_target(hand,t);s.set_editor_open(false);}
            }
        });
    }
    {
        let core=core.clone(); let weak=ui.as_weak();
        ui.global::<BridgeState>().on_joystick_options(move|c,r,d,s,h| {
            core.input_set_joystick(c,r,d,s,h);
            if let Some(u)=weak.upgrade() {push_input_state(&core,&u.global::<BridgeState>());}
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
    state.set_hand_palm_every(snap.hand_palm_every);
    // Audio switches are instant-apply (no staged edit): seed from the
    // persisted settings so a restart restores exactly what was saved.
    let audio = core.audio_settings();
    state.set_audio_playback_enabled(audio.playback_enabled);
    state.set_audio_quality(audio.quality.as_str().into());
    state.set_phone_mic_enabled(audio.phone_mic_enabled);
    state.set_bandwidth_management(audio.bandwidth_management);
    state.set_network_monitor(audio.network_monitor);
    push_audio_state(core, &state);
    // Controls tab: persisted gesture store → UI (loaded state = applied).
    push_input_state(core,&state);
    state.set_controls_applied(true);
}
/// Content equality for `ModelRc<f32>` pushes: `ModelRc`'s `PartialEq` is
/// pointer-based, so a freshly built `VecModel` is never equal to the one
/// already stored even when every row value is identical. `push_input_state`
/// runs every 50 ms — without this guard each tick would re-Set the property,
/// dirtying every indexed binding. f32 `==` means a NaN row always re-sets
/// (same as today's unconditional set).
fn same_floats(current: &ModelRc<f32>, next: &[f32]) -> bool {
    current.row_count() == next.len()
        && (0..next.len()).all(|i| current.row_data(i) == Some(next[i]))
}

/// Content equality for `ModelRc<ChoiceItem>` pushes — same pointer-vs-content
/// rule as [`same_floats`], comparing every field the UI renders. This is the
/// Failure B guard: re-Setting an identical model each tick is pointer-unequal,
/// so open Dropdown popups wipe and recreate all row instances mid-click and
/// the in-flight mouse grab dies with the old TouchArea (click never emits
/// `picked`).
fn same_choices(current: &ModelRc<ChoiceItem>, next: &[ChoiceItem]) -> bool {
    current.row_count() == next.len()
        && (0..next.len()).all(|i| {
            current
                .row_data(i)
                .map(|row| {
                    row.id == next[i].id
                        && row.label == next[i].label
                        && row.detail == next[i].detail
                        && row.enabled == next[i].enabled
                })
                .unwrap_or(false)
        })
}

/// Content equality for the `[string]` bins inside a chart series — same
/// pointer-vs-content rule as [`same_floats`], one level of the deep
/// [`same_charts`] compare. Both sides are nested `ModelRc`s (the bins
/// already live inside a `ChartSeries` row), so they compare by row count
/// and per-row content, never by Rc identity.
fn same_strings(current: &ModelRc<slint::SharedString>, next: &ModelRc<slint::SharedString>) -> bool {
    current.row_count() == next.row_count()
        && (0..next.row_count()).all(|i| current.row_data(i) == next.row_data(i))
}

/// Content equality for one chart's `[ChartSeries]` rows (legend, path,
/// latest value, hover bins). Nested models on both sides: the current row
/// comes from the live model, the candidate from the new `ChartData`.
fn same_series(current: &ModelRc<ChartSeries>, next: &ModelRc<ChartSeries>) -> bool {
    current.row_count() == next.row_count()
        && (0..next.row_count()).all(|i| {
            match (current.row_data(i), next.row_data(i)) {
                (Some(a), Some(b)) => {
                    a.key == b.key
                        && a.tone == b.tone
                        && a.commands == b.commands
                        && a.latest == b.latest
                        && same_strings(&a.values, &b.values)
                }
                _ => false,
            }
        })
}

/// Content equality for `ModelRc<ChartData>` pushes — the 1 Hz
/// `push_audio_state` charts have the same pointer-vs-content problem as
/// `push_input_state`'s models (a fresh `Rc<VecModel>` per tick is
/// pointer-unequal, so an unconditional set dirties the property every
/// second). Nested series and bins compare by value, not by Rc identity.
fn same_charts(current: &ModelRc<ChartData>, next: &[ChartData]) -> bool {
    current.row_count() == next.len()
        && (0..next.len()).all(|i| {
            current
                .row_data(i)
                .map(|row| {
                    row.key == next[i].key
                        && row.y_max_label == next[i].y_max_label
                        && row.y_mid_label == next[i].y_mid_label
                        && row.empty == next[i].empty
                        && same_series(&row.series, &next[i].series)
                })
                .unwrap_or(false)
        })
}

/// Pushes the controller mount calibration into the Controls tab. The remap
/// dropdown model is content-compared (24 static labels) like every other
/// model here; scalars re-set unconditionally. Position values cross the
/// bridge as meters and are shown as centimeters rounded to whole cm;
/// rotations cross as degrees.
fn push_calibration_state(core: &AppCore, state: &BridgeState) {
    use cardboard_bridge::controller_calibration as cal;
    let c = core.controller_calibration_ui();
    let options: Vec<ChoiceItem> = (0..cal::REMAP_COUNT)
        .map(|i| ChoiceItem {
            id: i.to_string().into(),
            label: cal::remap_label(i).into(),
            detail: "".into(),
            enabled: true,
        })
        .collect();
    if !same_choices(&state.get_cal_remap_options(), &options) {
        state.set_cal_remap_options(ModelRc::new(VecModel::from(options)));
    }
    state.set_cal_remap(c.remap as i32);
    state.set_cal_pos_x((c.position_offset[0] * 100.0).round() as i32);
    state.set_cal_pos_y((c.position_offset[1] * 100.0).round() as i32);
    state.set_cal_pos_z((c.position_offset[2] * 100.0).round() as i32);
    state.set_cal_rot_x(c.rotation_offset_deg[0].round() as i32);
    state.set_cal_rot_y(c.rotation_offset_deg[1].round() as i32);
    state.set_cal_rot_z(c.rotation_offset_deg[2].round() as i32);
}

fn push_input_state(core:&AppCore,state:&BridgeState) {
    let (store,live,error,tracked,undo)=core.input_ui();
    // Store is authoritative after a synchronous editor callback. Re-seed an
    // open editor on profile/undo/REST changes as well as explicit row selection.
    if state.get_input_has_selection() {
        let (k, t) = store.binding_kinds(state.get_sel_hand(), state.get_sel_target());
        let b = store.bindings[state.get_sel_hand().clamp(0,1) as usize][state.get_sel_target().clamp(0,24) as usize];
        state.set_sel_source(b.source); state.set_sel_hysteresis(b.hysteresis);
        state.set_sel_debounce(b.debounce_ms as i32); state.set_sel_deadzone(b.deadzone);
        state.set_sel_gain(b.gain); state.set_sel_edge(b.edge);
        state.set_sel_c0_kind(k[0]); state.set_sel_c0_thresh(t[0]);
        state.set_sel_c1_kind(k[1]); state.set_sel_c1_thresh(t[1]);
        state.set_sel_c2_kind(k[2]); state.set_sel_c2_thresh(t[2]);
        state.set_sel_c3_kind(k[3]); state.set_sel_c3_thresh(t[3]);
        state.set_sel_alt_kind(k[4]); state.set_sel_alt_thresh(t[4]);
    }
    state.set_joystick_clutch(store.joystick.clutch);
    state.set_joystick_radius(store.joystick.radius_pct);
    state.set_joystick_deadzone(store.joystick.deadzone_pct);
    state.set_joystick_smoothing(store.joystick.smoothing_ms as i32);
    state.set_joystick_hold(store.joystick.hold_ms as i32);
    state.set_input_capacitive(store.capacitive);state.set_input_full(store.full);
    state.set_gesture_mirror(store.mirror);state.set_input_conflict(store.conflict());
    state.set_input_error(error.into());state.set_input_tracked(tracked);state.set_input_can_undo(undo);
    // Models below are content-compared before set: a fresh Rc<VecModel> per
    // tick is pointer-unequal, so an unconditional set would dirty the
    // property every 50 ms and make open Dropdown popups destroy + rebuild
    // their rows mid-click (INPUT_REDESIGN_FOLLOWUP.md, Failure B).
    if !same_floats(&state.get_input_live(),&live) {
        state.set_input_live(std::rc::Rc::new(slint::VecModel::from(live)).into());
    }
    let sources:Vec<ChoiceItem>=(-1..12).map(|i|ChoiceItem{id:i.to_string().into(),label:"".into(),detail:"".into(),enabled:true}).collect();
    if !same_choices(&state.get_input_sources(),&sources) {
        state.set_input_sources(std::rc::Rc::new(slint::VecModel::from(sources)).into());
    }
    let (presets,current)=core.input_presets_ui();
    let options:Vec<ChoiceItem>=presets.iter().map(|(n,builtin)|ChoiceItem{id:n.clone().into(),label:"".into(),detail:(if *builtin {"builtin"}else{"custom"}).into(),enabled:true}).collect();
    if !same_choices(&state.get_input_preset_options(),&options) {
        state.set_input_preset_options(std::rc::Rc::new(slint::VecModel::from(options)).into());
    }
    state.set_input_preset_index(presets.iter().position(|(n,_)|*n==current).map(|i|i as i32).unwrap_or(-1));
    state.set_input_preset_current_builtin(presets.iter().find(|(n,_)|*n==current).map(|(_,b)|*b).unwrap_or(true));
    state.set_gesture_generation(state.get_gesture_generation()+1);
    push_calibration_state(core, state);
}
/// Pushes the Controller Mode view models. Rebuilt from `AppCore` on every
/// tick so the page never holds a stale copy of the binding set; the models are
/// content-compared before `set`, because a fresh `Rc<VecModel>` per tick is
/// pointer-unequal and would destroy an open Dropdown popup mid-click.
fn push_pad_state(core:&AppCore, state:&BridgeState) {
    let (mode, page, hand, listen) = core.pad_page_ui();
    state.set_input_controller_mode(mode);
    state.set_pad_hand(hand);
    state.set_pad_connected(page.has_device);
    state.set_pad_family(page.family);
    state.set_pad_active_name(page.active_name.clone().into());
    state.set_pad_active_key(page.active_key.clone().into());
    state.set_pad_listening(listen);
    state.set_pad_listen_target(page.listen_target);
    // A code, not a sentence: the page picks the localised wording.
    state.set_pad_listen_state(page.listen_state);
    state.set_pad_notice(page.notice);

    let devices:Vec<PadDeviceItem>=page.devices.iter().map(|d|PadDeviceItem{
        key:d.list_key.clone().into(),name:d.name.clone().into(),family:d.family,
        connection:d.connection,source:d.source,connected:d.connected,active:d.active,
        button_count:d.button_count,axis_count:d.axis_count,has_dpad:d.has_dpad,
        has_triggers:d.has_triggers}).collect();
    let current = state.get_pad_devices();
    let current: Vec<PadDeviceItem> = current.iter().collect();
    if !same_pad_devices(&current,&devices) {
        state.set_pad_devices(std::rc::Rc::new(slint::VecModel::from(devices)).into());
    }
    let regions:Vec<PadRegionItem>=page.regions.iter().map(|r|PadRegionItem{
        input_kind:r.input_kind,input_id:r.input_id,direction:r.direction,
        x:r.x,y:r.y,w:r.w,h:r.h,travel:r.travel,label:r.label.clone().into(),
        bound_rows:r.bound_rows,value:r.value,active:r.active,selected:r.selected}).collect();
    let current = state.get_pad_regions();
    let current: Vec<PadRegionItem> = current.iter().collect();
    if !same_pad_regions(&current,&regions) {
        state.set_pad_regions(std::rc::Rc::new(slint::VecModel::from(regions)).into());
    }
    let rows:Vec<PadRowItem>=page.rows.iter().map(|r|PadRowItem{
        target:r.target,output:r.output,source_kind:r.source_kind,source_id:r.source_id,
        direction:r.direction,mode:r.mode,deadzone:r.deadzone,threshold:r.threshold,
        hysteresis:r.hysteresis,invert:r.invert,gain:r.gain,curve:r.curve,value:r.value,
        label:r.label.clone().into(),target_label:r.target_label.clone().into(),bound:r.bound})
        .collect();
    let current = state.get_pad_rows();
    let current: Vec<PadRowItem> = current.iter().collect();
    if !same_pad_rows(&current,&rows) {
        state.set_pad_rows(std::rc::Rc::new(slint::VecModel::from(rows)).into());
    }
    let cleared:Vec<i32>=page.cleared_rows.clone();
    if state.get_pad_cleared_rows().iter().collect::<Vec<i32>>() != cleared {
        state.set_pad_cleared_rows(std::rc::Rc::new(slint::VecModel::from(cleared)).into());
    }
    let conflicts:Vec<i32>=page.conflict_targets.clone();
    if state.get_pad_conflict_targets().iter().collect::<Vec<i32>>() != conflicts {
        state.set_pad_conflict_targets(std::rc::Rc::new(slint::VecModel::from(conflicts)).into());
    }
}

/// Registers the pure (side-effect-free) gamepad callbacks. They read the
/// already-pushed models rather than the engine, because they run inside the
/// layout pass and must not take the state lock there.
fn register_pad_pure_callbacks(ui:&MainWindow) {
    {
        // Reads the shared model instead of the engine: the pure callback runs
        // every frame and must not take the state lock.
        let ui_weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_region_for(move|kind,id| {
            let _=kind;_=id;
            if let Some(u)=ui_weak.upgrade(){let s=u.global::<BridgeState>();
                if let Some(r)=s.get_pad_regions().iter().find(|r|r.input_kind==kind&&r.input_id==id){
                    return r.clone();
                }
            }
            PadRegionItem{input_kind:kind,input_id:id,direction:0,x:0.0,y:0.0,w:0.0,h:0.0,
                travel:0.0,label:"".into(),bound_rows:0,value:0.0,active:false,selected:false}
        });
    }
    {
        let ui_weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_row_for(move|target| {
            if let Some(u)=ui_weak.upgrade(){let s=u.global::<BridgeState>();
                if let Some(r)=s.get_pad_rows().iter().find(|r|r.target==target){
                    return r.clone();
                }
            }
            PadRowItem{target,output:-1,source_kind:-1,source_id:-1,direction:0,mode:0,
                deadzone:0,threshold:0,hysteresis:0,invert:false,gain:100,curve:0,value:0.0,
                label:"".into(),target_label:"".into(),bound:false}
        });
    }
    {
        let ui_weak=ui.as_weak();
        ui.global::<BridgeState>().on_pad_conflict_target(move|target| {
            if let Some(u)=ui_weak.upgrade(){let s=u.global::<BridgeState>();
                return s.get_pad_conflict_targets().iter().any(|t|t==target);
            }
            false
        });
    }
}

fn same_pad_devices(a:&[PadDeviceItem],b:&[PadDeviceItem])->bool {
    a.len()==b.len()&&a.iter().zip(b).all(|(x,y)|x.key==y.key&&x.name==y.name
        &&x.family==y.family&&x.connection==y.connection&&x.source==y.source
        &&x.connected==y.connected&&x.active==y.active&&x.button_count==y.button_count
        &&x.axis_count==y.axis_count&&x.has_dpad==y.has_dpad&&x.has_triggers==y.has_triggers)
}
fn same_pad_regions(a:&[PadRegionItem],b:&[PadRegionItem])->bool {
    a.len()==b.len()&&a.iter().zip(b).all(|(x,y)|x.input_kind==y.input_kind
        &&x.input_id==y.input_id&&x.direction==y.direction&&x.x==y.x&&x.y==y.y
        &&x.w==y.w&&x.h==y.h&&x.label==y.label&&x.bound_rows==y.bound_rows
        &&x.value==y.value&&x.active==y.active&&x.selected==y.selected)
}
fn same_pad_rows(a:&[PadRowItem],b:&[PadRowItem])->bool {
    a.len()==b.len()&&a.iter().zip(b).all(|(x,y)|x.target==y.target
        &&x.source_kind==y.source_kind&&x.source_id==y.source_id&&x.direction==y.direction
        &&x.mode==y.mode&&x.deadzone==y.deadzone&&x.threshold==y.threshold
        &&x.hysteresis==y.hysteresis&&x.invert==y.invert&&x.gain==y.gain
        &&x.curve==y.curve&&x.label==y.label&&x.target_label==y.target_label
        &&x.bound==y.bound&&(x.value-y.value).abs()<0.005)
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
            if let Some(u)=weak.upgrade(){push_input_state(&fast_core,&u.global::<BridgeState>());}
            // The tester and the row list need the live values, so the pad page
            // rides the same 50 ms tick as the gesture page.
            if let Some(u)=weak.upgrade(){push_pad_state(&fast_core,&u.global::<BridgeState>());}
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
            push_audio_state(&slow_core, &ui.global::<BridgeState>());
        });
    }
    Box::leak(Box::new(slow));
}

/// Copies audio subsystem state into the hub at 1 Hz: switch positions (the
/// single source of truth is the persisted settings), device choices,
/// capture/backend status, the VB-CABLE tutorial state and the network
/// charts. Models below are content-compared before set (Failure B class:
/// a fresh Rc<VecModel> per tick is pointer-unequal, so an unconditional
/// set would dirty the property every second); scalars re-set free.
fn push_audio_state(core: &AppCore, state: &BridgeState) {
    use cardboard_bridge::ui_model;
    let audio = core.audio_settings();
    state.set_audio_playback_enabled(audio.playback_enabled);
    state.set_audio_quality(audio.quality.as_str().into());
    state.set_phone_mic_enabled(audio.phone_mic_enabled);
    state.set_bandwidth_management(audio.bandwidth_management);
    state.set_network_monitor(audio.network_monitor);
    let (qualities, q_idx) = ui_model::quality_choices(audio.quality.as_str());
    let quality_opts = choice_items(qualities);
    if !same_choices(&state.get_audio_quality_options(), &quality_opts) {
        state.set_audio_quality_options(ModelRc::new(VecModel::from(quality_opts)));
    }
    state.set_audio_quality_index(q_idx);

    let dev = core.audio_ui();
    let (outputs, o_idx, missing) = ui_model::output_choices(&dev.outputs, &dev.capture_endpoint);
    let output_opts = choice_items(outputs);
    if !same_choices(&state.get_audio_outputs(), &output_opts) {
        state.set_audio_outputs(ModelRc::new(VecModel::from(output_opts)));
    }
    state.set_audio_output_index(o_idx);
    state.set_audio_output_missing(missing);
    state.set_audio_outputs_error(dev.outputs_error.clone().into());
    state.set_audio_capture_name(ui_model::capture_line(&dev.capture).into());
    state.set_audio_capture_error(dev.capture.error.clone().into());
    state.set_audio_capture_backend(dev.capture.backend.into());
    state.set_audio_bitrate_applied_kbps((dev.capture.bitrate_applied_bps / 1000) as i32);
    state.set_mic_backend(dev.mic_backend.backend.into());
    state.set_mic_backend_available(dev.mic_backend.available);
    state.set_mic_backend_detail(dev.mic_backend.detail.clone().into());

    let snap = core.status();
    state.set_audio_stream_active(snap.audio_stream_active);
    state.set_mic_stream_active(snap.mic_stream_active);
    state.set_phone_mic_state(i32::from(snap.phone_mic_state));
    state.set_phone_mic_note(snap.phone_mic_detail.clone().into());
    state.set_virtual_mic_name(snap.virtual_mic_name.clone().into());
    state.set_virtual_mic_setup_url(snap.virtual_mic_setup_url.clone().into());
    push_vbcable_state(core, state);

    let m = &snap.net_metrics;
    state.set_net_metrics_fresh(m.fresh);
    state.set_net_congested(m.congested);
    state.set_net_tx_now(ui_model::fmt_rate(m.total_tx_kbps).into());
    state.set_net_rx_now(ui_model::fmt_rate(m.total_rx_kbps).into());
    state.set_net_rtt_now(ui_model::fmt_ms(m.rtt_ms).into());
    state.set_net_jitter_now(ui_model::fmt_ms(m.rtt_jitter_ms).into());
    state.set_net_loss_now(ui_model::fmt_pct(m.uplink_loss_pct.into_iter().chain(m.downlink_loss_pct).reduce(f32::max)).into());
    state.set_net_underruns_now(m.underruns_per_min_known.map_or_else(|| "—".to_string(), |v| format!("{v:.1}")).into());
    state.set_net_headroom(match m.headroom_estimate_mbps {
        Some(v) if v <= 0.0 => "0 Mbps".into(),
        Some(v) => format!("≥ {v:.1} Mbps").into(),
        None => "—".into(),
    });
    state.set_net_headroom_note(format!("{} ({})", m.headroom_basis, m.headroom_confidence).into());
    state.set_diag_uplink_loss(ui_model::fmt_pct(m.uplink_loss_pct).into());
    state.set_diag_downlink_loss(ui_model::fmt_pct(m.downlink_loss_pct).into());
    state.set_diag_restarts(m.audio_restarts_window.to_string().into());
    state.set_diag_mic_dropped(m.mic_frames_dropped_window.to_string().into());
    state.set_diag_codec(
        format!(
            "PC→phone: Opus 48 kHz stereo {} kbps · phone→PC: Opus 24 kbps mono · {} s window",
            audio.quality().downlink_bitrate() / 1000,
            m.window_secs
        )
        .into(),
    );
    let charts: Vec<ChartData> = ui_model::network_charts(m)
        .into_iter()
        .map(|c| ChartData {
            key: c.key.into(),
            y_max_label: c.y_max_label.into(),
            y_mid_label: c.y_mid_label.into(),
            empty: c.empty,
            series: ModelRc::new(VecModel::from(
                c.series
                    .into_iter()
                    .map(|s| ChartSeries {
                        key: s.key.into(),
                        tone: s.tone,
                        commands: s.commands.into(),
                        latest: s.latest.into(),
                        values: ModelRc::new(VecModel::from(
                            s.values.into_iter().map(slint::SharedString::from).collect::<Vec<_>>(),
                        )),
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    if !same_charts(&state.get_net_charts(), &charts) {
        state.set_net_charts(ModelRc::new(VecModel::from(charts)));
    }
}

/// Maps ui_model choices into `ChoiceItem` rows as a plain `Vec` so the
/// content-compare can run against the candidate before any `ModelRc` is
/// allocated (the set site wraps only when the content actually changed).
fn choice_items(list: Vec<cardboard_bridge::ui_model::Choice>) -> Vec<ChoiceItem> {
    list.into_iter()
        .map(|c| ChoiceItem { id: c.id.into(), label: c.label.into(), detail: c.detail.into(), enabled: c.enabled })
        .collect()
}

/// Copies the VB-CABLE tutorial state (vbcable_setup.rs is the truth).
fn push_vbcable_state(core: &AppCore, state: &BridgeState) {
    let v = core.vbcable_view();
    state.set_vbc_state(v.state.into());
    state.set_vbc_step(i32::from(v.step));
    state.set_vbc_detail(v.detail.into());
    let mb = |b: u64| b as f64 / 1_048_576.0;
    match v.progress_total {
        Some(total) if total > 0 => {
            state.set_vbc_progress((v.progress_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32);
            state.set_vbc_progress_text(format!("{:.2} / {:.2} MB", mb(v.progress_bytes), mb(total)).into());
        }
        _ => {
            state.set_vbc_progress(-1.0);
            state.set_vbc_progress_text(if v.progress_bytes > 0 { format!("{:.2} MB", mb(v.progress_bytes)).into() } else { "".into() });
        }
    }
    state.set_vbc_download_path(v.download_path.into());
    state.set_vbc_verification(v.verification.into());
    state.set_vbc_signer(v.signer.into());
    state.set_vbc_capture_name(v.capture_name.into());
}

/// Shows the result of an audio settings change once the backend answered:
/// a refusal is shown next to the control (and the controls are re-synced
/// to the persisted truth); success is confirmed briefly.
fn report_audio_change(
    core: &AppCore,
    weak: &slint::Weak<MainWindow>,
    result: Result<audio_settings::AudioSettings, audio_settings::UpdateError>,
) {
    let Some(ui) = weak.upgrade() else { return };
    let state = ui.global::<BridgeState>();
    match result {
        Ok(_) => {
            state.set_audio_feedback("saved".into());
            state.set_audio_feedback_error(false);
            // The confirmation fades after a few seconds; an error stays
            // until the next change.
            let weak = weak.clone();
            Timer::single_shot(Duration::from_secs(4), move || {
                if let Some(ui) = weak.upgrade() {
                    let state = ui.global::<BridgeState>();
                    if !state.get_audio_feedback_error() {
                        state.set_audio_feedback("".into());
                    }
                }
            });
        }
        Err(e) => {
            core.push_log(format!("audio: {e}"));
            state.set_audio_feedback(e.to_string().into());
            state.set_audio_feedback_error(true);
        }
    }
    push_audio_state(core, &state);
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
            // Include the entire schema/view row (options, bounds, support,
            // labels), not only requested/effective text.
            fingerprint.push_str(&serde_json::to_string(r).expect("settings row serializes"));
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
        let current = state.get_settings_rows();
        if let Some(model) = current.as_any().downcast_ref::<slint::VecModel<SettingsRowModel>>() {
            let same_ids = model.row_count() == rows.len()
                && rows.iter().enumerate().all(|(i, r)| model.row_data(i).is_some_and(|old| old.id == r.id));
            if same_ids {
                // Updating row data preserves repeater instances/focus/drafts.
                for (i, row) in rows.into_iter().enumerate() { model.set_row_data(i, row); }
            } else { state.set_settings_rows(slint::ModelRc::new(slint::VecModel::from(rows))); }
        } else { state.set_settings_rows(slint::ModelRc::new(slint::VecModel::from(rows))); }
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
    /// When the current popup appeared and whether it auto-hides (warnings
    /// do, errors wait for the user).
    static ALERT_SHOWN: std::cell::RefCell<Option<(Instant, bool)>> =
        std::cell::RefCell::new(None);
}

/// Opens the in-app microphone setup guide (VB-CABLE tutorial on Windows,
/// PulseAudio/PipeWire guidance on Linux) in the main window. Nothing is
/// downloaded or installed until the user acts inside the guide.
fn open_virtual_mic_setup(core: &AppCore, weak: &slint::Weak<MainWindow>) {
    let Some(ui) = weak.upgrade() else { return };
    let state = ui.global::<BridgeState>();
    push_audio_state(core, &state);
    state.set_vbc_open(true);
    let _ = ui.show();
}

/// Warnings auto-hide after this long; errors stay until dismissed.
const ALERT_AUTO_HIDE: Duration = Duration::from_secs(30);

/// Wires the important-event popup window: a genuine separate Slint window
/// fed from the deduplicated alert queue. Only alert-class events reach it;
/// routine progress stays in the log and inline notifications. The window is
/// created once and shown/hidden (no orphaned windows); while SteamVR is
/// running it appears minimized so it never grabs focus mid-session.
fn start_alert_popup(core: Arc<AppCore>, main_weak: slint::Weak<MainWindow>) {
    let popup = AlertPopup::new().expect("failed to build the alert popup");
    {
        let core = core.clone();
        let main_weak = main_weak.clone();
        let weak = popup.as_weak();
        popup.global::<BridgeState>().on_open_virtual_mic_setup(move || {
            // Same path as the dismiss button, so the alert bookkeeping
            // stays consistent, then the guide opens in the main window.
            if let Some(p) = weak.upgrade() {
                p.global::<BridgeState>().invoke_dismiss_alert();
            }
            open_virtual_mic_setup(&core, &main_weak);
        });
    }
    {
        let main_weak = main_weak.clone();
        let weak = popup.as_weak();
        popup.global::<BridgeState>().on_dismiss_alert(move || {
            ALERT_SHOWN.with(|a| *a.borrow_mut() = None);
            if let Some(p) = weak.upgrade() {
                let _ = p.hide();
            }
            if let Some(ui) = main_weak.upgrade() {
                ui.global::<BridgeState>().set_alert_open(false);
            }
        });
    }
    {
        // The title-bar close button is a dismissal, never a teardown: the
        // window object stays alive for the next alert.
        let weak = popup.as_weak();
        popup.window().on_close_requested(move || {
            if let Some(p) = weak.upgrade() {
                p.global::<BridgeState>().invoke_dismiss_alert();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    let popup_weak = popup.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(ui) = main_weak.upgrade() else { return };
        let main_state = ui.global::<BridgeState>();
        // Auto-hide warnings; errors persist until the user dismisses.
        let expired = ALERT_SHOWN.with(|a| {
            a.borrow().map_or(false, |(at, auto)| auto && at.elapsed() >= ALERT_AUTO_HIDE)
        });
        if expired {
            ALERT_SHOWN.with(|a| *a.borrow_mut() = None);
            if let Some(p) = popup_weak.upgrade() {
                let _ = p.hide();
            }
            main_state.set_alert_open(false);
        }
        // One popup at a time; the queue keeps the rest (deduplicated, bounded).
        if main_state.get_alert_open() {
            return;
        }
        let Some(ev) = core.pop_alert() else { return };
        main_state.set_alert_kind(ev.key.into());
        main_state.set_alert_severity(ev.severity.into());
        main_state.set_alert_detail(ev.detail.as_str().into());
        main_state.set_alert_open(true);
        if let Some(p) = popup_weak.upgrade() {
            // Each Slint window owns its own globals: mirror theme and
            // language so the popup matches the main window.
            let p_state = p.global::<BridgeState>();
            p_state.set_theme_name(main_state.get_theme_name());
            p_state.set_language(main_state.get_language());
            p_state.set_alert_kind(ev.key.into());
            p_state.set_alert_severity(ev.severity.into());
            p_state.set_alert_detail(ev.detail.as_str().into());
            ALERT_SHOWN.with(|a| {
                *a.borrow_mut() = Some((Instant::now(), ev.severity != "error"))
            });
            p.window().set_position(slint::LogicalPosition::new(60.0, 60.0));
            let _ = p.show();
            // While SteamVR runs the user is in the headset: surface the
            // window minimized (taskbar attention, no keyboard focus grab)
            // instead of popping it over the desktop mirror.
            if core.status().steamvr_running {
                p.window().set_minimized(true);
            }
        }
    });
    Box::leak(Box::new(timer));
    Box::leak(Box::new(popup));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(id: &str, detail: &str) -> ChoiceItem {
        ChoiceItem { id: id.into(), label: "".into(), detail: detail.into(), enabled: true }
    }

    #[test]
    fn same_floats_detects_content_change() {
        let rows = vec![0.0f32, 1.0, -0.5];
        let model: ModelRc<f32> = ModelRc::new(VecModel::from(rows.clone()));
        assert!(same_floats(&model, &rows), "identical content must compare equal");
        let mut changed = rows.clone();
        changed[1] = 0.25;
        assert!(!same_floats(&model, &changed), "changed value must compare unequal");
        let mut shorter = rows.clone();
        shorter.pop();
        assert!(!same_floats(&model, &shorter), "row-count change must compare unequal");
        // Default (None) model never equals a populated one: the first push always sets.
        assert!(!same_floats(&ModelRc::<f32>::default(), &rows));
    }

    #[test]
    fn same_choices_detects_content_change() {
        let rows = vec![choice("full_hand", "builtin"), choice("my preset", "custom")];
        let model: ModelRc<ChoiceItem> = ModelRc::new(VecModel::from(rows.clone()));
        assert!(same_choices(&model, &rows), "identical content must compare equal");
        let mut renamed = rows.clone();
        renamed[0] = choice("other", "builtin");
        assert!(!same_choices(&model, &renamed), "changed id must compare unequal");
        let mut relabeled = rows.clone();
        relabeled[1].label = "Label".into();
        assert!(!same_choices(&model, &relabeled), "changed label must compare unequal");
        let mut reflagged = rows.clone();
        reflagged[0].detail = "custom".into();
        assert!(!same_choices(&model, &reflagged), "changed detail must compare unequal");
        let mut disabled = rows.clone();
        disabled[0].enabled = false;
        assert!(!same_choices(&model, &disabled), "changed enabled must compare unequal");
        let mut fewer = rows.clone();
        fewer.pop();
        assert!(!same_choices(&model, &fewer), "row-count change must compare unequal");
        // Default (None) model never equals a populated one: the first push always sets.
        assert!(!same_choices(&ModelRc::<ChoiceItem>::default(), &rows));
    }

    fn chart(key: &str) -> ChartData {
        ChartData {
            key: key.into(),
            y_max_label: "100 kbps".into(),
            y_mid_label: "50 kbps".into(),
            empty: false,
            series: ModelRc::new(VecModel::from(vec![ChartSeries {
                key: "tx".into(),
                tone: 1,
                commands: "M0,0".into(),
                latest: "1.2".into(),
                values: ModelRc::new(VecModel::from(vec!["0.1".into(), "1.2".into()])),
            }])),
        }
    }

    #[test]
    fn same_charts_detects_content_change() {
        let rows = vec![chart("tx"), chart("rx")];
        let model: ModelRc<ChartData> = ModelRc::new(VecModel::from(rows.clone()));
        assert!(same_charts(&model, &rows), "identical content must compare equal");

        // Nested series bin change (the hover read-out values).
        let mut bumped = rows.clone();
        let mut s = bumped[0].series.row_data(0).expect("series row");
        s.values = ModelRc::new(VecModel::from(vec!["9.9".into(), "1.2".into()]));
        bumped[0].series = ModelRc::new(VecModel::from(vec![s]));
        assert!(!same_charts(&model, &bumped), "nested bin change must compare unequal");

        // Axis label change on the chart itself.
        let mut relabeled = rows.clone();
        relabeled[0].y_max_label = "200 kbps".into();
        assert!(!same_charts(&model, &relabeled), "axis label change must compare unequal");

        // Legend/series metadata changes.
        let mut retone = rows.clone();
        let mut s = retone[1].series.row_data(0).expect("series row");
        s.tone = 2;
        retone[1].series = ModelRc::new(VecModel::from(vec![s]));
        assert!(!same_charts(&model, &retone), "tone change must compare unequal");
        let mut relatest = rows.clone();
        let mut s = relatest[1].series.row_data(0).expect("series row");
        s.latest = "7.7".into();
        relatest[1].series = ModelRc::new(VecModel::from(vec![s]));
        assert!(!same_charts(&model, &relatest), "latest-value change must compare unequal");

        // Empty-window flag flips when the series drains.
        let mut emptied = rows.clone();
        emptied[1].empty = true;
        assert!(!same_charts(&model, &emptied), "empty flag change must compare unequal");

        // Row-count change and the default (None) model never compare equal.
        let mut fewer = rows.clone();
        fewer.pop();
        assert!(!same_charts(&model, &fewer), "row-count change must compare unequal");
        assert!(!same_charts(&ModelRc::<ChartData>::default(), &rows));
    }
}
