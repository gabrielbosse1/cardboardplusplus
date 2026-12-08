#pragma once
// Fake SteamVR input/host sinks exercise production parsing, component creation,
// transition publication, ownership and Partial skeleton generation without a runtime.
#include "HandInputComponents.h"
#include "PartialHandSkeleton.h"
#include <cstdio>
#include <cstdlib>
#include <map>
#include <string>
#include <vector>
#include <limits>
#include <fstream>

namespace controller_input_tests {

static void Check(bool ok, const char* message) {
    if (!ok) { std::fprintf(stderr, "== FAIL %s\n", message); std::exit(1); }
}
struct FakeInput {
    struct Event { std::string path; float value; double offset; };
    std::map<vr::VRInputComponentHandle_t, std::string> paths;
    std::vector<Event> events;
    std::vector<vr::EVRScalarUnits> units;
    int skeletons = 0;
    vr::EVRSkeletalTrackingLevel level = vr::VRSkeletalTracking_Estimated;
    bool fail = false;
    bool fail_update = false;
    vr::EVRInputError Add(const char* path, vr::VRInputComponentHandle_t* handle) {
        if (fail) return vr::VRInputError_InvalidParam;
        *handle = paths.size() + 1;
        paths[*handle] = path;
        return vr::VRInputError_None;
    }
    vr::EVRInputError CreateBooleanComponent(vr::PropertyContainerHandle_t, const char* path, vr::VRInputComponentHandle_t* handle) {
        return Add(path, handle);
    }
    vr::EVRInputError CreateScalarComponent(vr::PropertyContainerHandle_t, const char* path, vr::VRInputComponentHandle_t* handle,
                                          vr::EVRScalarType type, vr::EVRScalarUnits unit) {
        Check(type == vr::VRScalarType_Absolute, "all input scalars are absolute");
        units.push_back(unit);
        return Add(path, handle);
    }
    vr::EVRInputError CreateSkeletonComponent(vr::PropertyContainerHandle_t, const char* path, const char* skeleton,
        const char* base, vr::EVRSkeletalTrackingLevel fidelity, const vr::VRBoneTransform_t*, uint32_t count,
        vr::VRInputComponentHandle_t* handle) {
        ++skeletons; level = fidelity;
        Check(count == 31 && std::string(base) == "/pose/raw", "skeleton count and base path");
        Check(std::string(skeleton) == "/skeleton/hand/right", "right hand skeleton path");
        return Add(path, handle);
    }
    vr::EVRInputError UpdateBooleanComponent(vr::VRInputComponentHandle_t h, bool value, double offset) {
        if (fail_update) return vr::VRInputError_InvalidParam;
        events.push_back({paths.at(h), value ? 1.f : 0.f, offset}); return vr::VRInputError_None;
    }
    vr::EVRInputError UpdateScalarComponent(vr::VRInputComponentHandle_t h, float value, double offset) {
        if (fail_update) return vr::VRInputError_InvalidParam;
        events.push_back({paths.at(h), value, offset}); return vr::VRInputError_None;
    }
};
using Packet = std::array<uint8_t, wire::kControllerInputBytes>;
static void Put(Packet& p, std::size_t offset, uint64_t n, unsigned bytes) {
    for (unsigned i = 0; i < bytes; ++i) p[offset+i] = uint8_t(n >> (i*8));
}
static Packet Golden() {
    Packet p{};
    p[0] = 0x14; p[1] = 1; p[2] = 80;
    for (int i = 0; i < 12; ++i) p[4+i] = uint8_t(i+1);
    Put(p,16,1000,4); p[20] = 1; p[21] = 1; Put(p,24,0x805,4);
    for (std::size_t i = 0; i < wire::kControllerScalarCount; ++i)
        Put(p,28+4*i,i == 3 ? 0xbf000000 : 0x3e800000,4);
    return p;
}
static void test_packet_validation_and_ordering() {
    auto p = Golden();
    std::ifstream fixture("driver_cardboardplusplus/tests/fixtures/controller_input_v1.hex");
    Check(bool(fixture), "shared golden fixture exists");
    for (uint8_t expected : p) {
        unsigned actual = 0;
        fixture >> std::hex >> actual;
        Check(bool(fixture) && actual == expected, "shared golden fixture matches C++ bytes");
    }
    cbpp::ControllerInput out;
    Check(cbpp::ParseControllerInput(p.data(),p.size(),out), "golden bridge packet parsed");
    Check(out.session == 0x0807060504030201ULL && out.sequence == 0x0c0b0a09 &&
          out.hand == 1 && out.buttons == 0x805 && out.age_us == 1000, "golden fields match Rust");
    for (std::size_t i = 0; i < out.scalars.size(); ++i)
        Check(out.scalars[i] == (i == 3 ? -.5f : .25f), "golden floats match Rust");
    for (std::size_t n = 0; n < p.size(); ++n)
        Check(!cbpp::ParseControllerInput(p.data(), n, out), "all truncations rejected");
    const auto good = out;
    for (const auto offset : {0,1,2,20,21,22,23,27}) {
        auto bad = p; bad[offset] = 0xff;
        Check(!cbpp::ParseControllerInput(bad.data(),bad.size(),out), "bad header rejected");
        Check(out.sequence == good.sequence && out.session == good.session, "failure preserves destination");
    }
    for (std::size_t i = 0; i < wire::kControllerScalarCount; ++i)
        for (const auto bits : {0x7fc00000u,0x7f800000u,0xff800000u,0x40000000u,0xc0000000u}) {
            auto bad=p; Put(bad,28+4*i,bits,4);
            Check(!cbpp::ParseControllerInput(bad.data(),bad.size(),out), "nonfinite and out-of-range floats rejected");
        }
    cbpp::ControllerInputCache cache;
    double offset = 0;
    Check(cache.Accept(p.data(),p.size(),100), "first snapshot accepted");
    Check(!cache.Accept(p.data(),p.size(),101), "duplicate cannot refresh timeout");
    Check(cache.Get(1,110,out,offset) && std::abs(offset + .011) < 1e-9, "sample and arrival age included in time offset");
    Check(!cache.Get(1,449,out,offset), "stale input expires independently of skeleton");
    auto older=p; Put(older,12,1,4);
    Check(!cache.Accept(older.data(),older.size(),500), "out-of-order sequence rejected even after timeout");
    auto next=p; Put(next,4,33,8); Put(next,12,0,4);
    Check(!cache.Accept(next.data(),next.size(),200), "session cannot steal a live hand");
    Check(cache.Accept(next.data(),next.size(),500), "new sender session admitted after timeout");
    Check(!cache.Accept(p.data(),p.size(),1000), "retired session cannot resurrect a gesture");
    next[21] = 0; Put(next,12,1,4);
    Check(cache.Accept(next.data(),next.size(),510), "explicit loss snapshot accepted");
    Check(!cache.Get(1,511,out,offset), "explicit loss releases state");
    Check(!cache.Get(-1,511,out,offset) && !cache.Get(2,511,out,offset), "invalid hand lookup rejected");
    std::puts("== PASS controller wire validation, timing, sequence and session tests");
}
static void test_component_sets_and_edges() {
    for (const auto kind : {cbpp::HandDeviceKind::Buttons,cbpp::HandDeviceKind::Curl,cbpp::HandDeviceKind::Full}) {
        FakeInput api;
        cbpp::HandInputComponents<FakeInput> components;
        Check(components.Create(&api,1,kind,1,nullptr,31), "component creation succeeds");
        const bool skeleton = kind != cbpp::HandDeviceKind::Buttons;
        Check(api.paths.size() == (skeleton ? 26u : 20u), "all leaf components and optional skeleton created");
        Check(api.skeletons == (skeleton ? 1 : 0), "no skeleton in pure controller");
        if (skeleton) Check(api.level == (kind == cbpp::HandDeviceKind::Full ? vr::VRSkeletalTracking_Full : vr::VRSkeletalTracking_Partial), "honest fixed skeleton fidelity");
        Check(api.units[3] == vr::VRScalarUnits_NormalizedTwoSided &&
              api.units[0] == vr::VRScalarUnits_NormalizedOneSided, "axis and trigger ranges");
        cbpp::ControllerInput state;
        components.Publish(&api,state,0,true);
        api.events.clear();
        state.buttons = 1 << wire::TriggerClick; state.scalars[wire::TriggerValue] = .75f;
        components.Publish(&api,state,-.015,true);
        Check(api.events.size() == 2, "one press and one scalar change");
        Check(api.events[0].offset == -.015 && api.events[1].offset == -.015, "time offsets reach OpenVR unchanged");
        components.Publish(&api,state,-.016,true);
        Check(api.events.size() == 2, "held input does not repeat");
        components.Publish(&api,state,0,false);
        Check(api.events.size() == 4 && api.events.back().value == 0, "stale device releases boolean and scalar");
        components.Publish(&api,state,0,true);
        Check(api.events.size() == 4, "held gesture cannot press on reacquisition");
        state.buttons = 0; state.scalars.fill(0);
        components.Publish(&api,state,0,true);
        state.buttons = 1 << wire::TriggerClick;
        components.Publish(&api,state,0,true);
        Check(api.events.size() == 5, "release rearms a new press");
    }
    {
        FakeInput api;
        cbpp::HandInputComponents<FakeInput> components;
        components.Create(&api,1,cbpp::HandDeviceKind::Buttons,1,nullptr,31);
        cbpp::ControllerInput state;
        components.Publish(&api,state,0,true);
        state.buttons = 1 << wire::TriggerClick;
        state.scalars[wire::TriggerValue] = .5f;
        components.Publish(&api,state,0,true);
        api.events.clear(); api.fail_update = true;
        components.Publish(&api,state,0,false);
        Check(api.events.empty(), "failed releases are not counted as published");
        api.fail_update = false;
        components.Publish(&api,state,0,false);
        Check(api.events.size() == 2 && api.events[0].value == 0 && api.events[1].value == 0,
              "failed boolean and scalar releases are retried");
    }
    FakeInput failed; failed.fail = true;
    cbpp::HandInputComponents<FakeInput> components;
    Check(!components.Create(&failed,1,cbpp::HandDeviceKind::Full,1,nullptr,31), "creation failures are not silently reported as usable");
    std::puts("== PASS component sets, fixed fidelity, edges, release and rearm tests");
}
static void test_ownership_and_full_suppression() {
    cbpp::InputCapabilities c;
    cbpp::HandOwnership host[2][3]{};
    for (int selection : {2,0,1,2,1,0,2}) {
        c.full = selection == 2; c.capacitive = selection != 0;
        cbpp::ForEachHandVariantInPublishOrder(c,[&](int hand,cbpp::HandDeviceKind kind) {
            host[hand][static_cast<int>(kind)] = cbpp::ResolveHandOwnership(kind,c,true,true);
            for (int h = 0; h < 2; ++h) {
                int connected=0, valid=0;
                for (auto value : host[h]) { connected += value.connected; valid += value.valid; }
                Check(connected <= 1 && valid <= 1, "outgoing disconnected before incoming publishes");
            }
        });
        Check(host[0][selection].valid && host[1][selection].valid, "selected device owns each hand");
    }
    // Structural invariant: whenever the Full device publishes, it is the
    // hand's ONLY gesture-derived interface. There is no flag left to vary —
    // suppression holds for every capability combination.
    cbpp::ControllerInput raw; raw.buttons = (1 << wire::kControllerBooleanCount)-1; raw.scalars.fill(1);
    for (int capacitive : {0, 1}) {
        c.full = true; c.capacitive = capacitive != 0;
        const auto safe = cbpp::ApplyHandInputPolicy(raw,cbpp::HandDeviceKind::Full,c);
        Check(safe.buttons == (1 << wire::SystemClick), "Full permits only the system boolean, unconditionally");
        for (std::size_t i = 0; i < safe.scalars.size(); ++i)
            Check(safe.scalars[i] == (i >= wire::FingerThumb && i <= wire::FingerPinky && c.capacitive ? 1.f : 0.f),
                  "Full suppresses all thresholdable action scalars, unconditionally");
        Check(cbpp::ApplyHandInputPolicy(raw,cbpp::HandDeviceKind::Curl,c).buttons == raw.buttons, "Partial retains bindings");
    }
    c.full = true; c.capacitive = false;
    for (const float x : cbpp::ApplyHandInputPolicy(raw,cbpp::HandDeviceKind::Full,c).scalars)
        Check(x == 0, "curl publication independently disabled");
    c.enabled = false;
    for (int k = 0; k < 3; ++k) {
        const auto owner = cbpp::ResolveHandOwnership(static_cast<cbpp::HandDeviceKind>(k),c,true,true);
        Check(!owner.connected && !owner.valid, "global disable disconnects all variants");
    }
    std::puts("== PASS exclusive ownership and structural Full single-interface tests");
}
// Controller Mode: gamepad mode must reuse the exact same emulated Knuckles
// device and component set. There is no second driver, no second profile, and
// no second component table; only which producer owns the Buttons variant
// changes. These tests pin that contract.
static void test_controller_mode_selection() {
    cbpp::InputCapabilities c;
    // Hand tracking keeps the existing Full/Curl/Buttons ladder untouched.
    c.mode = cbpp::ControllerMode::HandTracking;
    c.full = true;
    Check(cbpp::SelectedHandDevice(c) == cbpp::HandDeviceKind::Full, "hand tracking: Full when full tracking is on");
    c.full = false; c.capacitive = true;
    Check(cbpp::SelectedHandDevice(c) == cbpp::HandDeviceKind::Curl, "hand tracking: Curl when capacitive only");
    c.capacitive = false;
    Check(cbpp::SelectedHandDevice(c) == cbpp::HandDeviceKind::Buttons, "hand tracking: Buttons as the floor");
    // Gamepad mode always selects Buttons: a pad has no finger data, so the
    // richer variants would have nothing to publish. The leftover capability
    // flags must not re-select them.
    c.mode = cbpp::ControllerMode::Gamepad;
    c.full = true; c.capacitive = true;
    Check(cbpp::SelectedHandDevice(c) == cbpp::HandDeviceKind::Buttons, "gamepad: Buttons regardless of hand flags");
    c.full = false; c.capacitive = false;
    Check(cbpp::SelectedHandDevice(c) == cbpp::HandDeviceKind::Buttons, "gamepad: Buttons with hand flags off");
    // Exactly one variant owns each hand, in both modes, through the shared
    // publish-order helper.
    for (auto mode : {cbpp::ControllerMode::HandTracking, cbpp::ControllerMode::Gamepad}) {
        for (int full : {0, 1}) {
            for (int capacitive : {0, 1}) {
                c.mode = mode; c.full = full != 0; c.capacitive = capacitive != 0; c.enabled = true;
                cbpp::HandOwnership host[2][3]{};
                cbpp::ForEachHandVariantInPublishOrder(c, [&](int hand, cbpp::HandDeviceKind kind) {
                    host[hand][static_cast<int>(kind)] = cbpp::ResolveHandOwnership(kind, c, true, true);
                    for (int h = 0; h < 2; ++h) {
                        int connected = 0, valid = 0;
                        for (auto value : host[h]) { connected += value.connected; valid += value.valid; }
                        Check(connected <= 1 && valid <= 1, "mode change never publishes from two variants");
                    }
                });
                const int selected = static_cast<int>(cbpp::SelectedHandDevice(c));
                Check(host[0][selected].valid && host[1][selected].valid, "the selected variant owns both hands");
            }
        }
    }
    std::puts("== PASS controller mode selection and single-owner invariant");
}
// A gamepad snapshot must reach the same component set as a hand snapshot:
// buttons as digital presses, triggers and sticks as analog scalars, and the
// finger curls cleared because a pad cannot curl a finger.
static void test_gamepad_snapshot_uses_knuckles_components() {
    cbpp::InputCapabilities c;
    c.mode = cbpp::ControllerMode::Gamepad;
    c.full = true; c.capacitive = true;
    cbpp::ControllerInput pad;
    pad.session = 1; pad.sequence = 1;
    pad.buttons = (1u << wire::TriggerClick) | (1u << wire::AClick) | (1u << wire::StickClick);
    pad.scalars.fill(0.f);
    pad.scalars[wire::TriggerValue] = 0.75f;
    pad.scalars[wire::TriggerTouch] = 0.75f;
    pad.scalars[wire::GripValue] = 0.5f;
    pad.scalars[wire::GripForce] = 0.5f;
    pad.scalars[wire::StickX] = -0.25f;
    pad.scalars[wire::StickY] = 0.5f;
    const auto safe = cbpp::ApplyHandInputPolicy(pad, cbpp::SelectedHandDevice(c), c);
    Check(safe.buttons == pad.buttons, "gamepad buttons reach the Knuckles booleans unchanged");
    Check(safe.scalars[wire::TriggerValue] == 0.75f, "trigger value reaches the analog leaf");
    Check(safe.scalars[wire::StickX] == -0.25f, "stick X stays signed");
    for (unsigned i = wire::FingerThumb; i <= wire::FingerPinky; ++i)
        Check(safe.scalars[i] == 0.f, "no fabricated finger curl from a gamepad");
    // Hand tracking must be unaffected by the gamepad branch.
    c.mode = cbpp::ControllerMode::HandTracking;
    c.full = false; c.capacitive = true;
    const auto hand = cbpp::ApplyHandInputPolicy(pad, cbpp::SelectedHandDevice(c), c);
    Check(hand.buttons == pad.buttons, "hand tracking still publishes every boolean");
    Check(hand.scalars[wire::StickX] == -0.25f, "hand tracking still publishes the stick");
    std::puts("== PASS gamepad snapshot reuses Knuckles components and clears curls only");
}
static void test_controller_pose_carries_wrist_rotation() {
    const float a = std::sqrt(.5f);
    const float root_pos[3] = {1,2,3}, root_q[4] = {a,0,0,a};
    const float wrist_pos[3] = {.1f,0,0}, wrist_q[4] = {a,a,0,0};
    float target_offset[3], target_rotation[4];
    cbpp::RotateHandPoint(root_q,wrist_pos,target_offset);
    cbpp::MultiplyHandQuat(root_q,wrist_q,target_rotation);
    for (int hand = 0; hand < 2; ++hand) {
        const auto& bind = hand == 0 ? kOpenHandLeft[1] : kOpenHandRight[1];
        for (const auto kind : {cbpp::HandDeviceKind::Buttons, cbpp::HandDeviceKind::Curl}) {
            const auto pose = cbpp::ComposeHandDeviceTransform(hand,kind,root_pos,root_q,wrist_pos,wrist_q);
            float composed_offset[3], composed_rotation[4];
            cbpp::RotateHandPoint(pose.rotation,bind.pos,composed_offset);
            cbpp::MultiplyHandQuat(pose.rotation,bind.rot,composed_rotation);
            for (int j = 0; j < 3; ++j)
                Check(std::abs(pose.position[j]+composed_offset[j]-root_pos[j]-target_offset[j]) < 1e-6,
                      "controller base plus bind wrist matches measured wrist position");
            for (int j = 0; j < 4; ++j)
                Check(std::abs(composed_rotation[j]-target_rotation[j]) < 1e-6,
                      "controller base carries wrist and head rotations exactly once");
        }
        const auto full = cbpp::ComposeHandDeviceTransform(hand,cbpp::HandDeviceKind::Full,root_pos,root_q,wrist_pos,wrist_q);
        for (int j = 0; j < 3; ++j) Check(full.position[j] == root_pos[j], "Full root position remains unchanged");
        for (int j = 0; j < 4; ++j) Check(full.rotation[j] == root_q[j], "Full leaves wrist rotation in the skeleton");
    }
    std::puts("== PASS controller and Full base-pose composition tests");
}

// Changing the bridge wrist anchor must translate, not rescale or rotate, the
// driver device pose in every mode. Bone-local transforms remain unchanged.
static void test_depth_anchor_translation() {
    const float q[4] = {0.9238795f, 0.f, 0.38268343f, 0.f};
    const float p1[3] = {0.1f, -0.2f, -0.4f};
    const float p2[3] = {0.1f, -0.2f, -0.7f};
    for (int hand = 0; hand < 2; ++hand) {
        const auto& wrist = hand == 0 ? kOpenHandLeft[1] : kOpenHandRight[1];
        for (const auto kind : {cbpp::HandDeviceKind::Buttons, cbpp::HandDeviceKind::Curl, cbpp::HandDeviceKind::Full}) {
            const auto a = cbpp::ComposeHandDeviceTransform(hand, kind, p1, q, wrist.pos, wrist.rot);
            const auto b = cbpp::ComposeHandDeviceTransform(hand, kind, p2, q, wrist.pos, wrist.rot);
            for (int j=0; j<3; ++j)
                Check(std::abs((b.position[j]-a.position[j])-(p2[j]-p1[j])) < 1e-6f,
                      "depth anchor translation survives driver composition");
            for (int j=0; j<4; ++j)
                Check(std::abs(a.rotation[j]-b.rotation[j]) < 1e-6f,
                      "depth anchor does not alter device orientation");
        }
    }
    std::puts("== PASS depth anchor translation across all hand modes");
}

static void test_partial_skeleton_properties() {
    for (int hand = 0; hand < 2; ++hand) {
        cbpp::ControllerInput state;
        vr::VRBoneTransform_t baseline[31], bones[31];
        cbpp::BuildPartialHandSkeleton(hand,state,baseline);
        for (int step = 0; step <= 20; ++step) {
            state.scalars.fill(step / 20.f);
            cbpp::BuildPartialHandSkeleton(hand,state,bones);
            Check(bones[0].orientation.w == 1 && bones[0].position.v[0] == 0 &&
                  bones[0].position.v[1] == 0 && bones[0].position.v[2] == 0, "Partial root identity");
            for (int i = 0; i < 31; ++i) {
                const auto q = bones[i].orientation;
                const float norm = q.w*q.w+q.x*q.x+q.y*q.y+q.z*q.z;
                Check(std::isfinite(norm) && std::abs(norm-1) < 1e-4, "Partial quaternions finite and unit");
                if (i < 26) for (int j = 0; j < 3; ++j)
                    Check(bones[i].position.v[j] == baseline[i].position.v[j], "Partial segment lengths are constant");
            }
        }
    }
    std::puts("== PASS Partial skeleton root, length and quaternion properties");
}

static void test_raw_pose_parity_and_forward_skeleton() {
    const int parent[31] = {-1,0,1,2,3,4,1,6,7,8,9,1,11,12,13,14,1,16,17,18,19,1,21,22,23,24,0,0,0,0,0};
    const int last_knuckle[5] = {4,9,14,19,24};

    // Left/Right /pose/raw -> BONE_WRIST bind entries match Valve's Index
    // raw-pose convention and mirror cleanly across the YZ plane.
    Check(std::abs(kOpenHandLeft[1].pos[0] + kOpenHandRight[1].pos[0]) < 1e-6f, "bind wrist pos.x mirrors");
    Check(std::abs(kOpenHandLeft[1].pos[1] - kOpenHandRight[1].pos[1]) < 1e-6f, "bind wrist pos.y matches");
    Check(std::abs(kOpenHandLeft[1].pos[2] - kOpenHandRight[1].pos[2]) < 1e-6f, "bind wrist pos.z matches");
    Check(kOpenHandLeft[1].pos[2] > 0.15f, "bind wrist sits near controller rear (+Z)");
    Check(std::abs(kOpenHandLeft[1].rot[0] - kOpenHandRight[1].rot[0]) < 1e-6f, "bind wrist rot.w matches");
    Check(std::abs(kOpenHandLeft[1].rot[1] - kOpenHandRight[1].rot[1]) < 1e-6f, "bind wrist rot.x matches");
    Check(std::abs(kOpenHandLeft[1].rot[2] + kOpenHandRight[1].rot[2]) < 1e-6f, "bind wrist rot.y mirrors");
    Check(std::abs(kOpenHandLeft[1].rot[3] + kOpenHandRight[1].rot[3]) < 1e-6f, "bind wrist rot.z mirrors");
    for (int j = 0; j < 3; ++j) {
        Check(std::abs(kOpenHandLeft[1].pos[j] - kGripLimitLeft[1].pos[j]) < 1e-6f, "left open/fist wrist pos match");
        Check(std::abs(kOpenHandRight[1].pos[j] - kGripLimitRight[1].pos[j]) < 1e-6f, "right open/fist wrist pos match");
    }
    for (int j = 0; j < 4; ++j) {
        Check(std::abs(kOpenHandLeft[1].rot[j] - kGripLimitLeft[1].rot[j]) < 1e-6f, "left open/fist wrist rot match");
        Check(std::abs(kOpenHandRight[1].rot[j] - kGripLimitRight[1].rot[j]) < 1e-6f, "right open/fist wrist rot match");
    }

    // Sample non-identity tracking-space roots (non-zero position + 3D rotation).
    const float s = std::sqrt(0.5f);
    const float sample_quats[4][4] = {
        {1.f, 0.f, 0.f, 0.f},
        {s, 0.f, s, 0.f},
        {0.5f, -0.5f, 0.5f, 0.5f},
        {0.36f, 0.48f, -0.64f, 0.48f},
    };
    const float sample_positions[3][3] = {
        {-0.18f, -0.12f, -0.45f},
        {0.27f, 0.14f, -0.62f},
        {-0.05f, 0.31f, -0.38f},
    };

    // Full 31-bone Left/Right YZ-mirror parity across OpenHandPose.h and GripLimit.h.
    for (int table_idx = 0; table_idx < 2; ++table_idx) {
        const auto* left_tbl = table_idx == 0 ? kOpenHandLeft : kGripLimitLeft;
        const auto* right_tbl = table_idx == 0 ? kOpenHandRight : kGripLimitRight;
        float pos_l[31][3]{}, rot_l[31][4]{}, pos_r[31][3]{}, rot_r[31][4]{};
        rot_l[0][0] = 1.f;
        rot_r[0][0] = 1.f;
        for (int i = 1; i < 31; ++i) {
            const int p = parent[i];
            float off_l[3], off_r[3];
            cbpp::RotateHandPoint(rot_l[p], left_tbl[i].pos, off_l);
            cbpp::RotateHandPoint(rot_r[p], right_tbl[i].pos, off_r);
            for (int j = 0; j < 3; ++j) {
                pos_l[i][j] = pos_l[p][j] + off_l[j];
                pos_r[i][j] = pos_r[p][j] + off_r[j];
            }
            cbpp::MultiplyHandQuat(rot_l[p], left_tbl[i].rot, rot_l[i]);
            cbpp::MultiplyHandQuat(rot_r[p], right_tbl[i].rot, rot_r[i]);
        }
        const float rx_pi[4] = {0.f, 1.f, 0.f, 0.f};
        for (int i = 0; i < 31; ++i) {
            Check(std::abs(pos_l[i][0] + pos_r[i][0]) < 1e-5f, "FK pos.x mirrors across YZ plane");
            Check(std::abs(pos_l[i][1] - pos_r[i][1]) < 1e-5f, "FK pos.y matches across YZ plane");
            Check(std::abs(pos_l[i][2] - pos_r[i][2]) < 1e-5f, "FK pos.z matches across YZ plane");
            const float q_mirror[4] = {rot_l[i][0], rot_l[i][1], -rot_l[i][2], -rot_l[i][3]};
            float want_r[4];
            if (i <= 1) {
                for (int j = 0; j < 4; ++j) want_r[j] = q_mirror[j];
            } else {
                cbpp::MultiplyHandQuat(q_mirror, rx_pi, want_r);
            }
            const float dot = std::abs(want_r[0]*rot_r[i][0] + want_r[1]*rot_r[i][1] +
                                       want_r[2]*rot_r[i][2] + want_r[3]*rot_r[i][3]);
            Check(dot > 0.9999f, "FK orientation mirrors across YZ plane with Valve right-hand basis");
        }
    }

    for (int hand = 0; hand < 2; ++hand) {
        const auto* open_tbl = hand == 0 ? kOpenHandLeft : kOpenHandRight;
        const auto* fist_tbl = hand == 0 ? kGripLimitLeft : kGripLimitRight;
        const auto& bind = open_tbl[1];
        for (const auto& raw_pos : sample_positions) {
            for (const auto& rq : sample_quats) {
                const auto buttons = cbpp::ComposeHandDeviceTransform(
                    hand, cbpp::HandDeviceKind::Buttons, raw_pos, rq, bind.pos, bind.rot);
                const auto curl = cbpp::ComposeHandDeviceTransform(
                    hand, cbpp::HandDeviceKind::Curl, raw_pos, rq, bind.pos, bind.rot);
                const auto full = cbpp::ComposeHandDeviceTransform(
                    hand, cbpp::HandDeviceKind::Full, raw_pos, rq, bind.pos, bind.rot);
                for (int j = 0; j < 3; ++j) {
                    Check(std::abs(buttons.position[j] - full.position[j]) < 1e-5f, "Buttons vs Full position parity");
                    Check(std::abs(curl.position[j] - full.position[j]) < 1e-5f, "Curl vs Full position parity");
                }
                for (int j = 0; j < 4; ++j) {
                    Check(std::abs(buttons.rotation[j] - full.rotation[j]) < 1e-5f, "Buttons vs Full rotation parity");
                    Check(std::abs(curl.rotation[j] - full.rotation[j]) < 1e-5f, "Curl vs Full rotation parity");
                }
            }
        }

        // Endpoint parity: curl=0 reproduces OpenHandPose.h, curl=1 reproduces GripLimit.h.
        for (int endpoint = 0; endpoint <= 1; ++endpoint) {
            cbpp::ControllerInput ep_state;
            ep_state.scalars.fill(static_cast<float>(endpoint));
            vr::VRBoneTransform_t ep_bones[31];
            cbpp::BuildPartialHandSkeleton(hand, ep_state, ep_bones);
            const auto* ref_tbl = endpoint == 0 ? open_tbl : fist_tbl;
            for (int i = 0; i < 31; ++i) {
                for (int j = 0; j < 3; ++j) {
                    Check(std::abs(ep_bones[i].position.v[j] - ref_tbl[i].pos[j]) < 1e-5f,
                          "Partial endpoint position matches generated table");
                }
                const float dot = std::abs(
                    ep_bones[i].orientation.w * ref_tbl[i].rot[0] +
                    ep_bones[i].orientation.x * ref_tbl[i].rot[1] +
                    ep_bones[i].orientation.y * ref_tbl[i].rot[2] +
                    ep_bones[i].orientation.z * ref_tbl[i].rot[3]);
                Check(dot > 0.9999f, "Partial endpoint orientation matches generated table");
            }
        }

        // Open hand composed in /pose/raw space points fingers forward into -Z
        // (away from the wrist at +Z) and places every aux bone on its distal knuckle.
        cbpp::ControllerInput open_state;
        vr::VRBoneTransform_t bones[31];
        cbpp::BuildPartialHandSkeleton(hand, open_state, bones);
        float fk_pos[31][3]{}, fk_rot[31][4]{};
        fk_rot[0][0] = 1.f;
        for (int i = 1; i < 31; ++i) {
            const int p = parent[i];
            const float local_pos[3] = {bones[i].position.v[0], bones[i].position.v[1], bones[i].position.v[2]};
            const float local_rot[4] = {bones[i].orientation.w, bones[i].orientation.x,
                                        bones[i].orientation.y, bones[i].orientation.z};
            float off[3];
            cbpp::RotateHandPoint(fk_rot[p], local_pos, off);
            for (int j = 0; j < 3; ++j) fk_pos[i][j] = fk_pos[p][j] + off[j];
            cbpp::MultiplyHandQuat(fk_rot[p], local_rot, fk_rot[i]);
        }
        for (int tip : {5, 10, 15, 20, 25}) {
            Check(fk_pos[tip][2] < fk_pos[1][2] - 0.05f,
                  "open-hand fingertips extend forward (-Z) from wrist in /pose/raw space");
        }

        // Non-identity tracking-space roots under SteamVR runtime composition
        // (world[0] = DriverPose_t, skeleton[0] = identity): verify both Full (0x13 wire
        // tables) and Curl (BuildPartialHandSkeleton across curl fractions) keep
        // bones[26..30] /pose/raw-relative and identical to distal knuckles {4,9,14,19,24}.
        for (float curl_val : {0.f, 0.25f, 0.5f, 0.75f, 1.f}) {
            cbpp::ControllerInput cstate;
            cstate.scalars.fill(curl_val);
            vr::VRBoneTransform_t skel[31];
            cbpp::BuildPartialHandSkeleton(hand, cstate, skel);

            for (const auto& root_pos : sample_positions) {
                for (int qi = 1; qi < 4; ++qi) {
                    const float* rq = sample_quats[qi];
                    const auto dev = cbpp::ComposeHandDeviceTransform(
                        hand, cbpp::HandDeviceKind::Curl, root_pos, rq, bind.pos, bind.rot);
                    float world_pos[31][3]{}, world_rot[31][4]{};
                    for (int j = 0; j < 3; ++j) world_pos[0][j] = dev.position[j];
                    for (int j = 0; j < 4; ++j) world_rot[0][j] = dev.rotation[j];
                    // skel[0] is identity, matching HandDriver::RunFrame.
                    Check(skel[0].orientation.w == 1.f && skel[0].position.v[0] == 0.f &&
                          skel[0].position.v[1] == 0.f && skel[0].position.v[2] == 0.f,
                          "skeleton root stays identity under non-identity DriverPose_t");
                    for (int i = 1; i < 31; ++i) {
                        const int p = parent[i];
                        const float lpos[3] = {skel[i].position.v[0], skel[i].position.v[1], skel[i].position.v[2]};
                        const float lrot[4] = {skel[i].orientation.w, skel[i].orientation.x,
                                               skel[i].orientation.y, skel[i].orientation.z};
                        float off[3];
                        cbpp::RotateHandPoint(world_rot[p], lpos, off);
                        for (int j = 0; j < 3; ++j) world_pos[i][j] = world_pos[p][j] + off[j];
                        cbpp::MultiplyHandQuat(world_rot[p], lrot, world_rot[i]);
                    }
                    for (int a = 0; a < 5; ++a) {
                        const int aux = 26 + a;
                        const int k = last_knuckle[a];
                        for (int j = 0; j < 3; ++j) {
                            Check(std::abs(world_pos[aux][j] - world_pos[k][j]) < 1e-5f,
                                  "SteamVR world aux pos matches distal knuckle under non-identity root");
                        }
                        const float dot = std::abs(
                            world_rot[aux][0]*world_rot[k][0] + world_rot[aux][1]*world_rot[k][1] +
                            world_rot[aux][2]*world_rot[k][2] + world_rot[aux][3]*world_rot[k][3]);
                        Check(dot > 0.9999f,
                              "SteamVR world aux rot matches distal knuckle under non-identity root");
                    }

                    // Also exercise Full-mode HandDriver wire consumption (root copied to
                    // DriverPose_t, bone[0] reset to identity, bones[1..30] copied verbatim).
                    const auto* wire_src = curl_val < 0.5f ? open_tbl : fist_tbl;
                    const auto full_dev = cbpp::ComposeHandDeviceTransform(
                        hand, cbpp::HandDeviceKind::Full, root_pos, rq, wire_src[1].pos, wire_src[1].rot);
                    float full_wpos[31][3]{}, full_wrot[31][4]{};
                    for (int j = 0; j < 3; ++j) full_wpos[0][j] = full_dev.position[j];
                    for (int j = 0; j < 4; ++j) full_wrot[0][j] = full_dev.rotation[j];
                    for (int i = 1; i < 31; ++i) {
                        const int p = parent[i];
                        float off[3];
                        cbpp::RotateHandPoint(full_wrot[p], wire_src[i].pos, off);
                        for (int j = 0; j < 3; ++j) full_wpos[i][j] = full_wpos[p][j] + off[j];
                        cbpp::MultiplyHandQuat(full_wrot[p], wire_src[i].rot, full_wrot[i]);
                    }
                    for (int a = 0; a < 5; ++a) {
                        const int aux = 26 + a;
                        const int k = last_knuckle[a];
                        for (int j = 0; j < 3; ++j) {
                            Check(std::abs(full_wpos[aux][j] - full_wpos[k][j]) < 1e-5f,
                                  "Full SteamVR world aux pos matches distal knuckle under non-identity root");
                        }
                        const float dot = std::abs(
                            full_wrot[aux][0]*full_wrot[k][0] + full_wrot[aux][1]*full_wrot[k][1] +
                            full_wrot[aux][2]*full_wrot[k][2] + full_wrot[aux][3]*full_wrot[k][3]);
                        Check(dot > 0.9999f,
                              "Full SteamVR world aux rot matches distal knuckle under non-identity root");
                    }
                }
            }
        }
    }
    std::puts("== PASS /pose/raw parity across Buttons/Curl/Full and forward skeleton checks");
}
// Independent mirror of sensor v1 dispatch: unknown tags cannot modify the
// stored gyro/rotation/skeleton bytes. Extended dispatch also feeds the cache.
static void test_additive_sensor_replay() {
    struct SensorV1 {
        std::array<std::vector<uint8_t>, 3> latest;
        void Apply(const std::vector<uint8_t>& p) {
            if (p.empty()) return;
            int slot = -1;
            if (p[0] == 0x10 && p.size() >= 45) slot = 0;
            else if (p[0] == 0x12 && p.size() >= 25) slot = 1;
            else if (p[0] == 0x13 && p.size() >= 879 && p[9] < 2 && p[10] == 31) slot = 2;
            if (slot >= 0) latest[slot] = p;
        }
    } old, extended;
    cbpp::ControllerInputCache cache;
    const auto golden = Golden();
    std::vector<uint8_t> input(golden.begin(), golden.end());
    std::vector<uint8_t> gyro(45, 0), rotation(25, 0), skeleton(879, 0);
    gyro[0] = 0x10; rotation[0] = 0x12; skeleton[0] = 0x13; skeleton[9] = 1; skeleton[10] = 31;
    for (unsigned i = 0; i < 100; ++i) {
        gyro[1] = rotation[1] = skeleton[1] = uint8_t(i);
        for (const auto& packet : {gyro, input, rotation, input, skeleton}) {
            const auto before = old.latest;
            old.Apply(packet); extended.Apply(packet);
            cache.Accept(packet.data(),packet.size(),i);
            Check(old.latest == extended.latest, "new input tag preserves v1 sensor replay");
            if (packet[0] == 0x14) Check(old.latest == before, "v1 parser ignores unknown controller packets");
        }
    }
    cbpp::ControllerInput state; double offset;
    Check(cache.Get(1,100,state,offset), "extended parser also receives the input state");
    Check(old.latest[0] == gyro && old.latest[1] == rotation && old.latest[2] == skeleton,
          "all v1 sensors remain intact");
    std::puts("== PASS additive sensor replay with interleaved v1 and controller packets");
}

static void Run() {
    test_additive_sensor_replay();
    test_packet_validation_and_ordering();
    test_component_sets_and_edges();
    test_ownership_and_full_suppression();
    test_controller_mode_selection();
    test_gamepad_snapshot_uses_knuckles_components();
    test_controller_pose_carries_wrist_rotation();
    test_depth_anchor_translation();
    test_partial_skeleton_properties();
    test_raw_pose_parity_and_forward_skeleton();
    std::puts("ALL CONTROLLER INPUT TESTS PASS");
}

} // namespace controller_input_tests
