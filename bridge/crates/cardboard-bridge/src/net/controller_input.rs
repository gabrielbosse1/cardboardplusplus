//! Versioned controller snapshots on the existing bridge -> driver sensor UDP
//! channel. The codec mirrors CardboardWire.h without using native struct layout.
use std::net::UdpSocket;

pub const TAG: u8 = 0x14;
pub const VERSION: u8 = 1;
pub const BOOLEAN_COUNT: usize = 12;
pub const SCALAR_COUNT: usize = 13;
pub const PACKET_BYTES: usize = 80;
pub const TIMEOUT_MS: u32 = 350;

#[derive(Clone, Debug, PartialEq)]
pub struct ControllerInput {
    pub session: u64,
    pub sequence: u32,
    pub age_us: u32,
    pub hand: u8,
    pub tracked: bool,
    pub buttons: u32,
    /// Trigger value, grip value/force, trackpad X/Y/force, stick X/Y,
    /// thumb/index/middle/ring/pinky curl.
    pub scalars: [f32; SCALAR_COUNT],
}

impl ControllerInput {
    pub fn encode(&self) -> Option<[u8; PACKET_BYTES]> {
        if self.session == 0 || self.hand > 1 || self.age_us >= TIMEOUT_MS * 1000
            || self.buttons >> BOOLEAN_COUNT != 0
            || self.scalars.iter().enumerate().any(|(i, &x)| {
                !x.is_finite() || x > 1.0 || x < if matches!(i, 3 | 4 | 6 | 7) { -1.0 } else { 0.0 }
            })
        {
            return None;
        }
        let mut p = [0u8; PACKET_BYTES];
        p[0] = TAG;
        p[1] = VERSION;
        p[2..4].copy_from_slice(&(PACKET_BYTES as u16).to_le_bytes());
        p[4..12].copy_from_slice(&self.session.to_le_bytes());
        p[12..16].copy_from_slice(&self.sequence.to_le_bytes());
        p[16..20].copy_from_slice(&self.age_us.to_le_bytes());
        p[20] = self.hand;
        p[21] = u8::from(self.tracked);
        if self.tracked {
            p[24..28].copy_from_slice(&self.buttons.to_le_bytes());
            for (i, x) in self.scalars.iter().enumerate() {
                p[28 + 4 * i..32 + 4 * i].copy_from_slice(&x.to_le_bytes());
            }
        }
        Some(p)
    }

    pub fn send(&self, socket: &UdpSocket) -> std::io::Result<()> {
        let p = self.encode().ok_or_else(|| std::io::Error::new(
            std::io::ErrorKind::InvalidInput, "invalid controller snapshot"))?;
        socket.send_to(&p, (std::net::Ipv4Addr::LOCALHOST, super::SENSOR_PORT))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> ControllerInput {
        ControllerInput { session: 0x0807060504030201, sequence: 0x0c0b0a09,
            age_us: 1000, hand: 1, tracked: true, buttons: 0x805,
            scalars: std::array::from_fn(|i| if i == 3 { -0.5 } else { 0.25 }) }
    }

    #[test]
    fn golden_bytes_match_driver_fixture() {
        let p = sample().encode().unwrap();
        let fixture: Vec<u8> = include_str!("../../../../../driver_cardboardplusplus/tests/fixtures/controller_input_v1.hex")
            .split_whitespace().map(|s| u8::from_str_radix(s, 16).unwrap()).collect();
        assert_eq!(p.as_slice(), fixture.as_slice());
        assert_eq!(&p[..28], &[0x14, 1, 80, 0, 1, 2, 3, 4, 5, 6, 7, 8,
            9, 10, 11, 12, 0xe8, 3, 0, 0, 1, 1, 0, 0, 5, 8, 0, 0]);
        for i in 0..SCALAR_COUNT {
            let bytes = if i == 3 { [0, 0, 0, 0xbf] } else { [0, 0, 0x80, 0x3e] };
            assert_eq!(&p[28+4*i..32+4*i], &bytes);
        }
    }

    #[test]
    fn invalid_values_are_never_transmitted() {
        let s = sample();
        for i in 0..SCALAR_COUNT {
            for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.01, 1.01] {
                let mut bad = s.clone(); bad.scalars[i] = x;
                assert!(bad.encode().is_none());
            }
        }
        let mut bad = s.clone(); bad.hand = 2; assert!(bad.encode().is_none());
        let mut bad = s.clone(); bad.session = 0; assert!(bad.encode().is_none());
        let mut bad = s.clone(); bad.age_us = TIMEOUT_MS*1000; assert!(bad.encode().is_none());
        let mut bad = s; bad.buttons = 1 << BOOLEAN_COUNT; assert!(bad.encode().is_none());
    }

    #[test]
    fn loss_packet_neutralizes_every_output() {
        let mut s = sample(); s.tracked = false;
        let p = s.encode().unwrap();
        assert_eq!(p[21], 0);
        assert!(p[24..].iter().all(|&b| b == 0));
    }

    #[test]
    fn driver_profiles_match_component_paths_and_hand_identity() {
        let profiles = [
            include_str!("../../../../../driver_cardboardplusplus/resources/input/controller_profile.json"),
            include_str!("../../../../../driver_cardboardplusplus/resources/input/curl_controller_profile.json"),
            include_str!("../../../../../driver_cardboardplusplus/resources/input/hand_profile.json"),
        ];
        let components = include_str!("../../../../../driver_cardboardplusplus/include/HandInputComponents.h");
        let leaf_tables = components.split("template<class API>").next().unwrap();
        for (variant, text) in profiles.iter().enumerate() {
            let profile: serde_json::Value = serde_json::from_str(text).unwrap();
            let sources = profile["input_source"].as_object().unwrap();
            assert_eq!(sources.contains_key("/input/skeleton/left"), variant != 0);
            for leaf in leaf_tables.split('"').filter(|s| s.starts_with("/input/")) {
                if variant == 0 && leaf.starts_with("/input/finger/") { continue; }
                let parent = leaf.rsplit_once('/').unwrap().0;
                assert!(sources.contains_key(leaf) || sources.contains_key(parent), "missing {leaf}");
            }
            if variant == 2 {
                assert_eq!(profile["controller_type"], "cardboardplusplus_hand");
                assert!(profile.get("compatibility_mode_controller_type").is_none());
                assert!(profile.get("default_bindings").is_none());
            } else {
                assert_eq!(profile["compatibility_mode_controller_type"], "knuckles");
            }
        }
    }

    #[test]
    fn sends_exact_snapshot_to_existing_sensor_channel() {
        let receiver = UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, super::super::SENSOR_PORT)).unwrap();
        receiver.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        let sender = UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let sample = sample();
        sample.send(&sender).unwrap();
        let mut received = [0u8; PACKET_BYTES + 1];
        let (n, peer) = receiver.recv_from(&mut received).unwrap();
        assert_eq!(n, PACKET_BYTES);
        assert!(peer.ip().is_loopback());
        assert_eq!(&received[..n], sample.encode().unwrap().as_slice());
    }

    #[test]
    fn constants_match_locked_header() {
        let header = include_str!("../../../../../driver_cardboardplusplus/include/CardboardWire.h");
        for expected in ["kControllerInputTag = 0x14", "kControllerInputVersion = 1",
            "kControllerBooleanCount = 12", "kControllerScalarCount = 13",
            "kControllerInputBytes = 80", "kControllerInputTimeoutMs = 350"] {
            assert!(header.contains(expected), "{expected}");
        }
    }
}
