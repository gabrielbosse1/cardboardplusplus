#pragma once
#include "openvr_driver.h"
#include "GripLimit.h"
#include "HandInputComponents.h"
#include <atomic>
#include <cstdint>
using namespace vr;
class HmdDriver;

// Permanent per-hand variant. DeviceProvider publishes inactive variants before
// the selected one; fixed skeleton fidelity never changes after activation.
class HandDriver : public ITrackedDeviceServerDriver {
public:
    static constexpr int BONE_COUNT = 31;
    HandDriver(HmdDriver* hmd, int handId, cbpp::HandDeviceKind kind);
    EVRInitError Activate(uint32_t unObjectId) override;
    void Deactivate() override;
    void EnterStandby() override;
    void* GetComponent(const char* name) override;
    void DebugRequest(const char*, char* response, uint32_t size) override;
    DriverPose_t GetPose() override;
    void RunFrame(const cbpp::InputCapabilities& capabilities);
    bool IsActive() const { return m_active; }
    static const char* Serial(int hand, cbpp::HandDeviceKind kind);
private:
    HmdDriver* m_hmd;
    int m_handId;
    cbpp::HandDeviceKind m_kind;
    uint32_t m_deviceId = k_unTrackedDeviceIndexInvalid;
    VRInputComponentHandle_t m_skeletalHandle = 0;
    std::atomic<bool> m_active{false};
    DriverPose_t m_pose{};
    VRBoneTransform_t m_bones[BONE_COUNT]{};
    VRBoneTransform_t m_gripLimit[BONE_COUNT]{};
    cbpp::HandInputComponents<vr::IVRDriverInput> m_inputs;
    uint32_t m_policyBits = 0xffffffffu;
    bool m_skeletonErrorReported = false;
};
