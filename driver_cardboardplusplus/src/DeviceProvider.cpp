#include "DeviceProvider.h"
#include "HmdDriver.h"
#include "HandDriver.h"
#include "DriverLog.h"
#include "openvr_driver.h"
using namespace vr;

// Called by SteamVR at driver load; binds the driver context and registers the HMD device.
EVRInitError DeviceProvider::Init(IVRDriverContext* pDriverContext)
{
    EVRInitError initError = InitServerDriverContext(pDriverContext);
    if (initError != VRInitError_None)
    {
        return initError;
    }
    VRDriverLog()->Log("Initializing cardboardplusplus virtual HMD");
    m_hmdDriver = new HmdDriver();
    VRServerDriverHost()->TrackedDeviceAdded("cardboardplusplus_hmd", TrackedDeviceClass_HMD, m_hmdDriver);
    return VRInitError_None;
}

// Called by SteamVR at driver unload; destroys all devices created in Init.
void DeviceProvider::Cleanup()
{
    RemoveHandDevices();
    delete m_hmdDriver;
    m_hmdDriver = NULL;
}

// Returns the null-terminated interface version list SteamVR queries after HmdDriverFactory.
const char* const* DeviceProvider::GetInterfaceVersions()
{
    return k_InterfaceVersions;
}

// Called by SteamVR each frame; drives the HMD pose and spawns hand devices on
// first skeleton data.
void DeviceProvider::RunFrame()
{
    static int count = 0;
    count++;
    if (count == 1) VRDriverLog()->Log("DeviceProvider::RunFrame FIRST CALL");
    m_hmdDriver->RunFrame();
    EnsureHandDevices();
    const auto capabilities = m_hmdDriver->GetInputCapabilities();
    cbpp::ForEachHandVariantInPublishOrder(capabilities, [this, &capabilities](int hand, cbpp::HandDeviceKind type) {
        const int kind = static_cast<int>(type);
        if (m_handDevices[hand][kind] && m_handRegistered[hand][kind])
            m_handDevices[hand][kind]->RunFrame(capabilities);
    });
}

// Spawns fixed-fidelity hand variants when pose data arrives and keeps them registered.
// OpenVR does not remove devices mid-session. Inactive variants disconnect
// through their base poses, while the selected variant reports tracking validity.
void DeviceProvider::EnsureHandDevices()
{
    for (int hand = 0; hand < 2; ++hand) {
        HmdDriver::SkeletonHand snap;
        if (!m_hmdDriver->GetSkeletonHand(hand, snap)) continue;
        for (int kind = 0; kind < 3; ++kind) {
            if (m_handRegistered[hand][kind]) continue;
            const auto type = static_cast<cbpp::HandDeviceKind>(kind);
            auto*& device = m_handDevices[hand][kind];
            if (!device) device = new HandDriver(m_hmdDriver, hand, type);
            const char* serial = HandDriver::Serial(hand, type);
            if (!VRServerDriverHost()->TrackedDeviceAdded(serial, TrackedDeviceClass_Controller, device))
                DriverLog("Hand device refused by SteamVR: %s", serial);
            m_handRegistered[hand][kind] = true;
        }
    }
}

// Removal exists for driver shutdown; see EnsureHandDevices for why hands are not
// torn down during a session.
void DeviceProvider::RemoveHandDevices()
{
    for (int hand = 0; hand < 2; ++hand)
        for (int kind = 0; kind < 3; ++kind) {
            delete m_handDevices[hand][kind];
            m_handDevices[hand][kind] = nullptr;
            m_handRegistered[hand][kind] = false;
        }
}

// Tells SteamVR standby must stay disabled so sockets and encoder threads keep running.
bool DeviceProvider::ShouldBlockStandbyMode()
{
    return true;
}
void DeviceProvider::EnterStandby() {}
void DeviceProvider::LeaveStandby() {}