#pragma once
// Validated latest-value controller state. HmdDriver serializes cache access
// between the sensor thread and SteamVR frame thread with its input mutex.
#include "CardboardWire.h"
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>

namespace cbpp {
struct ControllerInput {
    uint64_t session = 0;
    uint32_t sequence = 0;
    uint32_t age_us = 0;
    uint8_t hand = 0;
    bool tracked = false;
    uint32_t buttons = 0;
    std::array<float, wire::kControllerScalarCount> scalars{};
};

inline bool IsSignedInput(std::size_t i) {
    return i == wire::TrackpadX || i == wire::TrackpadY ||
           i == wire::StickX || i == wire::StickY;
}

inline uint64_t ReadInputLE(const uint8_t* p, unsigned int count) {
    uint64_t n = 0;
    for (unsigned int i = 0; i < count; ++i) n |= uint64_t(p[i]) << (8 * i);
    return n;
}

// Parses one complete datagram; malformed input leaves the caller's state intact.
inline bool ParseControllerInput(const uint8_t* p, std::size_t n, ControllerInput& out) {
    if (!p || n != wire::kControllerInputBytes || p[0] != wire::kControllerInputTag ||
        p[1] != wire::kControllerInputVersion || ReadInputLE(p + 2, 2) != n ||
        p[20] > 1 || (p[21] & ~wire::kControllerTrackedFlag) || p[22] || p[23]) return false;
    ControllerInput v;
    v.session = ReadInputLE(p + 4, 8);
    v.sequence = uint32_t(ReadInputLE(p + 12, 4));
    v.age_us = uint32_t(ReadInputLE(p + 16, 4));
    v.hand = p[20];
    v.tracked = (p[21] & wire::kControllerTrackedFlag) != 0;
    v.buttons = uint32_t(ReadInputLE(p + 24, 4));
    if (!v.session || v.age_us >= wire::kControllerInputTimeoutMs * 1000 ||
        v.buttons >> wire::kControllerBooleanCount) return false;
    for (std::size_t i = 0; i < v.scalars.size(); ++i) {
        const uint32_t bits = uint32_t(ReadInputLE(p + 28 + 4 * i, 4));
        float x;
        static_assert(sizeof(x) == sizeof(bits), "wire floats are IEEE f32");
        std::memcpy(&x, &bits, sizeof(x));
        if (!std::isfinite(x) || x > 1.f || x < (IsSignedInput(i) ? -1.f : 0.f)) return false;
        v.scalars[i] = x;
    }
    if (!v.tracked) {
        v.buttons = 0;
        v.scalars.fill(0);
    }
    out = v;
    return true;
}

class ControllerInputCache {
public:
    bool Accept(const uint8_t* p, std::size_t n, int64_t now_ms) {
        ControllerInput v;
        if (!ParseControllerInput(p, n, v)) return false;
        auto& r = hands_[v.hand];
        if (r.has_value) {
            if (v.session == r.value.session) {
                // Sequence numbers never wrap within a session.
                if (v.sequence <= r.value.sequence) return false;
            } else {
                if (now_ms - r.received_ms < wire::kControllerInputTimeoutMs ||
                    v.session == r.retired_session) return false;
                r.retired_session = r.value.session;
            }
        }
        r.value = v;
        r.received_ms = now_ms;
        r.has_value = true;
        return true;
    }

    bool Get(int hand, int64_t now_ms, ControllerInput& out, double& time_offset) const {
        if (hand < 0 || hand > 1) return false;
        const auto& r = hands_[hand];
        if (!r.has_value) return false;
        const int64_t elapsed = now_ms - r.received_ms;
        if (elapsed < 0 || elapsed * 1000 + r.value.age_us >=
                wire::kControllerInputTimeoutMs * 1000) return false;
        out = r.value;
        time_offset = -(double(elapsed) * .001 + double(out.age_us) * .000001);
        return out.tracked;
    }
private:
    struct Record {
        ControllerInput value;
        int64_t received_ms = 0;
        uint64_t retired_session = 0;
        bool has_value = false;
    };
    std::array<Record, 2> hands_{};
};

enum class HandDeviceKind { Buttons = 0, Curl = 1, Full = 2 };
// Which producer drives the emulated controller. `HandTracking` is the camera
// pipeline; `Gamepad` is a physical controller whose normalized state the
// bridge maps into the same 0x14 snapshots. The two are mutually exclusive per
// session: only one may own the Buttons variant, or both would publish clicks
// into the same actions.
enum class ControllerMode { HandTracking = 0, Gamepad = 1 };
struct InputCapabilities {
    bool enabled = true;
    bool capacitive = false;
    bool full = true;
    ControllerMode mode = ControllerMode::HandTracking;
};
// Gamepad mode has no finger data, so the curl and Full variants have nothing
// to publish: the selected variant is the plain controller one. Hand tracking
// keeps the existing Full/Curl/Buttons choice untouched.
inline HandDeviceKind SelectedHandDevice(const InputCapabilities& c) {
    if (c.mode == ControllerMode::Gamepad) return HandDeviceKind::Buttons;
    return c.full ? HandDeviceKind::Full : c.capacitive ? HandDeviceKind::Curl : HandDeviceKind::Buttons;
}
// Provider and mock host share the outgoing-before-incoming publication order.
template<class Callback>
inline void ForEachHandVariantInPublishOrder(const InputCapabilities& c, Callback callback) {
    const int selected = static_cast<int>(SelectedHandDevice(c));
    for (int pass = 0; pass < 2; ++pass)
        for (int hand = 0; hand < 2; ++hand)
            for (int kind = 0; kind < 3; ++kind) {
                if ((kind == selected) != (pass == 1)) continue;
                callback(hand, static_cast<HandDeviceKind>(kind));
            }
}

struct HandOwnership {
    bool connected = false;
    bool valid = false;
};
inline HandOwnership ResolveHandOwnership(HandDeviceKind kind, const InputCapabilities& c,
                                          bool pose_valid, bool input_valid) {
    const bool selected = c.enabled && kind == SelectedHandDevice(c);
    return {selected, selected && pose_valid && (kind == HandDeviceKind::Full || input_valid)};
}

// Full-hand gameplay ownership is structural, not an option: when Full finger
// tracking is active the skeleton is the hand's only gesture-derived input
// interface (VRChat driver guide: never expose two interfaces that both
// produce clicks/grabs at the same time). System click, pose, skeleton and the
// five finger-curl scalars remain; every other boolean and action scalar is
// suppressed. No setting or preset can re-enable the conflicting interface.
// Enforced after transport validation, before any OpenVR update.
inline ControllerInput ApplyHandInputPolicy(ControllerInput v, HandDeviceKind kind,
                                           const InputCapabilities& c) {
    if (c.mode == ControllerMode::Gamepad) {
        // The gamepad producer has no curls and no capacitive touch. Clear the
        // finger scalars rather than publishing zeros that would read as a
        // fully open hand, and let every other leaf through unchanged.
        for (unsigned i = wire::FingerThumb; i <= wire::FingerPinky; ++i) v.scalars[i] = 0;
        return v;
    }
    if (kind == HandDeviceKind::Full) {
        v.buttons &= uint32_t(1) << wire::SystemClick;
        for (std::size_t i = 0; i < v.scalars.size(); ++i)
            if (i < wire::FingerThumb || i > wire::FingerPinky) v.scalars[i] = 0;
    }
    if (!c.capacitive) {
        for (unsigned i = wire::FingerThumb; i <= wire::FingerPinky; ++i) v.scalars[i] = 0;
    }
    return v;
}
} // namespace cbpp
