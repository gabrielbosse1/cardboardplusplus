#include "HandDriver.h"
#include "HmdDriver.h"
#include "DriverLog.h"
#include "PartialHandSkeleton.h"
#include <cstring>

const char* HandDriver::Serial(int hand, cbpp::HandDeviceKind kind) {
    static const char* serials[3][2] = {
        {"CBPP_BUTTONS_LEFT", "CBPP_BUTTONS_RIGHT"},
        {"CBPP_CURL_LEFT", "CBPP_CURL_RIGHT"},
        {"CBPP_HAND_LEFT", "CBPP_HAND_RIGHT"}
    };
    return serials[static_cast<int>(kind)][hand];
}

HandDriver::HandDriver(HmdDriver* hmd, int handId, cbpp::HandDeviceKind kind)
    : m_hmd(hmd), m_handId(handId), m_kind(kind) {
    const auto* grip = handId == 0 ? kGripLimitLeft : kGripLimitRight;
    for (int i = 0; i < BONE_COUNT; ++i) {
        for (int j = 0; j < 3; ++j) m_gripLimit[i].position.v[j] = grip[i].pos[j];
        m_gripLimit[i].position.v[3] = 1;
        m_gripLimit[i].orientation = {grip[i].rot[0], grip[i].rot[1], grip[i].rot[2], grip[i].rot[3]};
    }
    m_pose.qWorldFromDriverRotation.w = 1;
    m_pose.qDriverFromHeadRotation.w = 1;
    m_pose.qRotation.w = 1;
}

EVRInitError HandDriver::Activate(uint32_t id) {
    m_deviceId = id;
    const auto props = VRProperties()->TrackedDeviceToPropertyContainer(id);
    const auto dev = cbpp::HandIdentityFor(m_kind, m_handId);
    VRProperties()->SetStringProperty(props, Prop_ManufacturerName_String, "CardboardPlusPlus");
    VRProperties()->SetStringProperty(props, Prop_TrackingSystemName_String, "cardboardplusplus_camera");
    VRProperties()->SetStringProperty(props, Prop_ModelNumber_String, dev.model_number);
    VRProperties()->SetStringProperty(props, Prop_ControllerType_String, dev.controller_type);
    VRProperties()->SetStringProperty(props, Prop_SerialNumber_String, Serial(m_handId, m_kind));
    VRProperties()->SetInt32Property(props, Prop_ControllerRoleHint_Int32, dev.role);
    VRProperties()->SetStringProperty(props, Prop_InputProfilePath_String, dev.input_profile);
    // Every hand variant exposes a Knuckles render model so SteamVR never falls
    // back to a generic gamepad. The Full (31-bone) skeleton
    // (VRSkeletalTracking_Full, /skeleton/hand/{left,right}) is skinned onto it.
    VRProperties()->SetStringProperty(props, Prop_RenderModelName_String, dev.render_model);
    if (!m_inputs.Create(VRDriverInput(), props, m_kind, m_handId, m_gripLimit, BONE_COUNT)) {
        DriverLog("HandDriver: input component creation failed: %s", Serial(m_handId, m_kind));
        return VRInitError_Driver_Failed;
    }
    m_skeletalHandle = m_inputs.SkeletonHandle();
    m_active.store(true, std::memory_order_release);
    return VRInitError_None;
}
void HandDriver::Deactivate() {
    m_active.store(false, std::memory_order_release);
    m_deviceId = k_unTrackedDeviceIndexInvalid;
    m_pose.poseIsValid = false;
    m_pose.deviceIsConnected = false;
    m_pose.result = TrackingResult_Running_OutOfRange;
}
void HandDriver::EnterStandby() {}
void* HandDriver::GetComponent(const char*) { return nullptr; }
void HandDriver::DebugRequest(const char*, char* response, uint32_t size) { if (size) response[0] = 0; }
DriverPose_t HandDriver::GetPose() { return m_pose; }

void HandDriver::RunFrame(const cbpp::InputCapabilities& capabilities) {
    if (!m_active.load(std::memory_order_acquire)) return;
    // Policy changes worth a release: curl-scalar gating follows the
    // capacitive capability. Full-ownership suppression is structural (always
    // on for this device), so it needs no change bit.
    const uint32_t policyBits = capabilities.capacitive ? 1u : 0u;
    if (m_policyBits != policyBits) {
        m_inputs.Publish(VRDriverInput(), cbpp::ControllerInput{}, 0, false);
        m_policyBits = policyBits;
    }
    HmdDriver::SkeletonHand hand{};
    cbpp::ControllerInput input;
    double offset = 0;
    const bool poseValid = m_hmd->GetSkeletonHand(m_handId, hand);
    const bool inputValid = m_hmd->GetControllerInput(m_handId, input, offset);
    const auto owner = cbpp::ResolveHandOwnership(m_kind, capabilities, poseValid, inputValid);
    const auto effective = cbpp::ApplyHandInputPolicy(input, m_kind, capabilities);
    m_inputs.Publish(VRDriverInput(), effective, inputValid ? offset : 0, owner.valid && inputValid);
    m_pose.poseIsValid = owner.valid;
    m_pose.deviceIsConnected = owner.connected;
    m_pose.result = owner.valid ? TrackingResult_Running_OK : TrackingResult_Running_OutOfRange;
    if (owner.valid) {
        const auto& root = hand.bones[0];
        const auto& wrist = hand.bones[1];
        const auto base = cbpp::ComposeHandDeviceTransform(m_handId, m_kind,
            root.pos, root.rot, wrist.pos, wrist.rot);
        // The wire skeleton is head-relative (origin = the head); the tracking
        // universe has its floor at y = 0, so place the hand at the same
        // standing height as the HMD. The whole skeleton rides along: it is
        // parent-relative to the device pose.
        float pos[3] = { base.position[0], base.position[1] + (float)m_hmd->HeadHeightMeters(), base.position[2] };
        for (int j = 0; j < 3; ++j) m_pose.vecPosition[j] = pos[j];
        m_pose.qRotation = {base.rotation[0], base.rotation[1], base.rotation[2], base.rotation[3]};
    }
    VRServerDriverHost()->TrackedDevicePoseUpdated(m_deviceId, m_pose, sizeof(m_pose));
    if (!owner.valid || !m_skeletalHandle) return;
    if (m_kind == cbpp::HandDeviceKind::Curl) {
        cbpp::BuildPartialHandSkeleton(m_handId, effective, m_bones);
    } else {
        for (int i = 0; i < BONE_COUNT; ++i) {
            for (int j = 0; j < 3; ++j) m_bones[i].position.v[j] = i == 0 ? 0 : hand.bones[i].pos[j];
            m_bones[i].position.v[3] = 1;
            const auto* q = hand.bones[i].rot;
            m_bones[i].orientation = i == 0 ? HmdQuaternionf_t{1,0,0,0} : HmdQuaternionf_t{q[0],q[1],q[2],q[3]};
        }
    }
    for (const auto range : {VRSkeletalMotionRange_WithController, VRSkeletalMotionRange_WithoutController}) {
        if (VRDriverInput()->UpdateSkeletonComponent(m_skeletalHandle, range, m_bones, BONE_COUNT) != VRInputError_None && !m_skeletonErrorReported) {
            m_skeletonErrorReported = true;
            DriverLog("HandDriver: skeleton update failed: %s", Serial(m_handId, m_kind));
        }
    }
}
