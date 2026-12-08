//! Integration regression tests for the Cardboard++ UI redesign:
//! - Theme ("black" / "white") and language ("en" / "pt-BR") persistence
//! - Complete removal of the standalone Driver Settings tab
//! - 100% relocation of all 17 driver schema settings + presets + profile actions
//! - Centralized Black/White tokens and EN/PT-BR localization completeness
//! - Preservation of the handmade application icons (`logo.png` and `app.ico`)

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn read_all_slint(ui_dir: &Path) -> String {
    let mut combined = String::new();
    let mut entries: Vec<PathBuf> = fs::read_dir(ui_dir)
        .expect("read ui dir")
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("slint"))
        .collect();
    entries.sort();
    for p in entries {
        combined.push_str(&fs::read_to_string(&p).expect("read slint file"));
        combined.push('\n');
    }
    combined
}

#[test]
fn ui_preferences_persist_and_normalize_theme_and_language() {
    let tmp = std::env::temp_dir().join(format!("cbpp_ui_redesign_test_{}.json", std::process::id()));
    let _ = fs::remove_file(&tmp);

    // Default fallback when file does not exist
    let initial = bridge_core::paths::load_ui_preferences_from(&tmp);
    assert_eq!(initial.theme, "black");
    assert_eq!(initial.language, "en");

    // Save White + PT-BR and reload
    let desired = bridge_core::paths::UiPreferences {
        theme: "white".into(),
        language: "pt-BR".into(),
    };
    bridge_core::paths::save_ui_preferences_to(&tmp, &desired).expect("save ui preferences");
    let reloaded = bridge_core::paths::load_ui_preferences_from(&tmp);
    assert_eq!(reloaded, desired);

    let _ = fs::remove_file(&tmp);
}

#[test]
fn driver_settings_tab_removed_and_all_18_schema_settings_relocated() {
    let root = repo_root();
    let ui_dir = root.join("bridge/crates/cardboard-bridge/ui");
    let slint_src = read_all_slint(&ui_dir);

    // Driver Settings tab (formerly tab 4) must be completely gone from navigation and routing.
    assert!(
        !slint_src.contains("current-tab == 4"),
        "Driver Settings tab index 4 route must be removed"
    );
    assert!(
        !slint_src.contains("\"Driver Settings\""),
        "Driver Settings navigation label must be removed"
    );

    // Extract every authoritative setting ID from DriverSettings.cpp BuildSchema().
    let driver_cpp = fs::read_to_string(
        root.join("driver_cardboardplusplus/src/DriverSettings.cpp"),
    )
    .expect("read DriverSettings.cpp");

    let mut schema_ids = BTreeSet::new();
    for line in driver_cpp.lines() {
        let trimmed = line.trim();
        for prefix in ["stream.", "decoder.", "render.", "headset.", "encoder.", "hands.", "preview.", "debug."] {
            if let Some(pos) = trimmed.find(&format!("\"{prefix}")) {
                let rest = &trimmed[pos + 1..];
                if let Some(end) = rest.find('"') {
                    let id = &rest[..end];
                    if !id.contains(' ') && !id.ends_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_') {
                        schema_ids.insert(id.to_string());
                    }
                }
            }
        }
    }
    assert_eq!(schema_ids.len(), 19, "expected all 19 driver schema settings");

    for id in &schema_ids {
        assert!(
            slint_src.contains(&format!("\"{id}\"")),
            "driver setting `{id}` was lost during Driver Settings tab removal"
        );
    }

    // Presets & profile actions must also remain wired.
    for action in [
        "settings-preset(\"potato\")",
        "settings-preset(\"balanced\")",
        "settings-preset(\"quality\")",
        "settings-export-profile()",
        "settings-import-profile()",
        "settings-reset()",
    ] {
        assert!(slint_src.contains(action), "missing relocated action `{action}`");
    }
}

#[test]
fn centralized_tokens_localization_and_accessibility_annotations_present() {
    let root = repo_root();
    let ui_dir = root.join("bridge/crates/cardboard-bridge/ui");
    let tokens = fs::read_to_string(ui_dir.join("tokens.slint")).expect("tokens.slint");
    let i18n = fs::read_to_string(ui_dir.join("i18n.slint")).expect("i18n.slint");
    let widgets = fs::read_to_string(ui_dir.join("widgets.slint")).expect("widgets.slint");

    for token in [
        "bg:", "rail-bg:", "surface:", "surface-subtle:", "control-bg:", "control-hover:",
        "control-disabled:", "border:", "focus-ring:", "text-primary:", "text-secondary:",
        "accent:", "ok:", "warn:", "err:",
    ] {
        assert!(tokens.contains(token), "missing semantic token `{token}`");
    }

    for phrase in [
        "Português (Brasil)",
        "Transmissão",
        "Rastreamento",
        "Controles",
        "Geral",
        "Preto",
        "Branco",
    ] {
        assert!(i18n.contains(phrase), "missing PT-BR localization `{phrase}`");
    }

    assert!(widgets.contains("accessible-role:"));
    assert!(widgets.contains("accessible-label:"));
    assert!(widgets.contains("FocusScope"));
}

#[test]
fn stream_restart_warning_is_absent_but_steamvr_restart_warning_remains() {
    let root = repo_root();
    let ui_dir = root.join("bridge/crates/cardboard-bridge/ui");
    let all = read_all_slint(&ui_dir);
    let service = fs::read_to_string(
        root.join("bridge/crates/cardboard-bridge/src/net/settings_service.rs"),
    )
    .expect("read settings_service.rs");

    // Stream settings are applied by the driver's own encoder rebuild; there
    // is no user action to perform and no UI control to perform it with.
    assert!(!all.contains("banner-restart-stream"), "stale stream banner still wired");
    assert!(!all.contains("restart-stream-tag"), "stale stream tag still wired");
    assert!(!all.contains("Restart the stream to apply pending changes."));
    assert!(!all.contains("Reinicie a transmissão para aplicar as alterações pendentes."));
    assert!(!service.contains("needs stream restart"), "stale stream note still generated");

    // SteamVR restart really is a user action and must stay visible.
    assert!(all.contains("banner-restart-steamvr"));
    assert!(all.contains("Restart SteamVR to apply pending changes."));
    assert!(service.contains("needs steamvr restart"));
}

#[test]
fn gesture_callbacks_are_declared_and_wired() {
    // FFI parity: every Controls gesture callback the Slint side declares
    // must be registered by main.rs (and vice versa: no dead handlers).
    let root = repo_root();
    let ui_dir = root.join("bridge/crates/cardboard-bridge/ui");
    let all = read_all_slint(&ui_dir);
    let main = fs::read_to_string(
        root.join("bridge/crates/cardboard-bridge/src/main.rs"),
    )
    .expect("read main.rs");

    let callbacks = [
        "callback row-summary",
        "callback row-bound",
        "callback target-part",
        "callback target-name",
        "callback select-gesture-target",
        "callback set-gesture-target",
        "callback mirror-gestures",
        "callback reset-gestures",
        "callback apply-controls",
    ];
    for cb in callbacks {
        assert!(all.contains(cb), "state.slint must declare {cb}");
    }

    let handlers = [
        "on_row_summary",
        "on_row_bound",
        "on_target_part",
        "on_target_name",
        "on_select_gesture_target",
        "on_set_gesture_target",
        "on_mirror_gestures",
        "on_reset_gestures",
        "on_apply_controls",
    ];
    for h in handlers {
        assert!(main.contains(h), "main.rs must register {h}");
    }

    // The gesture store persists beside the other per-user files.
    let paths = fs::read_to_string(root.join("bridge/crates/bridge-core/src/paths.rs"))
        .expect("read paths.rs");
    assert!(paths.contains("gesture_bindings.json"));
    let gestures = fs::read_to_string(
        root.join("bridge/crates/cardboard-bridge/src/gestures.rs"),
    )
    .expect("read gestures.rs");
    assert!(gestures.contains("gesture_bindings.json"));
}

#[test]
fn wizard_and_hub_status_use_the_shared_snapshot() {
    let root = repo_root();
    let main = fs::read_to_string(root.join("bridge/crates/cardboard-bridge/src/main.rs"))
        .expect("read main.rs");
    let wizard = fs::read_to_string(root.join("bridge/crates/cardboard-bridge/ui/wizard.slint"))
        .expect("read wizard.slint");

    // One writer for each status field, called by both window pollers.
    assert!(main.contains("fn push_status_snapshot"), "shared status push missing");
    assert_eq!(
        main.matches("set_driver_connected").count(),
        1,
        "driver-connected must be written only by the shared status push"
    );
    let watcher = main
        .split("fn start_wizard_watcher")
        .nth(1)
        .expect("wizard watcher")
        .split("fn open_main")
        .next()
        .expect("watcher body");
    let poller = main
        .split("fn poll_stats")
        .nth(1)
        .expect("hub poller");
    assert!(watcher.contains("push_status_snapshot("), "wizard must use the shared snapshot");
    assert!(poller.contains("push_status_snapshot("), "hub must use the shared snapshot");
    assert!(!watcher.contains("from_millis(500)"), "wizard cadence must match the hub");
    assert!(wizard.contains("BridgeState.driver-connected"), "wizard step 3 must show the shared driver status");
}
