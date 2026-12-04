//! Output-device enumeration for the PC → phone capture, plus the capture
//! status the downlink reports back. IDs are the platform's stable
//! identifiers (PulseAudio/PipeWire sink name, Windows endpoint ID), names
//! are for display only.
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// What the downlink is doing with the capture device right now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CaptureStatus {
    /// Stable ID of the device being captured; empty while not capturing.
    pub endpoint_id: String,
    pub endpoint_name: String,
    /// True when the user follows the system default output.
    pub following_default: bool,
    /// Why capture is not running (device missing, server down, …).
    pub error: String,
    /// Opus bitrate the running encoder applied (0 = no encoder).
    pub bitrate_applied_bps: u32,
    /// Capture mechanism: "pulse-monitor" or "wasapi-loopback".
    pub backend: &'static str,
}

/// How a persisted selection maps onto the current device list. A missing
/// device is reported, never silently replaced by another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Default(Option<OutputDevice>),
    Selected(OutputDevice),
    Missing(String),
}

pub fn resolve(selected: &str, devices: &[OutputDevice]) -> Resolution {
    if selected.is_empty() {
        return Resolution::Default(devices.iter().find(|d| d.is_default).cloned());
    }
    match devices.iter().find(|d| d.id == selected) {
        Some(d) => Resolution::Selected(d.clone()),
        None => Resolution::Missing(selected.to_string()),
    }
}

/// Parses `LC_ALL=C pactl list sinks`. Monitor-less or unnamed blocks are
/// skipped.
pub fn parse_pactl_sinks(text: &str, default_sink: &str) -> Vec<OutputDevice> {
    let mut out = Vec::new();
    let mut name: Option<String> = None;
    let mut desc: Option<String> = None;
    let flush = |name: &mut Option<String>, desc: &mut Option<String>, out: &mut Vec<OutputDevice>| {
        if let Some(id) = name.take() {
            let display = desc.take().filter(|d| !d.is_empty()).unwrap_or_else(|| id.clone());
            out.push(OutputDevice { is_default: id == default_sink, name: display, id });
        }
        *desc = None;
    };
    for line in text.lines() {
        if line.starts_with("Sink #") {
            flush(&mut name, &mut desc, &mut out);
            continue;
        }
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Name:") {
            name = Some(v.trim().to_string());
        } else if let Some(v) = t.strip_prefix("Description:") {
            desc = Some(v.trim().to_string());
        }
    }
    flush(&mut name, &mut desc, &mut out);
    out
}

/// Current output devices. Errors are user-readable ("audio server
/// unavailable").
pub fn list_outputs() -> Result<Vec<OutputDevice>, String> {
    #[cfg(target_os = "linux")]
    {
        use std::process::Command;
        let run = |args: &[&str]| -> Result<String, String> {
            let o = Command::new("pactl").args(args).env("LC_ALL", "C").output().map_err(|e| format!("pactl unavailable: {e}"))?;
            if !o.status.success() {
                return Err("PulseAudio/PipeWire server unavailable".into());
            }
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        };
        let default = run(&["get-default-sink"]).map(|s| s.trim().to_string()).unwrap_or_default();
        Ok(parse_pactl_sinks(&run(&["list", "sinks"])?, &default))
    }
    #[cfg(target_os = "windows")]
    {
        use crate::audio::vbcable::{EndpointState, Flow, ADAPTER_NAME};
        let endpoints = crate::audio::windows_vbcable::list_endpoints().map_err(|e| format!("audio endpoints: {e}"))?;
        let default = crate::audio::windows_vbcable::default_endpoint_ids().ok().and_then(|d| d.0).unwrap_or_default();
        Ok(endpoints
            .into_iter()
            // VB-CABLE's own playback pins carry the phone microphone;
            // capturing them would loop the phone's voice back to it.
            .filter(|e| e.flow == Flow::Render && e.state == EndpointState::Active && e.adapter.trim() != ADAPTER_NAME)
            .map(|e| OutputDevice { is_default: e.id == default, name: e.friendly_name, id: e.id })
            .collect())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err("system audio capture is not implemented on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACTL: &str = "Sink #0\n\tState: RUNNING\n\tName: alsa_output.pci-0000_00_1f.3.analog-stereo\n\tDescription: Built-in Audio Analog Stereo\n\tDriver: module-alsa-card.c\n\tProperties:\n\t\tdevice.description = \"Built-in Audio\"\n\nSink #7\n\tState: SUSPENDED\n\tName: bluez_output.AA_BB.1\n\tDescription: \n\nSink #9\n\tName: alsa_output.usb-Headset_\u{00e7}\u{00e3}o-00.analog-stereo\n\tDescription: USB Headset \u{201c}Gaming\u{201d} with a very long product name that keeps going\n";

    #[test]
    fn pactl_sinks_parse_with_ids_defaults_and_fallback_names() {
        let list = parse_pactl_sinks(PACTL, "bluez_output.AA_BB.1");
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, "alsa_output.pci-0000_00_1f.3.analog-stereo");
        assert_eq!(list[0].name, "Built-in Audio Analog Stereo");
        assert!(!list[0].is_default);
        assert_eq!(list[1].name, "bluez_output.AA_BB.1", "empty description falls back to the id");
        assert!(list[1].is_default);
        assert!(list[2].name.contains("very long"));
        assert!(parse_pactl_sinks("", "").is_empty());
    }

    #[test]
    fn selection_resolution_never_substitutes_a_missing_device() {
        let list = parse_pactl_sinks(PACTL, "bluez_output.AA_BB.1");
        assert_eq!(resolve("", &list), Resolution::Default(Some(list[1].clone())));
        assert_eq!(resolve(&list[2].id, &list), Resolution::Selected(list[2].clone()));
        assert_eq!(resolve("gone.sink", &list), Resolution::Missing("gone.sink".into()));
        assert_eq!(resolve("", &[]), Resolution::Default(None));
    }
}
