//! Connected-device registry shared by every source.
//!
//! A PC pad and a phone pad are the same kind of entry here, distinguished only
//! by `source`. Selection, disconnection and the "which device is active"
//! question are answered once, so the UI and the mapper cannot disagree.

use super::device::{PadCaps, PadConnection, PadFamily, PadIdentity};
use super::schema::{PadSource, PadState};

/// How long a phone-backed device may go without a sample before it is
/// considered gone. A PC pad is polled each tick, so a missed poll is enough.
pub const PHONE_DEVICE_TIMEOUT_US: u64 = 2_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceEntry {
    pub identity: PadIdentity,
    pub caps: PadCaps,
    pub device_id: u32,
    pub connected: bool,
    /// Bridge-clock microseconds of the last accepted sample.
    pub last_seen_us: u64,
    /// Last sample, for the live panel and for a release on disconnect.
    pub last_state: Option<PadState>,
}

impl DeviceEntry {
    /// `vendor:product`, the persistence key for overrides and the preference.
    pub fn key(&self) -> String {
        self.identity.key()
    }

    /// Stable list key: the key plus the source and slot, so two identical pads
    /// (same vendor:product) are still distinguishable.
    pub fn list_key(&self) -> String {
        format!(
            "{}:{}:{}",
            match self.identity.source {
                PadSource::Pc => "pc",
                PadSource::Phone => "phone",
            },
            self.key(),
            self.device_id
        )
    }
}

/// All known devices, connected or not. Disconnected entries are kept so the
/// "reconnect" story and the stale-device notice have something to point at.
#[derive(Debug, Default, Clone)]
pub struct DeviceRegistry {
    entries: Vec<DeviceEntry>,
    active: Option<String>,
    /// Set when the user picked a device by hand. An automatic choice may move
    /// as pads come and go; an explicit one only moves when its device leaves.
    explicit: bool,
    /// Preferred `vendor:product` from the binding set. Empty means "first
    /// available"; a preferred device that disappears keeps the slot so it is
    /// reclaimed when it comes back.
    preferred: String,
}

impl DeviceRegistry {
    pub fn new(preferred: impl Into<String>) -> DeviceRegistry {
        DeviceRegistry {
            entries: Vec::new(),
            active: None,
            explicit: false,
            preferred: preferred.into(),
        }
    }

    pub fn set_preferred(&mut self, key: impl Into<String>) {
        self.preferred = key.into();
        self.reselect();
    }

    /// True once the user has picked a device by hand. An automatic choice is
    /// always allowed to yield to preference or to a pad that starts reporting
    /// input; an explicit one is not.
    pub fn is_explicit(&self) -> bool {
        self.explicit
    }

    /// The preferred device, when it is connected right now.
    fn preferred_connected(&self) -> Option<&DeviceEntry> {
        if self.preferred.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .filter(|e| e.connected && e.key() == self.preferred)
            .max_by_key(|e| e.last_seen_us)
    }

    pub fn preferred(&self) -> &str {
        &self.preferred
    }

    pub fn entries(&self) -> &[DeviceEntry] {
        &self.entries
    }

    pub fn connected(&self) -> impl Iterator<Item = &DeviceEntry> {
        self.entries.iter().filter(|e| e.connected)
    }

    pub fn active(&self) -> Option<&DeviceEntry> {
        let key = self.active.as_ref()?;
        self.entries.iter().find(|e| &e.list_key() == key && e.connected)
    }

    pub fn active_state(&self) -> Option<PadState> {
        self.active().and_then(|e| e.last_state)
    }

    /// Records a device appearing (or reappearing).
    pub fn connected_device(
        &mut self,
        name: &str,
        vendor: u16,
        product: u16,
        family: PadFamily,
        connection: PadConnection,
        source: PadSource,
        caps: PadCaps,
        device_id: u32,
        now_us: u64,
    ) -> String {
        let caps = caps.sanitized();
        let identity = PadIdentity {
            name: name.to_string(),
            vendor,
            product,
            family,
            connection,
            source,
        };
        let entry = DeviceEntry {
            identity,
            caps,
            device_id,
            connected: true,
            last_seen_us: now_us,
            last_state: None,
        };
        let key = entry.list_key();
        if let Some(existing) = self.entries.iter_mut().find(|e| e.list_key() == key) {
            *existing = entry;
        } else {
            self.entries.push(entry);
        }
        // A preferred pad reclaims the slot as soon as it appears, unless the
        // user explicitly selected something else.
        if !self.explicit {
            if let Some(preferred) = self.preferred_connected() {
                self.active = Some(preferred.list_key());
                return key;
            }
        }
        self.reselect();
        key
    }

    /// Records a device being removed. Returns true when the active device went
    /// away, which the caller turns into a neutral snapshot.
    pub fn disconnected_device(&mut self, source: PadSource, device_id: u32) -> bool {
        let was_active = self
            .active()
            .is_some_and(|e| e.identity.source == source && e.device_id == device_id);
        for entry in &mut self.entries {
            if entry.identity.source == source && entry.device_id == device_id {
                entry.connected = false;
                entry.last_state = None;
            }
        }
        if self.active.is_some() && self.active().is_none() {
            self.active = None;
            self.explicit = false;
            self.reselect();
        }
        was_active
    }

    /// Feeds one sample. Returns true when it belongs to the active device.
    pub fn accept(&mut self, state: PadState, now_us: u64) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|e| e.identity.source == state.source && e.device_id == state.device_id)
        else {
            return false;
        };
        if !self.entries[index].connected {
            return false;
        }
        self.entries[index].last_seen_us = now_us;
        self.entries[index].last_state = Some(state);
        if self.active_matches(state) {
            return true;
        }
        // An automatic choice yields to a pad the user is actually holding, and
        // to the preferred pad. An explicit choice never moves on its own.
        if self.explicit {
            return false;
        }
        let key = self.entries[index].key();
        let candidate_is_preferred = !self.preferred.is_empty() && key == self.preferred;
        let active_is_idle = self.active().map(|e| e.last_state.is_none()).unwrap_or(true);
        if candidate_is_preferred || active_is_idle {
            let list_key = self.entries[index].list_key();
            self.active = Some(list_key);
            return true;
        }
        false
    }

    fn active_matches(&self, state: PadState) -> bool {
        self.active().is_some_and(|e| {
            e.identity.source == state.source && e.device_id == state.device_id
        })
    }

    /// Re-evaluates the active device: the preferred key wins when it is
    /// connected, otherwise the first connected device that has reported a
    /// sample, otherwise the first connected device.
    fn reselect(&mut self) {
        let current_still_valid = self
            .active
            .as_ref()
            .map(|key| {
                self.entries
                    .iter()
                    .any(|e| &e.list_key() == key && e.connected)
            })
            .unwrap_or(false);
        if current_still_valid {
            // An explicit selection sticks until the device disappears.
            return;
        }
        if let Some(preferred) = self.preferred_connected() {
            self.active = Some(preferred.list_key());
            return;
        }
        let pick = self
            .entries
            .iter()
            .filter(|e| e.connected)
            .max_by_key(|e| (e.last_state.is_some(), e.last_seen_us));
        self.active = pick.map(|e| e.list_key());
    }

    /// Explicit selection from the device list. Returns false when the key does
    /// not name a connected device.
    pub fn select(&mut self, list_key: &str) -> bool {
        if self
            .entries
            .iter()
            .any(|e| e.list_key() == list_key && e.connected)
        {
            self.active = Some(list_key.to_string());
            self.explicit = true;
            true
        } else {
            false
        }
    }

    /// Expires phone devices that stopped reporting. Returns the keys that went
    /// away so the caller can release the active one.
    pub fn expire(&mut self, now_us: u64) -> Vec<String> {
        let mut gone = Vec::new();
        for entry in &mut self.entries {
            if entry.connected
                && entry.identity.source == PadSource::Phone
                && now_us.saturating_sub(entry.last_seen_us) > PHONE_DEVICE_TIMEOUT_US
            {
                entry.connected = false;
                entry.last_state = None;
                gone.push(entry.list_key());
            }
        }
        if self.active.is_some() && self.active().is_none() {
            self.active = None;
            self.reselect();
        }
        gone
    }

    /// Removes every device from one source (used when the phone drops).
    pub fn drop_source(&mut self, source: PadSource) -> Vec<String> {
        let mut gone = Vec::new();
        for entry in &mut self.entries {
            if entry.connected && entry.identity.source == source {
                entry.connected = false;
                entry.last_state = None;
                gone.push(entry.list_key());
            }
        }
        if self.active.is_some() && self.active().is_none() {
            self.active = None;
            self.reselect();
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::schema::PadButton;
    use crate::gamepad::schema::PAD_AXIS_COUNT;

    fn caps() -> PadCaps {
        PadCaps::default()
    }

    fn sample(source: PadSource, device_id: u32, a: bool) -> PadState {
        PadState::build(
            source,
            device_id,
            0,
            if a { 1 << PadButton::A as u32 } else { 0 },
            [0.0; PAD_AXIS_COUNT],
            None,
            true,
            true,
        )
    }

    fn register(reg: &mut DeviceRegistry, source: PadSource, id: u32, vendor: u16) -> String {
        reg.connected_device(
            "Pad",
            vendor,
            0x0001,
            PadFamily::Xbox,
            match source {
                PadSource::Pc => PadConnection::Usb,
                PadSource::Phone => PadConnection::PhoneBluetooth,
            },
            source,
            caps(),
            id,
            0,
        )
    }

    #[test]
    fn the_first_device_with_input_becomes_active() {
        let mut reg = DeviceRegistry::new("");
        let a = register(&mut reg, PadSource::Pc, 1, 0x045e);
        let b = register(&mut reg, PadSource::Phone, 2, 0x054c);
        assert_eq!(reg.active().map(|e| e.list_key()), Some(a.clone()));
        assert!(reg.accept(sample(PadSource::Phone, 2, true), 1_000));
        // A phone device that reported input later than the PC one wins.
        assert_eq!(reg.active().map(|e| e.list_key()), Some(b));
        assert!(!reg.accept(sample(PadSource::Pc, 1, true), 2_000));
    }

    #[test]
    fn an_explicit_selection_is_kept_while_the_device_lives() {
        let mut reg = DeviceRegistry::new("");
        let a = register(&mut reg, PadSource::Pc, 1, 0x045e);
        let b = register(&mut reg, PadSource::Phone, 2, 0x054c);
        assert!(reg.select(&b));
        reg.accept(sample(PadSource::Pc, 1, true), 5_000);
        assert_eq!(reg.active().map(|e| e.list_key()), Some(b.clone()), "selection sticks");
        assert!(!reg.select("missing"));
        assert_eq!(reg.active().map(|e| e.list_key()), Some(b));
        let _ = a;
    }

    #[test]
    fn a_preferred_key_wins_over_arrival_order() {
        let mut reg = DeviceRegistry::new("057e:0001");
        register(&mut reg, PadSource::Pc, 1, 0x045e);
        let wanted = register(&mut reg, PadSource::Phone, 2, 0x057e);
        assert_eq!(reg.active().map(|e| e.list_key()), Some(wanted));
    }

    #[test]
    fn a_preferred_device_returning_reclaims_the_slot() {
        let mut reg = DeviceRegistry::new("057e:0001");
        let wanted = register(&mut reg, PadSource::Pc, 2, 0x057e);
        let other = register(&mut reg, PadSource::Pc, 3, 0x045e);
        assert_eq!(reg.active().map(|e| e.list_key()), Some(wanted.clone()));
        assert!(reg.disconnected_device(PadSource::Pc, 2));
        assert_eq!(reg.active().map(|e| e.list_key()), Some(other));
        register(&mut reg, PadSource::Pc, 2, 0x057e);
        assert_eq!(reg.active().map(|e| e.list_key()), Some(wanted));
    }

    #[test]
    fn disconnect_reports_whether_the_active_device_left() {
        let mut reg = DeviceRegistry::new("");
        register(&mut reg, PadSource::Pc, 1, 0x045e);
        register(&mut reg, PadSource::Pc, 2, 0x054c);
        assert!(reg.disconnected_device(PadSource::Pc, 1));
        assert_eq!(reg.connected().count(), 1);
        assert!(!reg.disconnected_device(PadSource::Pc, 9));
    }

    #[test]
    fn expired_phone_devices_leave_the_list() {
        let mut reg = DeviceRegistry::new("");
        register(&mut reg, PadSource::Phone, 5, 0x054c);
        reg.accept(sample(PadSource::Phone, 5, false), 0);
        assert_eq!(reg.expire(PHONE_DEVICE_TIMEOUT_US), Vec::<String>::new());
        let gone = reg.expire(PHONE_DEVICE_TIMEOUT_US + 1);
        assert_eq!(gone.len(), 1);
        assert_eq!(reg.connected().count(), 0);
        assert!(reg.active().is_none());
    }

    #[test]
    fn a_pc_device_is_never_expired_by_time() {
        let mut reg = DeviceRegistry::new("");
        register(&mut reg, PadSource::Pc, 1, 0x045e);
        assert!(reg.expire(60_000_000).is_empty());
        assert_eq!(reg.connected().count(), 1);
    }

    #[test]
    fn dropping_the_phone_source_releases_phone_devices_only() {
        let mut reg = DeviceRegistry::new("");
        register(&mut reg, PadSource::Pc, 1, 0x045e);
        register(&mut reg, PadSource::Phone, 2, 0x054c);
        assert_eq!(reg.drop_source(PadSource::Phone).len(), 1);
        assert_eq!(reg.connected().count(), 1);
        assert_eq!(reg.active().map(|e| e.identity.source), Some(PadSource::Pc));
    }

    #[test]
    fn two_identical_pads_are_distinguishable() {
        let mut reg = DeviceRegistry::new("");
        let a = register(&mut reg, PadSource::Pc, 1, 0x045e);
        let b = register(&mut reg, PadSource::Pc, 2, 0x045e);
        assert_ne!(a, b);
        assert_eq!(reg.connected().count(), 2);
    }

    #[test]
    fn a_sample_from_an_unknown_device_is_not_active() {
        let mut reg = DeviceRegistry::new("");
        register(&mut reg, PadSource::Pc, 1, 0x045e);
        assert!(!reg.accept(sample(PadSource::Pc, 99, true), 1));
    }
}
