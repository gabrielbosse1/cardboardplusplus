#pragma once
#include "HmdDriver.h"
#include "HandDriver.h"
#include "openvr_driver.h"
using namespace vr;
// SteamVR device provider; owns the HmdDriver and spawns the hand devices when the
// bridge first reports hand tracking data. The hands are registered once and live
// until Cleanup. Only the selected variant is connected; tracking loss makes
// its pose invalid and neutralizes input.
class DeviceProvider : public IServerTrackedDeviceProvider
{
public:
    EVRInitError Init(IVRDriverContext* pDriverContext);
    void Cleanup();
    const char* const* GetInterfaceVersions();
    void RunFrame();
    bool ShouldBlockStandbyMode();
    void EnterStandby();
    void LeaveStandby();
private:
    HmdDriver* m_hmdDriver = nullptr;
    HandDriver* m_handDevices[2][3] = {}; // hand, fixed capability variant
    bool m_handRegistered[2][3] = {};

    void EnsureHandDevices();
    void RemoveHandDevices();
};