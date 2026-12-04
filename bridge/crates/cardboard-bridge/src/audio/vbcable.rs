//! Identity of VB-CABLE, the third-party virtual audio cable the Windows
//! phone microphone is delivered through.
//!
//! VB-CABLE is a product of VB-Audio Software (Vincent Burel), distributed as
//! donationware from <https://vb-audio.com/Cable/>. Cardboard++ does not ship,
//! modify or rebrand it: the user installs VB-Audio's own package, and the
//! bridge plays the decoded phone microphone into the cable's playback side
//! ("CABLE Input") like any media player would. Applications record the
//! cable's capture side ("CABLE Output").
//!
//! This module is the platform-neutral half: endpoint metadata matching and
//! the error vocabulary, so the rules are unit-tested on every host. The
//! WASAPI half lives in `windows_vbcable`.
//!
//! Endpoints are identified by metadata, never by a stored endpoint ID (the
//! IDs change on reinstall):
//! - the endpoint's device interface name (`PKEY_DeviceInterface_FriendlyName`,
//!   the audio adapter) is exactly `VB-Audio Virtual Cable`. This rejects the
//!   look-alikes from the same vendor (`VB-Audio Cable A`/`B`/`C`/`D`,
//!   `VB-Audio Hi-Fi Cable`, `VB-Audio Voicemeeter VAIO`) and other vendors'
//!   cables that also name a pin "CABLE Input";
//! - the playback pin is the one named `CABLE Input`. On Windows 10/11 the
//!   cable also exposes a 16-channel line pin (`CABLE In 16ch`) that cannot be
//!   used at the same time; it is never chosen. When the user renamed the
//!   pin in the Sound control panel, the single speaker-form-factor render
//!   endpoint of the adapter is used instead;
//! - the recording pin is `CABLE Output` (or, renamed, the adapter's single
//!   capture endpoint), and it must be active: a playable cable whose output
//!   cannot be recorded is not a working microphone.
use std::fmt;

pub const PRODUCT: &str = "VB-CABLE";
pub const VENDOR: &str = "VB-Audio Software";
/// Official product/download page (VB-Audio's distribution terms ask
/// integrators to point here).
pub const DOWNLOAD_URL: &str = crate::audio::vbcable_download::OFFICIAL_PAGE;
/// `PKEY_DeviceInterface_FriendlyName` of both cable endpoints.
pub const ADAPTER_NAME: &str = "VB-Audio Virtual Cable";
/// `PKEY_Device_DeviceDesc` of the playback pin the bridge renders into.
pub const RENDER_PIN: &str = "CABLE Input";
/// `PKEY_Device_DeviceDesc` of the recording pin applications select.
pub const CAPTURE_PIN: &str = "CABLE Output";

/// The cable's second playback pin on Windows 10/11 (line level, up to 16
/// channels); mutually exclusive with `RENDER_PIN`, never used. WASAPI
/// reports it as "CABLE In 16ch", Device Manager as "CABLE In 16 Ch", so it
/// is compared ignoring case and spaces.
pub const LINE_PIN_16CH: &str = "CABLE In 16ch";

fn is_line_pin_16ch(desc: &str) -> bool {
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    squash(desc) == squash(LINE_PIN_16CH)
}

/// `EndpointFormFactor` values used for the renamed-pin fallback.
pub const FORM_FACTOR_SPEAKERS: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Render,
    Capture,
}

/// `DEVICE_STATE_*` of an audio endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointState {
    Active,
    Disabled,
    NotPresent,
    Unplugged,
}

impl EndpointState {
    pub fn from_device_state(state: u32) -> Self {
        match state {
            1 => Self::Active,
            2 => Self::Disabled,
            8 => Self::Unplugged,
            _ => Self::NotPresent,
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::NotPresent => "not present",
            Self::Unplugged => "unplugged",
        }
    }
}

/// Metadata of one audio endpoint as the OS reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Opaque endpoint ID (used to open the device, never to identify it).
    pub id: String,
    pub flow: Flow,
    pub state: EndpointState,
    /// `PKEY_Device_FriendlyName`, e.g. "CABLE Output (VB-Audio Virtual Cable)".
    pub friendly_name: String,
    /// `PKEY_Device_DeviceDesc`: the pin name, e.g. "CABLE Output".
    pub device_desc: String,
    /// `PKEY_DeviceInterface_FriendlyName`: the adapter, "VB-Audio Virtual Cable".
    pub adapter: String,
    /// `PKEY_AudioEndpoint_FormFactor`, when readable.
    pub form_factor: Option<u32>,
}

/// The two halves of the cable, both verified active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CablePair {
    pub render: Endpoint,
    pub capture: Endpoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryError {
    /// No present endpoint belongs to the VB-CABLE adapter.
    NotInstalled,
    /// The pin exists but cannot be used (disabled in Sound settings,
    /// unplugged, or left behind by an uninstall).
    Unavailable { pin: &'static str, state: EndpointState },
    /// The adapter is present but the pin was not found at all.
    PinMissing { pin: &'static str },
    /// More than one active endpoint matched; refusing to guess.
    Ambiguous { pin: &'static str, count: usize },
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(
                f,
                "{PRODUCT} ({VENDOR}) is not installed; the Windows phone microphone plays into its \
                 \"{RENDER_PIN}\" device. Download it from {DOWNLOAD_URL} (donationware), run the setup as \
                 administrator, then restart Windows"
            ),
            Self::Unavailable { pin, state } => write!(
                f,
                "{PRODUCT} is installed but its \"{pin}\" device is {}; enable it in the Windows Sound settings",
                state.describe()
            ),
            Self::PinMissing { pin } => write!(
                f,
                "{PRODUCT} is installed but has no \"{pin}\" device; reinstall it from {DOWNLOAD_URL}"
            ),
            Self::Ambiguous { pin, count } => write!(
                f,
                "{count} active {PRODUCT} \"{pin}\" devices found; disable the extras in the Windows Sound settings"
            ),
        }
    }
}

impl std::error::Error for DiscoveryError {}

fn on_adapter(e: &Endpoint) -> bool {
    e.adapter.trim() == ADAPTER_NAME
}

/// Finds one pin of the cable: by exact pin name first, then (only when no
/// endpoint carries the stock name) by the unique fallback rule.
fn find_pin<'a>(
    endpoints: &'a [Endpoint],
    flow: Flow,
    pin: &'static str,
    fallback: impl Fn(&Endpoint) -> bool,
) -> Result<&'a Endpoint, DiscoveryError> {
    let mine: Vec<&Endpoint> = endpoints
        .iter()
        .filter(|e| e.flow == flow && on_adapter(e) && e.state != EndpointState::NotPresent)
        .collect();
    let named: Vec<&Endpoint> = mine.iter().copied().filter(|e| e.device_desc.trim() == pin).collect();
    let candidates = if named.is_empty() { mine.iter().copied().filter(|e| fallback(e)).collect() } else { named };
    let active: Vec<&Endpoint> = candidates.iter().copied().filter(|e| e.state == EndpointState::Active).collect();
    match (active.len(), candidates.first()) {
        (1, _) => Ok(active[0]),
        (0, Some(e)) => Err(DiscoveryError::Unavailable { pin, state: e.state }),
        (0, None) => Err(DiscoveryError::PinMissing { pin }),
        (count, _) => Err(DiscoveryError::Ambiguous { pin, count }),
    }
}

/// Picks the VB-CABLE playback/recording pair out of every endpoint the OS
/// lists (all flows, all states).
pub fn identify(endpoints: &[Endpoint]) -> Result<CablePair, DiscoveryError> {
    if !endpoints.iter().any(|e| on_adapter(e) && e.state != EndpointState::NotPresent) {
        return Err(DiscoveryError::NotInstalled);
    }
    let render_count = endpoints
        .iter()
        .filter(|e| e.flow == Flow::Render && on_adapter(e) && e.state != EndpointState::NotPresent)
        .count();
    let render = find_pin(endpoints, Flow::Render, RENDER_PIN, |e| {
        !is_line_pin_16ch(&e.device_desc) && (e.form_factor == Some(FORM_FACTOR_SPEAKERS) || render_count == 1)
    })?;
    let capture_count = endpoints
        .iter()
        .filter(|e| e.flow == Flow::Capture && on_adapter(e) && e.state != EndpointState::NotPresent)
        .count();
    let capture = find_pin(endpoints, Flow::Capture, CAPTURE_PIN, |_| capture_count == 1)?;
    Ok(CablePair { render: render.clone(), capture: capture.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str, flow: Flow, state: EndpointState, desc: &str, adapter: &str, ff: u32) -> Endpoint {
        Endpoint {
            id: id.into(),
            flow,
            state,
            friendly_name: format!("{desc} ({adapter})"),
            device_desc: desc.into(),
            adapter: adapter.into(),
            form_factor: Some(ff),
        }
    }

    use EndpointState::*;
    use Flow::*;

    /// What a Windows 11 machine with VB-CABLE, the A+B pack, Voicemeeter,
    /// another vendor's cable and real speakers lists.
    fn crowded() -> Vec<Endpoint> {
        vec![
            ep("spk", Render, Active, "Speakers", "Realtek(R) Audio", 1),
            ep("mic", Capture, Active, "Microphone", "Realtek(R) Audio", 4),
            ep("a-in", Render, Active, "CABLE-A Input", "VB-Audio Cable A", 1),
            ep("a-out", Capture, Active, "CABLE-A Output", "VB-Audio Cable A", 2),
            ep("vm-in", Render, Active, "Voicemeeter Input", "VB-Audio Voicemeeter VAIO", 1),
            ep("hifi", Render, Active, "Hi-Fi Cable Input", "VB-Audio Hi-Fi Cable", 1),
            ep("other", Render, Active, "CABLE Input", "Virtual Audio Cable", 1),
            ep("other-out", Capture, Active, "CABLE Output", "Virtual Audio Cable", 2),
            ep("in16", Render, Active, "CABLE In 16ch", ADAPTER_NAME, 2),
            ep("in", Render, Active, "CABLE Input", ADAPTER_NAME, 1),
            ep("out", Capture, Active, "CABLE Output", ADAPTER_NAME, 2),
        ]
    }

    #[test]
    fn picks_the_real_cable_among_look_alikes() {
        let pair = identify(&crowded()).unwrap();
        assert_eq!(pair.render.id, "in");
        assert_eq!(pair.capture.id, "out");
        assert_eq!(pair.capture.friendly_name, "CABLE Output (VB-Audio Virtual Cable)");
    }

    #[test]
    fn missing_cable_is_not_installed_even_with_look_alikes() {
        let others: Vec<Endpoint> = crowded().into_iter().filter(|e| e.adapter != ADAPTER_NAME).collect();
        assert_eq!(identify(&others), Err(DiscoveryError::NotInstalled));
        assert_eq!(identify(&[]), Err(DiscoveryError::NotInstalled));
        let msg = DiscoveryError::NotInstalled.to_string();
        assert!(msg.contains(DOWNLOAD_URL) && msg.contains("VB-Audio") && msg.contains("donationware"), "{msg}");
    }

    #[test]
    fn uninstall_leftovers_count_as_not_installed() {
        let mut eps = crowded();
        for e in eps.iter_mut().filter(|e| e.adapter == ADAPTER_NAME) { e.state = NotPresent; }
        assert_eq!(identify(&eps), Err(DiscoveryError::NotInstalled));
    }

    #[test]
    fn reinstall_with_new_ids_is_found_by_metadata() {
        let mut eps = crowded();
        // The old endpoints linger as not-present; the new ones carry fresh IDs.
        for e in eps.iter_mut().filter(|e| e.adapter == ADAPTER_NAME) { e.state = NotPresent; }
        eps.push(ep("in-2", Render, Active, "CABLE Input", ADAPTER_NAME, 1));
        eps.push(ep("out-2", Capture, Active, "CABLE Output", ADAPTER_NAME, 2));
        let pair = identify(&eps).unwrap();
        assert_eq!((pair.render.id.as_str(), pair.capture.id.as_str()), ("in-2", "out-2"));
    }

    #[test]
    fn disabled_pins_are_reported_per_side() {
        let mut eps = crowded();
        eps.iter_mut().find(|e| e.id == "in").unwrap().state = Disabled;
        assert_eq!(identify(&eps), Err(DiscoveryError::Unavailable { pin: RENDER_PIN, state: Disabled }));
        let mut eps = crowded();
        eps.iter_mut().find(|e| e.id == "out").unwrap().state = Disabled;
        assert_eq!(identify(&eps), Err(DiscoveryError::Unavailable { pin: CAPTURE_PIN, state: Disabled }));
        assert!(DiscoveryError::Unavailable { pin: CAPTURE_PIN, state: Disabled }.to_string().contains("disabled"));
    }

    #[test]
    fn never_falls_back_to_the_16_channel_pin() {
        let mut eps = crowded();
        eps.retain(|e| e.id != "in");
        assert_eq!(identify(&eps), Err(DiscoveryError::PinMissing { pin: RENDER_PIN }));
        // Excluded by name, whichever spelling and form factor it reports.
        let pin = eps.iter_mut().find(|e| e.id == "in16").unwrap();
        pin.device_desc = "CABLE In 16 Ch".into();
        pin.form_factor = Some(FORM_FACTOR_SPEAKERS);
        assert_eq!(identify(&eps), Err(DiscoveryError::PinMissing { pin: RENDER_PIN }));
    }

    #[test]
    fn renamed_pins_fall_back_to_form_factor_and_uniqueness() {
        let mut eps = crowded();
        eps.iter_mut().find(|e| e.id == "in").unwrap().device_desc = "Phone mic feed".into();
        eps.iter_mut().find(|e| e.id == "out").unwrap().device_desc = "VR mic".into();
        let pair = identify(&eps).unwrap();
        assert_eq!((pair.render.id.as_str(), pair.capture.id.as_str()), ("in", "out"));
    }

    #[test]
    fn duplicate_active_cables_are_refused() {
        let mut eps = crowded();
        eps.push(ep("in-dup", Render, Active, "CABLE Input", ADAPTER_NAME, 1));
        assert_eq!(identify(&eps), Err(DiscoveryError::Ambiguous { pin: RENDER_PIN, count: 2 }));
    }

    #[test]
    fn device_states_map_from_win32_values() {
        assert_eq!(EndpointState::from_device_state(1), Active);
        assert_eq!(EndpointState::from_device_state(2), Disabled);
        assert_eq!(EndpointState::from_device_state(4), NotPresent);
        assert_eq!(EndpointState::from_device_state(8), Unplugged);
    }
}
