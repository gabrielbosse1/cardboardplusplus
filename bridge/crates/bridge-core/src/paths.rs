use std::path::PathBuf;
/// Presence probe identifying the repo root: the driver solution file only
/// exists at the top of a checkout, so walking up to it works from any
/// build output directory (target/debug, staged install, ...).
const REPO_MARKER: &str = "driver_cardboardplusplus/driver_cardboardplusplus.sln";
/// Walks up from the running exe to the repo root. Returns None for installs
/// outside a checkout (then callers fall back to exe-relative defaults).
pub fn repo_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?.to_path_buf();
    for _ in 0..6 {
        if dir.join(REPO_MARKER).exists() {
            return Some(dir);
        }
        if !dir.pop() {
            break;
        }
    }
    None
}
/// Joins path parts onto the repo root. Empty string when the root is
/// unknown; callers treat that as "artifact not staged".
fn exe_relative(parts: &[&str]) -> String {
    let Some(mut p) = repo_root() else {
        return String::new();
    };
    for part in parts {
        p.push(part);
    }
    p.to_string_lossy().into_owned()
}
/// Release driver artifact produced by the platform build script. Read by the
/// General tab installer before copying into the SteamVR drivers directory.
#[cfg(windows)]
pub fn default_driver_dll() -> String {
    exe_relative(&[
        "driver_cardboardplusplus",
        "x64",
        "Release",
        "driver_cardboardplusplus.dll",
    ])
}
#[cfg(not(windows))]
pub fn default_driver_dll() -> String {
    exe_relative(&[
        "driver_cardboardplusplus",
        "build",
        "libdriver_cardboardplusplus.so",
    ])
}
/// SteamVR root on Windows, most-authoritative source first:
/// `openvrpaths.vrpath` (SteamVR's own record, reached via the HKCU
/// `SteamPath` config dir) → `libraryfolders.vdf` libraries → the
/// conventional Program Files layout. Returns the root even when it does not
/// exist yet so install paths stay stable; discovery only reorders candidates.
#[cfg(windows)]
fn windows_steamvr_root() -> PathBuf {
    use crate::steam_discovery::{
        looks_like_steamvr, query_hkcu_steam_path, read_libraryfolders_paths,
        read_openvrpaths_runtime, steamvr_candidates_from_steam_roots,
    };
    // HKCU SteamPath (via reg query: no winreg dependency).
    let hkcu = query_hkcu_steam_path();
    let mut steam_roots: Vec<String> = Vec::new();
    if let Some(root) = &hkcu {
        steam_roots.push(root.clone());
        // openvrpaths.vrpath lives in the Steam config dir and is the
        // authoritative record of where SteamVR actually is (users can move
        // the runtime without moving Steam).
        for rt in read_openvrpaths_runtime(&PathBuf::from(root).join("config")) {
            if looks_like_steamvr(std::path::Path::new(&rt)) {
                return PathBuf::from(rt);
            }
        }
        for lib in read_libraryfolders_paths(&PathBuf::from(root).join("steamapps")) {
            if !steam_roots.contains(&lib) {
                steam_roots.push(lib);
            }
        }
    }
    // Conventional layout last (ProgramFiles(x86) first: SteamVR 32-bit).
    let pf = std::env::var("ProgramFiles(x86)")
        .or_else(|_| std::env::var("ProgramFiles"))
        .unwrap_or_else(|_| r"C:\Program Files (x86)".to_string());
    let default_root = PathBuf::from(&pf).join("Steam");
    let default_root = default_root.to_string_lossy().into_owned();
    if !steam_roots.contains(&default_root) {
        steam_roots.push(default_root);
    }
    for cand in steamvr_candidates_from_steam_roots(&steam_roots) {
        let p = PathBuf::from(&cand);
        if looks_like_steamvr(&p) {
            return p;
        }
    }
    // Nothing validated: keep the historical Program Files slot so the
    // installer still has a well-defined destination on a fresh machine.
    PathBuf::from(pf)
        .join("Steam")
        .join("steamapps")
        .join("common")
        .join("SteamVR")
}
/// SteamVR driver slot the installer copies into:
/// <SteamVR>/drivers/cardboardplusplus. ProgramFiles(x86) first because
/// SteamVR installs 32-bit by default; overridden by openvrpaths/library
/// discovery when Steam lives elsewhere.
#[cfg(windows)]
pub fn default_steamvr_drivers_dir() -> String {
    windows_steamvr_root()
        .join("drivers")
        .join("cardboardplusplus")
        .to_string_lossy()
        .into_owned()
}
#[cfg(not(windows))]
pub fn default_steamvr_drivers_dir() -> String {
    // Flatpak SteamVR's sandbox virtualizes $HOME, so its auto-scanned
    // drivers directory is <flatpak-home>/.local/share/SteamVR/drivers.
    // Installing on the host ~/.local/share would be invisible to it, and
    // the Flatpak runtime's vrpathreg registry does not apply either.
    if linux_is_flatpak_steamvr() {
        if let Some(fp) = linux_flatpak_home() {
            return fp.join(".local/share/SteamVR/drivers/cardboardplusplus")
                .to_string_lossy()
                .into_owned();
        }
    }
    if let Some(dir) = linux_registered_driver_dir() {
        return dir.to_string_lossy().into_owned();
    }
    home().map(|h| h.join(".local/share/SteamVR/drivers/cardboardplusplus").to_string_lossy().into_owned())
        .unwrap_or_default()
}
#[cfg(not(windows))]
fn home() -> Option<PathBuf> { std::env::var_os("HOME").map(PathBuf::from) }
/// SteamVR runtime directory across native, Flatpak, Snap and system layouts.
#[cfg(not(windows))]
fn linux_steamvr_dir() -> Option<PathBuf> {
    let home = home()?;
    // Flatpak Steam keeps its host-visible data under ~/.var/app/<id>. The
    // sandbox virtualizes $HOME, so the runtime Steam actually writes is at
    // <flatpak-home>/.local/share/Steam/steamapps/common/SteamVR (the path
    // every current Flatpak build uses); the older <flatpak-home>/.steam/steam
    // layout is probed too. Both layouts are checked under the real home and
    // under the FLATPAK_HOME override (set only inside the sandbox) so a
    // host-side bridge — where FLATPAK_HOME is absent — still resolves them.
    let mut candidates = vec![
        home.join(".steam/steam/steamapps/common/SteamVR"),
        home.join(".local/share/Steam/steamapps/common/SteamVR"),
    ];
    if let Ok(flatpak) = std::env::var("FLATPAK_HOME") {
        let fp = PathBuf::from(flatpak);
        candidates.push(fp.join(".steam/steam/steamapps/common/SteamVR"));
        candidates.push(fp.join(".local/share/Steam/steamapps/common/SteamVR"));
    }
    candidates.push(home.join(".var/app/com.valvesoftware.Steam/.steam/steam/steamapps/common/SteamVR"));
    candidates.push(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/SteamVR"));
    candidates.push(home.join("snap/steam/common/SteamVR"));
    candidates.push(PathBuf::from("/opt/SteamVR"));
    candidates.into_iter().find(|p| {
        p.join("bin/linux64/openvr_api.so").exists() || p.join("bin/linux64/libopenvr_api.so").exists()
    })
}

/// Flatpak Steam app home (host-visible). Inside the Flatpak sandbox the
/// virtual `$HOME` and `~/.local/share` are backed by this directory, so
/// anything SteamVR must see has to live under it.
#[cfg(not(windows))]
fn linux_flatpak_home() -> Option<PathBuf> {
    let home = home()?;
    if let Ok(fp) = std::env::var("FLATPAK_HOME") {
        let dir = PathBuf::from(fp);
        if dir.is_dir() {
            return Some(dir);
        }
    }
    let dir = home.join(".var/app/com.valvesoftware.Steam");
    dir.is_dir().then_some(dir)
}

/// True when the discovered SteamVR runtime is the Flatpak one, i.e. SteamVR
/// runs inside the Flatpak sandbox and cannot see host-side SteamVR trees.
#[cfg(not(windows))]
fn linux_is_flatpak_steamvr() -> bool {
    let Some(runtime) = linux_steamvr_dir() else { return false };
    let Some(fp) = linux_flatpak_home() else { return false };
    runtime.starts_with(&fp)
}
/// argv prefix for vrpathreg. Flatpak Steam keeps its OpenVR registry inside
/// the sandbox: the host wrapper writes the host registry, so it must be
/// executed through `flatpak run --command=<wrapper>` instead.
#[cfg(not(windows))]
fn vrpathreg_prefix() -> Option<Vec<String>> {
    let runtime = linux_steamvr_dir()?;
    let reg = runtime.join("bin/vrpathreg.sh");
    if !reg.exists() { return None; }
    let reg = reg.to_string_lossy().into_owned();
    if linux_is_flatpak_steamvr() {
        Some(vec![
            "flatpak".into(),
            "run".into(),
            format!("--command={reg}"),
            "com.valvesoftware.Steam".into(),
        ])
    } else {
        Some(vec![reg])
    }
}
#[cfg(not(windows))]
fn run_vrpathreg(args: &[&str]) -> Option<std::process::Output> {
    let prefix = vrpathreg_prefix()?;
    let mut cmd = std::process::Command::new(&prefix[0]);
    cmd.args(&prefix[1..]).args(args);
    cmd.output().ok()
}
#[cfg(not(windows))]
fn linux_registered_driver_dir() -> Option<PathBuf> {
    let out = run_vrpathreg(&[])?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((name, path)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("cardboardplusplus") {
                let p = path.trim();
                if p.starts_with('/') && p.ends_with("/drivers/cardboardplusplus") {
                    return Some(PathBuf::from(p));
                }
            }
        }
    }
    None
}
/// Climbs two levels from the Windows driver slot to the SteamVR root.
#[cfg(windows)]
pub fn steamvr_root_from_drivers_dir(dir: &str) -> String {
    PathBuf::from(dir.trim_end_matches(['\\', '/']))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}
/// Linux config root: <home>/.local/share/Steam/config/steamvr.vrsettings.
/// Flatpak SteamVR reads its vrsettings from the sandbox-virtualized
/// <flatpak-home>/.local/share/Steam, not the host one.
#[cfg(not(windows))]
pub fn steamvr_root_from_drivers_dir(_dir: &str) -> String {
    if linux_is_flatpak_steamvr() {
        if let Some(fp) = linux_flatpak_home() {
            return fp.join(".local/share/Steam").to_string_lossy().into_owned();
        }
    }
    home().map(|h| h.join(".local/share/Steam").to_string_lossy().into_owned())
        .unwrap_or_default()
}
/// Per-user data dir used by the wizard marker and the staged sidecar files.
pub fn user_data_dir() -> PathBuf {
    if let Ok(v) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(v).join("CardboardPlusPlus");
    }
    if let Ok(v) = std::env::var("XDG_DATA_HOME") {
        return PathBuf::from(v).join("CardboardPlusPlus");
    }
    if let Some(h) = std::env::var_os("HOME") {
        return PathBuf::from(h).join(".local/share/CardboardPlusPlus");
    }
    std::env::temp_dir().join("CardboardPlusPlus")
}
/// One-time install wizard marker: <user data dir>/setup.done.
/// The bridge shows the wizard when this file is absent.
pub fn setup_done_file() -> PathBuf {
    user_data_dir().join("setup.done")
}
/// True after the wizard completed once. Checked at bridge startup.
pub fn is_setup_done() -> bool {
    setup_done_file().exists()
}
/// Writes the wizard marker (creating the directory). Called when the user
/// finishes or dismisses the one-time setup wizard.
pub fn mark_setup_done() {
    let path = setup_done_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, "done");
}
/// Ensures SteamVR scans the driver slot. Windows uses a fixed slot; Linux
/// registers the external path with vrpathreg. A name may be registered only
/// once, so stale entries are removed before adding the current slot.
/// Returns true when finddriver reports the slot afterwards.
pub fn register_driver(dir: &str) -> bool {
    #[cfg(windows)]
    {
        let _ = dir;
        true
    }
    #[cfg(not(windows))]
    {
        if vrpathreg_prefix().is_none() { return false; }
        let _ = run_vrpathreg(&["removedriverswithname", "cardboardplusplus"]);
        let added = run_vrpathreg(&["adddriver", dir])
            .is_some_and(|o| o.status.success());
        if !added { return false; }
        match run_vrpathreg(&["finddriver", "cardboardplusplus"]) {
            Some(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|line| line.trim() == dir.trim_end_matches('/')),
            _ => false,
        }
    }
}
/// Persisted application-wide UI preferences (theme and display language).
/// Stored under `<user_data_dir>/ui_preferences.json` so selection survives
/// restarts across both the setup wizard and the main hub window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPreferences {
    pub theme: String,
    pub language: String,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            theme: "black".to_string(),
            language: "en".to_string(),
        }
    }
}

/// Canonicalizes a theme identifier to `"black"` or `"white"`.
pub fn normalize_theme(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "white" | "light" => "white",
        _ => "black",
    }
}

/// Canonicalizes a language tag to `"en"` or `"pt-BR"`.
pub fn normalize_language(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "pt-br" || lower == "pt_br" || lower == "pt" || lower.starts_with("pt-") {
        "pt-BR"
    } else {
        "en"
    }
}

/// Per-user UI preferences file: `<user_data_dir>/ui_preferences.json`.
pub fn ui_preferences_file() -> PathBuf {
    user_data_dir().join("ui_preferences.json")
}

/// Per-user gesture bindings file: `<user_data_dir>/gesture_bindings.json`
/// (Controls tab: mirror + input_mode + 2×12 bindings).
pub fn gesture_bindings_path() -> PathBuf {
    user_data_dir().join("gesture_bindings.json")
}

/// Per-user gamepad bindings file: `<user_data_dir>/gamepad_bindings.json`
/// (Controller Mode: one row per Knuckles leaf, plus per-device overrides).
/// Deliberately separate from `gesture_bindings.json` so switching the input
/// mode never rewrites the other mode's configuration.
pub fn gamepad_bindings_path() -> PathBuf {
    user_data_dir().join("gamepad_bindings.json")
}

/// User-saved input preset library: `<user_data_dir>/input_presets.json`
/// (Controls tab: custom presets CRUD + import/export).
pub fn input_presets_path() -> PathBuf {
    user_data_dir().join("input_presets.json")
}

/// Loads UI preferences from an explicit path, falling back to safe defaults
/// (`black` + `en`) when missing, unreadable, or malformed.
pub fn load_ui_preferences_from(path: &std::path::Path) -> UiPreferences {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return UiPreferences::default();
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return UiPreferences::default();
    };
    let theme = doc
        .get("theme")
        .and_then(|v| v.as_str())
        .map(normalize_theme)
        .unwrap_or("black")
        .to_string();
    let language = doc
        .get("language")
        .and_then(|v| v.as_str())
        .map(normalize_language)
        .unwrap_or("en")
        .to_string();
    UiPreferences { theme, language }
}

/// Loads persisted UI preferences from `<user_data_dir>/ui_preferences.json`.
pub fn load_ui_preferences() -> UiPreferences {
    load_ui_preferences_from(&ui_preferences_file())
}

/// Writes canonicalized UI preferences to an explicit path.
pub fn save_ui_preferences_to(
    path: &std::path::Path,
    prefs: &UiPreferences,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let normalized = serde_json::json!({
        "theme": normalize_theme(&prefs.theme),
        "language": normalize_language(&prefs.language),
    });
    let text = serde_json::to_string_pretty(&normalized)
        .unwrap_or_else(|_| "{\"theme\":\"black\",\"language\":\"en\"}".to_string());
    std::fs::write(path, text)
}

/// Persists UI preferences to `<user_data_dir>/ui_preferences.json`.
pub fn save_ui_preferences(prefs: &UiPreferences) -> std::io::Result<()> {
    save_ui_preferences_to(&ui_preferences_file(), prefs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_preferences_defaults_to_black_and_english() {
        let missing = std::env::temp_dir().join("cbpp-nonexistent-ui-prefs.json");
        let _ = std::fs::remove_file(&missing);
        let prefs = load_ui_preferences_from(&missing);
        assert_eq!(prefs.theme, "black");
        assert_eq!(prefs.language, "en");
    }

    #[test]
    fn ui_preferences_round_trips_white_and_pt_br() {
        let tmp = std::env::temp_dir().join(format!("cbpp-ui-prefs-{}.json", std::process::id()));
        let saved = UiPreferences {
            theme: "white".to_string(),
            language: "pt-BR".to_string(),
        };
        save_ui_preferences_to(&tmp, &saved).expect("save ui prefs");
        let loaded = load_ui_preferences_from(&tmp);
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded, saved);
    }

    #[test]
    fn ui_preferences_normalizes_aliases_and_recovers_from_corrupt_json() {
        assert_eq!(normalize_theme("WHITE"), "white");
        assert_eq!(normalize_theme("light"), "white");
        assert_eq!(normalize_theme("black"), "black");
        assert_eq!(normalize_theme("unknown"), "black");
        assert_eq!(normalize_language("pt_br"), "pt-BR");
        assert_eq!(normalize_language("pt-BR"), "pt-BR");
        assert_eq!(normalize_language("en-US"), "en");

        let tmp = std::env::temp_dir().join(format!("cbpp-ui-prefs-corrupt-{}.json", std::process::id()));
        std::fs::write(&tmp, b"{not valid json").expect("write corrupt json");
        let loaded = load_ui_preferences_from(&tmp);
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded, UiPreferences::default());
    }

    /// Runs `f` with HOME/FLATPAK_HOME overridden, restoring the previous
    /// values afterwards so other tests see the real environment.
    #[cfg(not(windows))]
    fn with_home_env<F: FnOnce() -> R, R>(home: Option<&str>, flatpak: Option<&str>, f: F) -> R {
        let old_home = std::env::var("HOME").ok();
        let old_fp = std::env::var("FLATPAK_HOME").ok();
        match home {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
        match flatpak {
            Some(f) => std::env::set_var("FLATPAK_HOME", f),
            None => std::env::remove_var("FLATPAK_HOME"),
        }
        let result = f();
        match (old_home, old_fp) {
            (Some(h), Some(f)) => {
                std::env::set_var("HOME", h);
                std::env::set_var("FLATPAK_HOME", f);
            }
            (Some(h), None) => {
                std::env::set_var("HOME", h);
                std::env::remove_var("FLATPAK_HOME");
            }
            (None, Some(f)) => {
                std::env::remove_var("HOME");
                std::env::set_var("FLATPAK_HOME", f);
            }
            (None, None) => {
                std::env::remove_var("HOME");
                std::env::remove_var("FLATPAK_HOME");
            }
        }
        result
    }

    #[cfg(not(windows))]
    #[test]
    fn flatpak_vrpathreg_runs_inside_the_sandbox() {
        let tmp = std::env::temp_dir().join(format!("cbpp-vrpathreg-fp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let bin = tmp.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/SteamVR/bin");
        std::fs::create_dir_all(bin.join("linux64")).expect("mkdir");
        std::fs::write(bin.join("linux64/openvr_api.so"), b"x").expect("write openvr_api.so");
        let reg = bin.join("vrpathreg.sh");
        std::fs::write(&reg, b"#!/bin/sh\n").expect("write vrpathreg.sh");
        let tmp_str = tmp.to_string_lossy().into_owned();
        let prefix = with_home_env(Some(&tmp_str), None, vrpathreg_prefix);
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(
            prefix,
            Some(vec![
                "flatpak".into(),
                "run".into(),
                format!("--command={}", reg.to_string_lossy()),
                "com.valvesoftware.Steam".into(),
            ])
        );
    }
    #[cfg(not(windows))]
    #[test]
    fn native_vrpathreg_runs_directly() {
        let tmp = std::env::temp_dir().join(format!("cbpp-vrpathreg-native-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let bin = tmp.join(".local/share/Steam/steamapps/common/SteamVR/bin");
        std::fs::create_dir_all(bin.join("linux64")).expect("mkdir");
        std::fs::write(bin.join("linux64/openvr_api.so"), b"x").expect("write openvr_api.so");
        let reg = bin.join("vrpathreg.sh");
        std::fs::write(&reg, b"#!/bin/sh\n").expect("write vrpathreg.sh");
        let tmp_str = tmp.to_string_lossy().into_owned();
        let prefix = with_home_env(Some(&tmp_str), None, vrpathreg_prefix);
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(prefix, Some(vec![reg.to_string_lossy().into_owned()]));
    }
    /// A Flatpak SteamVR runtime (under the Flatpak home) must resolve the
    /// driver slot and vrsettings root inside the Flatpak app home, so the
    /// sandboxed SteamVR can actually see them. This mirrors a real host-side
    /// bridge run: FLATPAK_HOME is NOT set (it only exists inside the
    /// sandbox), and the runtime lives at the path Steam actually writes,
    /// ~/.var/app/com.valvesoftware.Steam/.local/share/Steam/... — the layout
    /// that was missing from linux_steamvr_dir() and caused the bridge to
    /// install the driver on the host, invisible to the sandboxed SteamVR.
    #[cfg(not(windows))]
    #[test]
    fn flatpak_steamvr_resolves_paths_under_flatpak_home() {
        let tmp = std::env::temp_dir().join(format!("cbpp-flatpak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let app_home = tmp.join(".var/app/com.valvesoftware.Steam");
        let openvr_so = app_home
            .join(".local/share/Steam/steamapps/common/SteamVR/bin/linux64/openvr_api.so");
        std::fs::create_dir_all(openvr_so.parent().expect("parent")).expect("mkdir");
        std::fs::write(&openvr_so, b"x").expect("write openvr_api.so");

        let tmp_str = tmp.to_string_lossy().into_owned();
        let result = with_home_env(Some(&tmp_str), None, || {
            (
                linux_flatpak_home(),
                linux_is_flatpak_steamvr(),
                default_steamvr_drivers_dir(),
                steamvr_root_from_drivers_dir(""),
            )
        });
        let _ = std::fs::remove_dir_all(&tmp);

        assert_eq!(result.0, Some(app_home.clone()));
        assert!(result.1, "SteamVR under the Flatpak home must be detected");
        assert_eq!(
            result.2,
            app_home.join(".local/share/SteamVR/drivers/cardboardplusplus")
                .to_string_lossy(),
            "driver slot must live under the Flatpak home"
        );
        assert_eq!(
            result.3,
            app_home.join(".local/share/Steam").to_string_lossy(),
            "vrsettings root must live under the Flatpak home"
        );
    }

    /// The in-sandbox case: FLATPAK_HOME is set and the runtime uses the
    /// .local/share/Steam layout under it. The bridge must still detect it
    /// and keep the driver slot / vrsettings inside the Flatpak home.
    #[cfg(not(windows))]
    #[test]
    fn flatpak_steamvr_detected_via_flatpak_home_local_share() {
        let tmp = std::env::temp_dir().join(format!("cbpp-flatpak-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let openvr_so = tmp
            .join(".local/share/Steam/steamapps/common/SteamVR/bin/linux64/openvr_api.so");
        std::fs::create_dir_all(openvr_so.parent().expect("parent")).expect("mkdir");
        std::fs::write(&openvr_so, b"x").expect("write openvr_api.so");

        let tmp_str = tmp.to_string_lossy().into_owned();
        let result = with_home_env(Some(&tmp_str), Some(&tmp_str), || {
            (linux_is_flatpak_steamvr(), default_steamvr_drivers_dir())
        });
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(result.0, "SteamVR under FLATPAK_HOME/.local/share must be detected");
        assert_eq!(
            result.1,
            tmp.join(".local/share/SteamVR/drivers/cardboardplusplus")
                .to_string_lossy(),
            "driver slot must live under the Flatpak home"
        );
    }

    /// Without a Flatpak SteamVR runtime, the host layout is used unchanged.
    #[cfg(not(windows))]
    #[test]
    fn flatpak_steamvr_detection_false_without_flatpak_runtime() {
        let tmp = std::env::temp_dir().join(format!("cbpp-nonflatpak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("mkdir");

        let tmp_str = tmp.to_string_lossy().into_owned();
        let result = with_home_env(Some(&tmp_str), None, || {
            (
                linux_flatpak_home(),
                linux_is_flatpak_steamvr(),
                default_steamvr_drivers_dir(),
            )
        });
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(result.0.is_none());
        assert!(!result.1);
        assert_eq!(
            result.2,
            tmp.join(".local/share/SteamVR/drivers/cardboardplusplus")
                .to_string_lossy(),
            "non-Flatpak layout keeps the host ~/.local/share driver slot"
        );
    }
}

