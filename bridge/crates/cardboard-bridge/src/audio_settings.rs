//! Persistent bridge audio settings, stored independently of the driver's
//! settings file (`driver_settings.json`) and of UI preferences. Upgrades
//! never lose the user's choices: unknown keys are ignored, missing keys
//! fall back to the product defaults, and a corrupt file falls back to
//! defaults without ever being overwritten silently (the bad file is kept
//! as `.corrupt` so the state is diagnosable).
//!
//! Defaults are the product contract: PC audio to the phone ON, phone
//! microphone OFF (and permission never requested until enabled), Opus,
//! shared bandwidth management ON, continuous network monitor ON, PC audio
//! captured from the system default output device.
use serde::{Deserialize, Serialize};
use std::io;

pub const SETTINGS_FILE: &str = "audio_settings.json";
/// Schema version; a larger version than known leaves defaults untouched.
pub const SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub version: u32,
    /// PC -> phone downlink (default OS playback device to the phone).
    pub playback_enabled: bool,
    /// Phone -> PC microphone uplink feeding the virtual microphone. Opt-in;
    /// the Android RECORD_AUDIO permission is requested only when enabled.
    pub phone_mic_enabled: bool,
    /// Downlink Opus quality preset ("auto"|"low"|"medium"|"high").
    pub quality: String,
    /// Shared audio/video bandwidth allocator (video bitrate authority).
    pub bandwidth_management: bool,
    /// Continuous background network monitor.
    pub network_monitor: bool,
    /// Output device whose mix is sent to the phone, by the stable ID the
    /// device list reports (PulseAudio sink name / Windows endpoint ID).
    /// Empty = follow the system default output (schema v3; v2 files load
    /// with the default).
    pub capture_endpoint: String,
}

/// Partial settings change from the UI or REST; None fields keep the
/// current value (mirrors the legacy POST /settings merge semantics).
#[derive(Debug, Clone, Default)]
pub struct AudioPatch {
    pub playback_enabled: Option<bool>,
    pub phone_mic_enabled: Option<bool>,
    pub quality: Option<String>,
    pub bandwidth_management: Option<bool>,
    pub network_monitor: Option<bool>,
    pub capture_endpoint: Option<String>,
}

/// Why a settings change was refused. `Invalid` = the request named a
/// value the backend does not support (nothing saved); `Save` = the file
/// could not be written (nothing applied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Invalid(String),
    Save(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) | Self::Save(m) => f.write_str(m),
        }
    }
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            playback_enabled: true,
            phone_mic_enabled: false,
            quality: "auto".into(),
            bandwidth_management: true,
            network_monitor: true,
            capture_endpoint: String::new(),
        }
    }
}

impl AudioSettings {
    /// Normalized quality preset (`crate::audio::Quality`). A persisted
    /// value this build does not know (hand edit, newer version) loads as
    /// Auto; user input is validated before it is saved.
    pub fn quality(&self) -> crate::audio::Quality {
        crate::audio::Quality::parse(&self.quality).unwrap_or_default()
    }

    /// Loads settings from the user data dir. Any load failure returns the
    /// defaults (with the corrupt file preserved for diagnosis) so a broken
    /// settings file can never stop the bridge from starting.
    pub fn load(dir: &std::path::Path) -> (Self, Option<String>) {
        let path = dir.join(SETTINGS_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => return (Self::default(), None),
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(s) => (s, None),
            Err(e) => {
                let backup = dir.join(format!("{SETTINGS_FILE}.corrupt"));
                let _ = std::fs::rename(&path, &backup);
                (Self::default(), Some(format!("audio settings were corrupt ({e}); defaults restored, original kept as {}", backup.display())))
            }
        }
    }

    /// Atomic persist: tmp file + rename, so a crash mid-write cannot leave
    /// a half-written settings file behind.
    pub fn save(&self, dir: &std::path::Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(SETTINGS_FILE);
        let tmp = dir.join(format!("{SETTINGS_FILE}.tmp"));
        let body = serde_json::to_vec_pretty(self)?;
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("cbpp-audio-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn defaults_match_the_product_contract() {
        let s = AudioSettings::default();
        assert!(s.playback_enabled);
        assert!(!s.phone_mic_enabled, "microphone must stay off by default");
        assert_eq!(s.quality, "auto");
        assert!(s.bandwidth_management);
        assert!(s.network_monitor);
        assert!(s.capture_endpoint.is_empty(), "PC audio follows the system default output");
    }

    #[test]
    fn v2_schema_keeps_choices_and_defaults_the_endpoint() {
        let dir = tmpdir("v2");
        std::fs::write(
            dir.join(SETTINGS_FILE),
            br#"{"version":2,"playback_enabled":true,"phone_mic_enabled":true,"quality":"high","bandwidth_management":false,"network_monitor":true}"#,
        )
        .unwrap();
        let (s, note) = AudioSettings::load(&dir);
        assert!(note.is_none());
        assert!(s.phone_mic_enabled);
        assert_eq!(s.quality(), crate::audio::Quality::High);
        assert!(!s.bandwidth_management);
        assert_eq!(s.capture_endpoint, "");
    }

    #[test]
    fn missing_file_yields_defaults_without_noise() {
        let dir = tmpdir("missing");
        let (s, note) = AudioSettings::load(&dir);
        assert_eq!(s, AudioSettings::default());
        assert!(note.is_none());
    }

    #[test]
    fn v1_schema_migrates_playback_and_defaults_the_rest() {
        let dir = tmpdir("v1");
        // The previous implementation persisted {"playback_enabled": false}.
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"playback_enabled": false}"#).unwrap();
        let (s, note) = AudioSettings::load(&dir);
        assert!(!s.playback_enabled, "the user's saved choice must survive the upgrade");
        assert!(!s.phone_mic_enabled);
        assert!(s.bandwidth_management);
        assert!(note.is_none());
    }

    #[test]
    fn future_versions_and_corrupt_files_fall_back_to_defaults() {
        let dir = tmpdir("future");
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"version": 99, "playback_enabled": false}"#).unwrap();
        let (s, _) = AudioSettings::load(&dir);
        // Unknown future schema: serde defaults still load present fields;
        // the bridge must simply work.
        assert!(!s.playback_enabled);
        assert_eq!(s.version, 99);

        let dir = tmpdir("corrupt");
        std::fs::write(dir.join(SETTINGS_FILE), b"{not json").unwrap();
        let (s, note) = AudioSettings::load(&dir);
        assert_eq!(s, AudioSettings::default());
        assert!(note.is_some());
        assert!(dir.join(format!("{SETTINGS_FILE}.corrupt")).exists(), "the bad file is preserved");
    }

    #[test]
    fn save_roundtrips_and_is_atomic() {
        let dir = tmpdir("roundtrip");
        let mut s = AudioSettings::default();
        s.phone_mic_enabled = true;
        s.quality = "high".into();
        s.capture_endpoint = "alsa_output.usb-headset.analog-stereo".into();
        s.save(&dir).unwrap();
        assert!(!dir.join(format!("{SETTINGS_FILE}.tmp")).exists(), "no temp file left behind");
        let (loaded, _) = AudioSettings::load(&dir);
        assert_eq!(loaded, s);
    }
}
