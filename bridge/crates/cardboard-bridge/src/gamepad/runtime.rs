//! The gamepad runtime: polls the OS source, resolves the active device, maps
//! to 0x14 snapshots and publishes them to the driver.
//!
//! Everything here is split into a pure [`PadEngine`] (all decisions) and a
//! thin [`publish`] transport, so the whole pipeline can be exercised without a
//! socket or a controller.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use super::bindings::PadBindingSet;
use super::device::{PadCaps, PadConnection, PadFamily};
use super::device_registry::DeviceRegistry;
use super::map::{PadHand, PadMapper};
use super::schema::{PadSource, PadState};

/// How often a PC pad is polled. 125 Hz matches the XInput report rate and is
/// well under one frame at any refresh rate; polling faster only burns CPU.
pub const POLL_INTERVAL: Duration = Duration::from_millis(8);

/// A pad that has been quiet this long still gets a heartbeat snapshot, so the
/// driver's 350 ms expiry never drops a connected-but-idle controller.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(100);

/// One device as the UI lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct PadDeviceView {
    pub list_key: String,
    pub name: String,
    pub family: PadFamily,
    pub connection: PadConnection,
    pub source: PadSource,
    pub connected: bool,
    pub active: bool,
    pub caps: PadCaps,
}

/// Everything the UI needs from one engine tick, pushed as plain data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PadView {
    pub devices: Vec<PadDeviceView>,
    pub active_state: Option<PadState>,
    pub active_key: String,
    pub cleared_rows: Vec<usize>,
    /// Set once when the active device disappears. A flag, not a sentence: the
    /// page owns the wording.
    pub notice_disconnected: bool,
}

/// Pure pipeline: registry + mapper + binding resolution.
#[derive(Debug)]
pub struct PadEngine {
    registry: DeviceRegistry,
    mapper: PadMapper,
    bindings: PadBindingSet,
    hand: PadHand,
    mode_gamepad: bool,
    last_publish: Option<Instant>,
    last_published_state: Option<PadState>,
    pending_notice: bool,
    last_view: PadView,
}

impl PadEngine {
    pub fn new(bindings: PadBindingSet, hand: PadHand, mode_gamepad: bool) -> PadEngine {
        let registry = DeviceRegistry::new(bindings.active_device.clone());
        PadEngine {
            registry,
            mapper: PadMapper::new(),
            bindings,
            hand,
            mode_gamepad,
            last_publish: None,
            last_published_state: None,
            pending_notice: false,
            last_view: PadView::default(),
        }
    }

    pub fn bindings(&self) -> &PadBindingSet {
        &self.bindings
    }

    pub fn set_bindings(&mut self, bindings: PadBindingSet) {
        self.bindings = bindings;
    }

    pub fn set_hand(&mut self, hand: PadHand) {
        self.hand = hand;
    }

    pub fn hand(&self) -> PadHand {
        self.hand
    }

    pub fn set_mode(&mut self, gamepad: bool) {
        if self.mode_gamepad != gamepad {
            self.mode_gamepad = gamepad;
            // Leaving the mode must not leave a held button published.
            self.mapper.release_all();
        }
    }

    pub fn mode_gamepad(&self) -> bool {
        self.mode_gamepad
    }

    pub fn registry(&self) -> &DeviceRegistry {
        &self.registry
    }

    pub fn registry_mut(&mut self) -> &mut DeviceRegistry {
        &mut self.registry
    }

    pub fn mapper_mut(&mut self) -> &mut PadMapper {
        &mut self.mapper
    }

    pub fn view(&self) -> &PadView {
        &self.last_view
    }

    /// Registers a device that just appeared. Returns the pruned rows so the
    /// caller can notify the user rather than silently dropping bindings.
    #[allow(clippy::too_many_arguments)]
    pub fn device_connected(
        &mut self,
        name: &str,
        vendor: u16,
        product: u16,
        family: PadFamily,
        connection: PadConnection,
        source: PadSource,
        caps: PadCaps,
        device_id: u32,
        now: Instant,
    ) -> Vec<usize> {
        let key = self.registry.connected_device(
            name,
            vendor,
            product,
            family,
            connection,
            source,
            caps,
            device_id,
            micros(now),
        );
        let mut cleared = Vec::new();
        if self.registry.active().map(|e| e.list_key()) == Some(key) {
            let mut next = self.bindings.clone();
            cleared = next.prune_to_caps(&caps);
            if !cleared.is_empty() {
                self.bindings = next;
            }
        }
        cleared
    }

    /// A device went away. Returns true when it was the active one, in which
    /// case a neutral snapshot must be published before anything else.
    pub fn device_disconnected(&mut self, source: PadSource, device_id: u32) -> bool {
        let active = self.registry.disconnected_device(source, device_id);
        if active {
            self.pending_notice = true;
            self.mapper.release_all();
        }
        active
    }

    /// Feeds one sample. Returns the snapshots to publish (one per driven hand)
    /// only when something should actually go on the wire.
    pub fn on_state(&mut self, state: PadState, now: Instant) -> Vec<(u8, super::super::net::controller_input::ControllerInput)> {
        let now_us = micros(now);
        let active = self.registry.accept(state, now_us);
        if !active || !self.mode_gamepad {
            return Vec::new();
        }
        let key = self
            .registry
            .active()
            .map(|e| e.key())
            .unwrap_or_default();
        let rows = self.bindings.rows_for(&key);
        // The sample is published the moment it arrives, so its age is zero by
        // construction. Gaps are the driver's 350 ms expiry to detect, not
        // something to guess at here.
        let age_us = 0;
        let mut out = Vec::new();
        for hand in self.hand.hands() {
            let snapshot = self.mapper.step(&state, &rows, *hand, now_us, age_us);
            out.push((*hand as u8, snapshot));
        }
        self.last_published_state = Some(state);
        self.last_publish = Some(now);
        out
    }

    /// Emits a neutral snapshot for the active device (disconnect, mode exit).
    pub fn neutral_snapshots(&mut self, now: Instant) -> Vec<(u8, super::super::net::controller_input::ControllerInput)> {
        let Some(device) = self
            .registry
            .active()
            .map(|e| (e.identity.source, e.device_id))
            .or_else(|| self.last_publish.and(self.last_published_state).map(|s| (s.source, s.device_id)))
        else {
            return Vec::new();
        };
        let neutral = PadState::neutral(device.0, device.1, micros(now));
        let key = self
            .registry
            .active()
            .map(|e| e.key())
            .unwrap_or_else(|| self.registry.preferred().to_string());
        let rows = self.bindings.rows_for(&key);
        self.mapper.release_all();
        let mut out = Vec::new();
        for hand in self.hand.hands() {
            out.push((
                *hand as u8,
                self.mapper.step(&neutral, &rows, *hand, micros(now), 0),
            ));
        }
        out
    }

    /// True when a snapshot is due: either a sample has arrived that has not
    /// been published (phone frames arrive on the telemetry thread, so they are
    /// held here until this tick) or the pad is connected and nothing has gone
    /// out for a while. The second case is what keeps an idle-but-connected pad
    /// valid inside the driver's 350 ms window.
    pub fn keepalive_due(&self, now: Instant) -> bool {
        if !self.mode_gamepad || self.registry.active().is_none() {
            return false;
        }
        let pending = self.registry.active().and_then(|e| e.last_state);
        let unpublished = match (&pending, &self.last_published_state) {
            (Some(p), Some(last)) => p.timestamp_us != last.timestamp_us,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if unpublished {
            return true;
        }
        self.last_publish
            .map(|t| now.duration_since(t) >= KEEPALIVE_INTERVAL)
            .unwrap_or(false)
    }

    /// Builds the keepalive from the last known state.
    pub fn keepalive(&mut self, now: Instant) -> Vec<(u8, super::super::net::controller_input::ControllerInput)> {
        let Some(state) = self.registry.active_state() else {
            return Vec::new();
        };
        // Re-stamp the cached sample: nothing changed, and the driver must see
        // a fresh timestamp or it would expire a pad that is still connected.
        let fresh = PadState { timestamp_us: micros(now), ..state };
        self.on_state(fresh, now)
    }

    /// Expires phone devices and returns their keys.
    pub fn expire(&mut self, now: Instant) -> Vec<String> {
        self.registry.expire(micros(now))
    }

    /// Refreshes the UI snapshot. Called by the host on its own cadence; the
    /// engine keeps the data, this just flattens it.
    pub fn refresh_view(&mut self) -> &PadView {
        let active_key = self.registry.active().map(|e| e.list_key()).unwrap_or_default();
        let devices = self
            .registry
            .entries()
            .iter()
            .map(|e| PadDeviceView {
                list_key: e.list_key(),
                name: e.identity.name.clone(),
                family: e.identity.family,
                connection: e.identity.connection,
                source: e.identity.source,
                connected: e.connected,
                active: e.list_key() == active_key,
                caps: e.caps,
            })
            .collect();
        self.last_view = PadView {
            devices,
            active_state: self.registry.active_state(),
            active_key,
            cleared_rows: Vec::new(),
            notice_disconnected: std::mem::take(&mut self.pending_notice),
        };
        &self.last_view
    }
}

fn micros(now: Instant) -> u64 {
    // Monotonic since the engine's process start; only differences matter and
    // only within this process, so an arbitrary epoch is correct.
    use std::sync::OnceLock;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(|| now);
    now.duration_since(epoch).as_micros() as u64
}

/// Sends one snapshot to the driver's sensor port. The 0x14 codec lives in
/// `net::controller_input`; this only owns the socket.
pub fn publish(socket: &UdpSocket, snapshot: &crate::net::controller_input::ControllerInput) -> std::io::Result<()> {
    snapshot.send(socket)
}

/// Starts the pad runtime thread. It polls whatever OS source this build has,
/// expires phone devices, publishes queued samples and sends a keepalive so an
/// idle-but-connected pad never trips the driver's 350 ms expiry.
///
/// The thread exists in every build and costs nothing while Controller Mode is
/// hand tracking: it sleeps and re-checks the mode.
pub fn spawn(state: crate::app::SharedState) {
    std::thread::Builder::new()
        .name("cardboard-pad".into())
        .spawn(move || run(state))
        .ok();
}

fn run(state: crate::app::SharedState) {
    let socket = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(err) => {
            if let Ok(mut s) = state.lock() {
                s.push_log(format!("gamepad socket failed: {err}"));
            }
            return;
        }
    };
    let mut source = PlatformSource::new();
    loop {
        let now = Instant::now();
        let mut out = Vec::new();
        {
            let Ok(mut s) = state.lock() else {
                std::thread::sleep(POLL_INTERVAL);
                continue;
            };
            if !s.gamepad_mode {
                // Leaving the mode must not leave a held button published.
                if s.pad_engine.mode_gamepad() {
                    s.pad_engine.set_mode(false);
                    let neutral = s.pad_engine.neutral_snapshots(now);
                    drop(s);
                    for (_, snapshot) in neutral {
                        let _ = publish(&socket, &snapshot);
                    }
                    std::thread::sleep(POLL_INTERVAL);
                    continue;
                }
                drop(s);
                std::thread::sleep(POLL_INTERVAL);
                continue;
            }
            s.pad_engine.set_mode(true);

            for key in s.pad_engine.expire(now) {
                s.push_log(format!("gamepad {key} went quiet and was released"));
            }
            let ticks = source.poll(now);
            for tick in ticks {
                match tick {
                    SourceTick::Connected(pad) => {
                        let cleared = s.pad_engine.device_connected(
                            &pad.name,
                            pad.vendor,
                            pad.product,
                            pad.family,
                            pad.connection,
                            pad.source,
                            pad.caps,
                            pad.device_id,
                            now,
                        );
                        if !cleared.is_empty() {
                            s.pad_cleared_rows = cleared;
                        }
                    }
                    SourceTick::Disconnected(source, device_id) => {
                        if s.pad_engine.device_disconnected(source, device_id) {
                            s.push_log("gamepad disconnected, releasing its inputs".into());
                        }
                    }
                    SourceTick::State(sample) => out.extend(s.pad_engine.on_state(sample, now)),
                }
            }
            if s.pad_engine.keepalive_due(now) {
                out.extend(s.pad_engine.keepalive(now));
            }
            s.pad_engine.refresh_view();
            s.pad_view = s.pad_engine.view().clone();
            // The engine hands the disconnect notice over exactly once, and
            // this thread is the one that runs the tick. Park it in AppState so
            // the UI poller is the consumer, not whichever thread was faster.
            if s.pad_view.notice_disconnected {
                s.pad_notice_pending = true;
                s.pad_view.notice_disconnected = false;
            }
        }
        for (_, snapshot) in out {
            // A failed send is either a transient socket buffer issue (the
            // next tick retries) or a missing driver (nothing to send to). The
            // loop never stops on it: hand tracking must keep working.
            let _ = publish(&socket, &snapshot);
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// One item the OS source produced this tick.
#[derive(Debug, Clone)]
pub enum SourceTick {
    Connected(PlatformPad),
    Disconnected(PadSource, u32),
    State(PadState),
}

/// One pad as the OS layer reports it, ready for the registry.
#[derive(Debug, Clone)]
pub struct PlatformPad {
    pub device_id: u32,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub family: PadFamily,
    pub connection: PadConnection,
    pub caps: PadCaps,
    pub source: PadSource,
}

/// The OS poller for this build.
///
/// On a platform without a backend `poll` yields nothing, which the UI shows as
/// "no controllers found" rather than as an error.
pub struct PlatformSource {
    #[cfg(target_os = "linux")]
    linux: LinuxSource,
    #[cfg(target_os = "windows")]
    windows: super::windows::XInputSource,
    /// Ids reported as connected last tick, so a departure is noticed exactly
    /// once.
    present: Vec<(PadSource, u32)>,
    /// Deadline for the next connection scan.
    next_scan: Option<Instant>,
}

impl PlatformSource {
    pub fn new() -> PlatformSource {
        PlatformSource {
            #[cfg(target_os = "linux")]
            linux: LinuxSource::new(),
            #[cfg(target_os = "windows")]
            windows: super::windows::XInputSource::new(),
            present: Vec::new(),
            next_scan: None,
        }
    }

    /// Devices seen this tick, in registry terms.
    pub fn poll(&mut self, now: Instant) -> Vec<SourceTick> {
        let mut ticks = Vec::new();
        let mut seen: Vec<(PadSource, u32)> = Vec::new();
        let scan = self
            .next_scan
            .map(|t| now >= t)
            .unwrap_or(true);
        if scan {
            self.next_scan = Some(now + SCAN_INTERVAL);
        }

        #[cfg(target_os = "linux")]
        {
            let (pads, samples) = self.linux.poll(now, scan);
            for pad in pads {
                seen.push((pad.source, pad.device_id));
                ticks.push(SourceTick::Connected(pad));
            }
            for sample in samples {
                seen.push((sample.source, sample.device_id));
                ticks.push(SourceTick::State(sample));
            }
        }

        #[cfg(target_os = "windows")]
        {
            if scan {
                for slot in super::windows::poll_slots() {
                    let (device_id, name, family, connection, caps) = super::windows::describe(&slot);
                    seen.push((PadSource::Pc, device_id));
                    ticks.push(SourceTick::Connected(PlatformPad {
                        device_id,
                        name,
                        vendor: 0x045e,
                        product: 0,
                        family,
                        connection,
                        caps,
                        source: PadSource::Pc,
                    }));
                }
            }
            for sample in self.windows.poll(micros(now)) {
                seen.push((sample.source, sample.device_id));
                ticks.push(SourceTick::State(sample));
            }
        }

        for gone in self.present.iter().copied() {
            if !seen.contains(&gone) {
                ticks.push(SourceTick::Disconnected(gone.0, gone.1));
            }
        }
        self.present = seen;
        ticks
    }
}

/// Linux poller state: open devices keyed by path, rescanned on a slow tick so
/// a pad plugged in later is picked up without restarting the bridge.
#[cfg(target_os = "linux")]
pub struct LinuxSource {
    pads: Vec<super::linux::OpenPad>,
}

#[cfg(target_os = "linux")]
impl LinuxSource {
    pub fn new() -> LinuxSource {
        LinuxSource { pads: Vec::new() }
    }

    fn poll(&mut self, now: Instant, scan: bool) -> (Vec<PlatformPad>, Vec<PadState>) {
        let mut found = Vec::new();
        if scan {
            let (discovered, _denied) = super::linux::scan();
            for pad in discovered {
                if self.pads.iter().any(|open| open.pad.path == pad.path) {
                    continue;
                }
                let device_id = super::linux::device_id_for(&pad.path);
                let open = match super::linux::OpenPad::open(pad.clone(), device_id) {
                    Ok(open) => open,
                    Err(_) => continue,
                };
                if super::linux::set_nonblocking(&open).is_err() {
                    continue;
                }
                self.pads.push(open);
                found.push(PlatformPad {
                    device_id,
                    name: pad.name.clone(),
                    vendor: pad.vendor,
                    product: pad.product,
                    family: pad.family(),
                    connection: pad.connection(),
                    caps: pad.caps,
                    source: PadSource::Pc,
                });
            }
        }
        let mut samples = Vec::new();
        let mut alive = Vec::new();
        let stamp = micros(now);
        for mut pad in std::mem::take(&mut self.pads) {
            match pad.poll(stamp) {
                Ok(states) => {
                    samples.extend(states);
                    alive.push(pad);
                }
                // A read error on evdev means the device is gone; dropping it
                // here makes the next scan reopen it if it comes back.
                Err(_) => {}
            }
        }
        self.pads = alive;
        (found, samples)
    }
}

/// How often the OS source rescans for new devices.
pub const SCAN_INTERVAL: Duration = Duration::from_millis(1000);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::schema::{PadAxis, PadButton, PAD_AXIS_COUNT};

    fn caps() -> PadCaps {
        PadCaps::default()
    }

    fn engine() -> PadEngine {
        PadEngine::new(PadBindingSet::default(), PadHand::Right, true)
    }

    fn register(e: &mut PadEngine, now: Instant, id: u32) {
        e.device_connected(
            "Xbox Wireless Controller",
            0x045e,
            0x0b12,
            PadFamily::Xbox,
            PadConnection::Bluetooth,
            PadSource::Pc,
            caps(),
            id,
            now,
        );
    }

    fn press(a: bool) -> PadState {
        PadState::build(
            PadSource::Pc,
            1,
            0,
            if a { 1 << PadButton::A as u32 } else { 0 },
            [0.0; PAD_AXIS_COUNT],
            None,
            true,
            true,
        )
    }

    #[test]
    fn nothing_is_published_in_hand_mode() {
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        e.set_mode(false);
        assert!(e.on_state(press(true), now).is_empty());
    }

    #[test]
    fn a_press_is_published_for_the_selected_hand_only() {
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        let out = e.on_state(press(true), now);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 1);
        assert_eq!(out[0].1.hand, 1);
        assert_eq!(out[0].1.buttons & (1 << 5), 1 << 5);
    }

    #[test]
    fn both_hands_receive_identical_data_when_both_is_selected() {
        let mut e = engine();
        e.set_hand(PadHand::Both);
        let now = Instant::now();
        register(&mut e, now, 1);
        let out = e.on_state(press(true), now);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].1.buttons, out[1].1.buttons);
        assert_ne!(out[0].1.hand, out[1].1.hand);
    }

    #[test]
    fn a_disconnect_produces_a_neutral_snapshot_that_releases_everything() {
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        let pressed = e.on_state(press(true), now);
        assert_ne!(pressed[0].1.buttons, 0);
        assert!(e.device_disconnected(PadSource::Pc, 1));
        let neutral = e.neutral_snapshots(now);
        assert_eq!(neutral[0].1.buttons, 0);
        assert!(neutral[0].1.tracked);
    }

    #[test]
    fn keepalive_is_due_only_for_a_connected_pad_after_the_interval() {
        let mut e = engine();
        let now = Instant::now();
        assert!(!e.keepalive_due(now), "no device yet");
        register(&mut e, now, 1);
        // Nothing published yet, but the connect itself leaves no sample.
        assert!(!e.keepalive_due(now), "nothing published yet");
        e.on_state(press(true), now);
        assert!(!e.keepalive_due(now + KEEPALIVE_INTERVAL / 2));
        assert!(e.keepalive_due(now + KEEPALIVE_INTERVAL * 2));
        let out = e.keepalive(now + KEEPALIVE_INTERVAL * 2);
        assert_eq!(out.len(), 1);
        assert!(!e.keepalive_due(now + KEEPALIVE_INTERVAL * 2), "the keepalive resets the timer");
    }

    #[test]
    fn a_sample_the_runtime_has_not_shipped_is_published_without_waiting() {
        // Phone frames arrive on the telemetry thread, which never sends. A new
        // sample must therefore be recognised as pending, or phone input would
        // only reach the driver on the next 100 ms keepalive.
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        e.on_state(press(true), now);
        assert!(!e.keepalive_due(now), "just published");
        // A fresh sample lands in the registry without being published here.
        let fresh = PadState { timestamp_us: 999_999, ..press(false) };
        let _ = e.registry_mut().accept(fresh, 999_999);
        assert!(e.keepalive_due(now), "an unpublished sample is due immediately");
        let out = e.keepalive(now);
        assert_eq!(out.len(), 1);
        assert!(!e.keepalive_due(now), "publishing settles it");
    }

    #[test]
    fn a_device_with_incompatible_caps_prunes_bindings_on_connect() {
        let mut e = engine();
        let now = Instant::now();
        let cleared = e.device_connected(
            "Tiny pad",
            0x1234,
            0x0001,
            PadFamily::Generic,
            PadConnection::Usb,
            PadSource::Pc,
            PadCaps { buttons: 1 << PadButton::A as u32, axes: 0, hat: false },
            1,
            now,
        );
        assert!(cleared.contains(&8), "stick rows cannot stay bound");
        assert_eq!(e.bindings().row(8).input, super::super::schema::PadInput::None);
        assert!(e.bindings().row(2).is_bound(), "A survives");
    }

    #[test]
    fn the_view_lists_devices_and_marks_the_active_one() {
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        register(&mut e, now, 2);
        let view = e.refresh_view().clone();
        assert_eq!(view.devices.len(), 2);
        assert_eq!(view.devices.iter().filter(|d| d.active).count(), 1);
        assert!(e.on_state(press(true), now).len() <= 2);
        let view = e.refresh_view().clone();
        assert!(view.devices.iter().any(|d| d.name.contains("Xbox")));
        assert_eq!(view.active_state.map(|s| s.device_id), Some(1));
    }

    #[test]
    fn the_disconnect_notice_is_delivered_once() {
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        e.on_state(press(true), now);
        e.device_disconnected(PadSource::Pc, 1);
        assert!(e.refresh_view().notice_disconnected);
        assert!(!e.refresh_view().notice_disconnected, "shown once");
    }

    #[test]
    fn leaving_gamepad_mode_releases_held_buttons() {
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        assert_ne!(e.on_state(press(true), now)[0].1.buttons, 0);
        e.set_mode(false);
        e.set_mode(true);
        // Back in gamepad mode with the button still physically held: the
        // mapper must not republish it without a release.
        let out = e.on_state(press(true), now);
        assert_eq!(out[0].1.buttons & (1 << 5), 0);
        e.on_state(press(false), now);
        let out = e.on_state(press(true), now);
        assert_eq!(out[0].1.buttons & (1 << 5), 1 << 5);
    }

    #[test]
    fn axis_values_reach_the_wire_through_the_engine() {
        let mut e = engine();
        let now = Instant::now();
        register(&mut e, now, 1);
        let mut axes = [0.0; PAD_AXIS_COUNT];
        axes[PadAxis::LeftX as usize] = 0.9;
        let state = PadState::build(PadSource::Pc, 1, 0, 0, axes, None, true, true);
        let out = e.on_state(state, now);
        assert!(out[0].1.scalars[6] > 0.5);
    }
}
