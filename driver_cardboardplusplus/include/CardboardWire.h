#pragma once
#include <cstddef>
#include <cstring>
// UDP wire contract for Cardboard++ (ports 42069-42074).
// Source of truth for all discovery/control strings and ports; the bridge
// (net/mod.rs) and Android app (AppConstants) mirror these values byte-for-byte.
namespace wire {
// Video (driver -> phone + localhost bridge preview) and discovery/control.
    static constexpr int kDataPort = 42069;
    static constexpr int kDiscoveryPort = 42070;
// Phone -> driver host copyr: "CARDBOARD_DISCOVERY" poll and "CARDBOARD_CAP W H"
// resolution clamp. Driver answers discovery with kDiscoveryAck.
    static constexpr char kCardboardCap[] = "CARDBOARD_CAP";
    static constexpr std::size_t kCardboardCapLen = sizeof(kCardboardCap) - 1;
    static constexpr char kDiscoveryAck[] = "ACK";
    static constexpr std::size_t kDiscoveryAckLen = sizeof(kDiscoveryAck) - 1;
// Wake ping the phone listens for while the app is backgrounded.
    static constexpr char kDiscoveryWakeup[] = "wake";
    static constexpr std::size_t kDiscoveryWakeupLen = sizeof(kDiscoveryWakeup) - 1;
// Bridge <-> driver control (UDP 42070): heartbeat, ack, config push,
// preview toggle, and periodic stats line. Prefix-matched via kXxxLen.
    static constexpr char kBridgeHeartbeat[] = "BRIDGE_HELLO";
    static constexpr std::size_t kBridgeHeartbeatLen = sizeof(kBridgeHeartbeat) - 1;
    static constexpr char kBridgeAck[] = "BRIDGE_ACK v1";
    static constexpr std::size_t kBridgeAckLen = sizeof(kBridgeAck) - 1;
    static constexpr char kBridgeCfg[] = "BRIDGE_CFG";
    static constexpr std::size_t kBridgeCfgLen = sizeof(kBridgeCfg) - 1;
    static constexpr char kBridgePreview[] = "BRIDGE_PREVIEW";
    static constexpr std::size_t kBridgePreviewLen = sizeof(kBridgePreview) - 1;
    static constexpr char kBridgeStats[] = "BRIDGE_STATS";
    static constexpr std::size_t kBridgeStatsLen = sizeof(kBridgeStats) - 1;
// Phone -> driver request for an immediate encoder keyframe (after stalls).
    static constexpr char kKeyframeReq[] = "KEYFRAME_REQ";
    static constexpr std::size_t kKeyframeReqLen = sizeof(kKeyframeReq) - 1;
// Bridge -> driver sensor forward (rotation quats originating on the phone).
    static constexpr int kSensorPort = 42074;

// How the discovery loop dispatches a datagram. The order here MUST match the
// discovery loop's if-chain (Cap, Hello, Preview, Cfg, KeyframeReq, phone
// beacon) - the tests pin it. KEYFRAME_REQ misrouted or swallowed means the
// phone stays black until the next GOP boundary, so this classifier is part
// of the black-screen surface.
enum class DiscoveryPacketKind {
    Cap,
    BridgeHello,
    BridgePreview,
    BridgeCfg,
    KeyframeReq,
    PhoneDiscovery,
    Unknown,
};

// Pure prefix classifier over the wire constants. A datagram counts as its
// command when it is at least as long as the command string and starts with
// it (strncmp semantics, mirroring the loop); shorter fragments and garbage
// are Unknown.
inline DiscoveryPacketKind ClassifyDiscoveryPacket(const char* buf, int len)
{
    if (len >= (int)kCardboardCapLen && strncmp(buf, kCardboardCap, kCardboardCapLen) == 0)
        return DiscoveryPacketKind::Cap;
    if (len >= (int)kBridgeHeartbeatLen && strncmp(buf, kBridgeHeartbeat, kBridgeHeartbeatLen) == 0)
        return DiscoveryPacketKind::BridgeHello;
    if (len >= (int)kBridgePreviewLen && strncmp(buf, kBridgePreview, kBridgePreviewLen) == 0)
        return DiscoveryPacketKind::BridgePreview;
    if (len >= (int)kBridgeCfgLen && strncmp(buf, kBridgeCfg, kBridgeCfgLen) == 0)
        return DiscoveryPacketKind::BridgeCfg;
    if (len >= (int)kKeyframeReqLen && strncmp(buf, kKeyframeReq, kKeyframeReqLen) == 0)
        return DiscoveryPacketKind::KeyframeReq;
    // Phone beacons: CARDBOARD_DISCOVERY / CARDBOARD_PHONE_HELLO.
    static constexpr char kPhoneDiscovery[] = "CARDBOARD_DISCOVERY";
    static constexpr char kPhoneHello[] = "CARDBOARD_PHONE_HELLO";
    constexpr int kDiscoveryLen = (int)sizeof(kPhoneDiscovery) - 1;
    constexpr int kHelloLen = (int)sizeof(kPhoneHello) - 1;
    if (len >= kDiscoveryLen && strncmp(buf, kPhoneDiscovery, kDiscoveryLen) == 0)
        return DiscoveryPacketKind::PhoneDiscovery;
    if (len >= kHelloLen && strncmp(buf, kPhoneHello, kHelloLen) == 0)
        return DiscoveryPacketKind::PhoneDiscovery;
    return DiscoveryPacketKind::Unknown;
}
}  // namespace wire
