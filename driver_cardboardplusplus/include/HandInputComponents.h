#pragma once
// Component creation and transition-only publication shared by HandDriver and
// the fake SteamVR input sink in tests. API has the IVRDriverInput signatures.
#include "ControllerInput.h"
#include "openvr_driver.h"
#include <algorithm>
#include <array>

namespace cbpp {

// Device identity used by HandDriver::Activate. Centralized so the mock-driver
// tests can assert the full matrix without a SteamVR runtime, and so no hand
// device can silently fall back to a generic gamepad render model. Every
// variant — buttons-only, curl/Partial, and Full — exposes a Knuckles render
// model so SteamVR never substitutes a Steam Controller.
struct HandDeviceIdentity {
    const char* model_number;   // Prop_ModelNumber_String
    const char* controller_type; // Prop_ControllerType_String
    const char* input_profile;   // Prop_InputProfilePath_String
    const char* render_model;    // Prop_RenderModelName_String (never empty)
    int role;                   // TrackedControllerRole_LeftHand / _RightHand
};

inline HandDeviceIdentity HandIdentityFor(HandDeviceKind kind, int hand) {
    const bool full = kind == HandDeviceKind::Full;
    const char* knu = hand == 0
        ? "{indexcontroller}/rendermodels/valve_controller_knu_1_0_left"
        : "{indexcontroller}/rendermodels/valve_controller_knu_1_0_right";
    const char* profile =
        full ? "{cardboardplusplus}/input/hand_profile.json"
             : kind == HandDeviceKind::Curl
                 ? "{cardboardplusplus}/input/curl_controller_profile.json"
                 : "{cardboardplusplus}/input/controller_profile.json";
    return HandDeviceIdentity{
        full ? "CardboardPlusPlus Hand" : "CardboardPlusPlus Gesture Controller",
        full ? "cardboardplusplus_hand" : "cardboardplusplus_controller",
        profile,
        knu, // Knuckles render model for every variant, including Full.
        hand == 0 ? vr::TrackedControllerRole_LeftHand : vr::TrackedControllerRole_RightHand,
    };
}

static constexpr const char* kInputBooleanPaths[wire::kControllerBooleanCount] = {
    "/input/system/click", "/input/system/touch", "/input/trigger/click", "/input/trigger/touch",
    "/input/grip/touch", "/input/a/click", "/input/a/touch", "/input/b/click", "/input/b/touch",
    "/input/trackpad/touch", "/input/thumbstick/click", "/input/thumbstick/touch"
};
static constexpr const char* kInputScalarPaths[wire::kControllerScalarCount] = {
    "/input/trigger/value", "/input/grip/value", "/input/grip/force", "/input/trackpad/x",
    "/input/trackpad/y", "/input/trackpad/force", "/input/thumbstick/x", "/input/thumbstick/y",
    "/input/finger/thumb", "/input/finger/index", "/input/finger/middle", "/input/finger/ring",
    "/input/finger/pinky"
};

template<class API> class HandInputComponents {
public:
    bool Create(API* api, vr::PropertyContainerHandle_t props, HandDeviceKind kind, int hand,
                const vr::VRBoneTransform_t* grip, uint32_t bone_count) {
        boolean_sent_.fill(false);
        scalar_sent_.fill(false);
        buttons_.fill(false);
        scalars_.fill(0);
        boolean_armed_.fill(false);
        scalar_armed_.fill(false);
        boolean_handles_.fill(0);
        scalar_handles_.fill(0);
        bool ok = true;
        for (std::size_t i = 0; i < boolean_handles_.size(); ++i) {
            if (api->CreateBooleanComponent(props, kInputBooleanPaths[i], &boolean_handles_[i]) != vr::VRInputError_None) {
                boolean_handles_[i] = 0;
                ok = false;
            }
        }
        for (std::size_t i = 0; i < scalar_handles_.size(); ++i) {
            if (kind == HandDeviceKind::Buttons && IsCurl(i)) continue;
            if (api->CreateScalarComponent(props, kInputScalarPaths[i], &scalar_handles_[i], vr::VRScalarType_Absolute,
                IsSignedInput(i) ? vr::VRScalarUnits_NormalizedTwoSided : vr::VRScalarUnits_NormalizedOneSided) != vr::VRInputError_None) {
                scalar_handles_[i] = 0;
                ok = false;
            }
        }
        skeleton_handle_ = 0;
        if (kind != HandDeviceKind::Buttons && api->CreateSkeletonComponent(props,
            hand == 0 ? "/input/skeleton/left" : "/input/skeleton/right",
            hand == 0 ? "/skeleton/hand/left" : "/skeleton/hand/right", "/pose/raw",
            kind == HandDeviceKind::Full ? vr::VRSkeletalTracking_Full : vr::VRSkeletalTracking_Partial,
            grip, bone_count, &skeleton_handle_) != vr::VRInputError_None) {
            skeleton_handle_ = 0;
            ok = false;
        }
        return ok;
    }
    vr::VRInputComponentHandle_t SkeletonHandle() const { return skeleton_handle_; }

    // Inactive, stale or newly selected devices require a release before a new
    // press. Curl observations can publish immediately and are never clicks.
    void Publish(API* api, ControllerInput state, double offset, bool live) {
        if (!live) {
            state.buttons = 0;
            state.scalars.fill(0);
            boolean_armed_.fill(false);
            scalar_armed_.fill(false);
        }
        for (std::size_t i = 0; i < boolean_handles_.size(); ++i) {
            bool value = ((state.buttons >> i) & 1) != 0;
            if (live && !value) boolean_armed_[i] = true;
            value = value && boolean_armed_[i];
            if (boolean_handles_[i] && (!boolean_sent_[i] || value != buttons_[i]) &&
                api->UpdateBooleanComponent(boolean_handles_[i], value, offset) == vr::VRInputError_None) {
                buttons_[i] = value;
                boolean_sent_[i] = true;
            }
        }
        for (std::size_t i = 0; i < scalar_handles_.size(); ++i) {
            float value = state.scalars[i];
            if (live && std::abs(value) <= .01f) scalar_armed_[i] = true;
            if (!IsCurl(i) && !scalar_armed_[i]) value = 0;
            if (scalar_handles_[i] && (!scalar_sent_[i] || value != scalars_[i]) &&
                api->UpdateScalarComponent(scalar_handles_[i], value, offset) == vr::VRInputError_None) {
                scalars_[i] = value;
                scalar_sent_[i] = true;
            }
        }
    }
private:
    static bool IsCurl(std::size_t i) { return i >= wire::FingerThumb && i <= wire::FingerPinky; }
    std::array<vr::VRInputComponentHandle_t, wire::kControllerBooleanCount> boolean_handles_{};
    std::array<vr::VRInputComponentHandle_t, wire::kControllerScalarCount> scalar_handles_{};
    std::array<bool, wire::kControllerBooleanCount> buttons_{}, boolean_armed_{};
    std::array<float, wire::kControllerScalarCount> scalars_{};
    std::array<bool, wire::kControllerScalarCount> scalar_armed_{};
    std::array<bool, wire::kControllerBooleanCount> boolean_sent_{};
    std::array<bool, wire::kControllerScalarCount> scalar_sent_{};
    vr::VRInputComponentHandle_t skeleton_handle_ = 0;
};
} // namespace cbpp
