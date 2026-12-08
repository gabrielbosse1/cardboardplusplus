#include "HmdDriver.h"
#include "DriverLog.h"
#include "DebugLog.h"
#include "CardboardWire.h"
#include "DriverSettings.h"
#include "ControlServer.h"
#include "EncoderProbe.h"
#include "DriverVersion.h"
#include <chrono>
#include <cstring>
#include <fstream>
#ifndef _WIN32
#include <dlfcn.h>
#endif
using namespace vr;
#ifndef _WIN32
static void cbpp_dl_anchor() {}
#endif

// ---------------------------------------------------------------------------
// Driver-owned settings (schema + persistence + protocol v2 apply hooks).
// ---------------------------------------------------------------------------

// Creates the settings store, loads persisted values, and caches the
// render/IPD values SteamVR reads synchronously.
bool HmdDriver::InitializeSettings()
{
    std::string dir = cbpp::DriverSettings::DefaultStorageDir();
    if (dir.empty()) {
        DriverLog("settings: no user-data directory resolved; defaults only");
        m_settings = std::make_unique<cbpp::DriverSettings>(std::string());
        return false;
    }
    m_settings = std::make_unique<cbpp::DriverSettings>(dir);
    bool loaded = m_settings->Load();
    if (loaded) {
        DriverLog("settings: loaded %s", (dir + "/driver_settings.json").c_str());
    } else {
        DriverLog("settings: no persisted file; built-in defaults active (%s)", dir.c_str());
    }
    if (m_settings->WasRecoveredFromCorrupt()) {
        DriverLog("settings: recovered from corrupt configuration; defaults partially applied");
    }
    // Route settings logs into the SteamVR driver log.
    cbpp::SetSettingsLogSink([](const char* line) { DriverLog("%s", line); });
    // Cache the SteamVR-facing geometry (SteamVRRestart settings: read once).
    {
        const cbpp::RenderGeometry g = cbpp::ResolveRenderGeometry(*m_settings);
        m_renderW = g.width_per_eye;
        m_renderH = g.height_per_eye;
        m_ipdMeters = g.ipd_meters;
        DriverLog("render geometry: %dx%d per eye, ipd %.3f m (stream size is separate: %s)",
                  m_renderW, m_renderH, m_ipdMeters,
                  m_settings->GetEffective("stream.width").Dump().c_str());
    }
    WireSettingsApply();
    return loaded;
}

// Applies one settings change to live behavior. Called from the settings
// store (protocol v2, legacy UDP BRIDGE_CFG/CARDBOARD_CAP) on the caller's thread; encoder
// work goes through ApplyEncoderSettings, which serializes on m_encoderMutex.
bool HmdDriver::SettingsApplyHook(const std::string& id, const cbpp::Json& value, std::string& err)
{
    if (id == "stream.enabled") {
        bool on = value.IsBool() && value.boolean;
        int old = m_streamEnabled.exchange(on ? 1 : 0, std::memory_order_relaxed);
        DriverLog("settings: stream %s (was %s)", on ? "enabled" : "disabled",
                  old ? "enabled" : "disabled");
        return true;
    }
    if (id == "preview.enabled") {
        bool on = value.IsBool() && value.boolean;
        m_previewEnabled.store(on, std::memory_order_relaxed);
        return true;
    }
    if (id == "hands.enabled") {
        bool on = value.IsBool() && value.boolean;
        m_handsEnabled.store(on, std::memory_order_relaxed);
        return true;
    }
    if (id == "input.preset") return true;
    if (id == "input.controller_mode") {
        const std::string mode = value.IsString() ? value.text : "";
        const bool gamepad = mode == "gamepad";
        m_controllerMode.store(gamepad ? 1 : 0, std::memory_order_relaxed);
        DriverLog("settings: controller mode %s", gamepad ? "gamepad" : "hand tracking");
        return true;
    }
    if (id == "input.capacitive_sensing" || id == "input.full_tracking") {
        const uint32_t bit = id == "input.capacitive_sensing" ? 1u : 2u;
        if (value.boolean) m_inputFlags.fetch_or(bit, std::memory_order_relaxed);
        else m_inputFlags.fetch_and(~bit, std::memory_order_relaxed);
        return true;
    }
    if (id == "stream.adaptive_bitrate") {
        // Stored preference; no rate controller consumes it yet, so the
        // requested value is already the effective one.
        return true;
    }
    if (id == "debug.log_level") {
        std::string level = value.IsString() ? value.text : "";
        cbpp_debug::set_runtime_verbose(level == "verbose");
        DriverLog("settings: driver log level %s", level.c_str());
        return true;
    }
    // Encode-session settings (stream.*, encoder.*): one encoder rebuild from
    // the store's current requested values.
    if (id.rfind("stream.", 0) == 0 || id.rfind("encoder.", 0) == 0) {
        if (!ApplyEncoderFromSettings("settings-change")) {
            err = "encoder re-initialization failed; previous effective values kept";
            return false;
        }
        // The rebuild reads every stream/encoder value from the store, so the
        // whole group is effective now: not just the id in this request.
        MarkStreamSettingsEffective();
        return true;
    }
    err = "no runtime apply for '" + id + "'";
    return false;
}

// Installs the apply hook on the settings store.
void HmdDriver::WireSettingsApply()
{
    uint32_t flags = 0;
    if (m_settings->GetEffective("input.capacitive_sensing").boolean) flags |= 1;
    if (m_settings->GetEffective("input.full_tracking").boolean) flags |= 2;
    m_inputFlags.store(flags, std::memory_order_relaxed);
    m_settings->SetApplyFn([this](const std::string& id, const cbpp::Json& value, std::string& err) {
        return SettingsApplyHook(id, value, err);
    });
}

// Rebuilds the encoder from the settings store's requested stream/encoder
// values. This is the apply path for every StreamRestart setting.
bool HmdDriver::ApplyEncoderFromSettings(const char* reason)
{
    double w, h, fps, kbps;
    m_settings->GetRequested("stream.width").AsNumber(w);
    m_settings->GetRequested("stream.height").AsNumber(h);
    m_settings->GetRequested("stream.fps").AsNumber(fps);
    m_settings->GetRequested("stream.bitrate_kbps").AsNumber(kbps);
    std::string encoder = m_settings->GetRequested("encoder.name").IsString()
                              ? m_settings->GetRequested("encoder.name").text
                              : "auto";
    std::string preset = m_settings->GetRequested("encoder.preset").IsString()
                             ? m_settings->GetRequested("encoder.preset").text
                             : "auto";
    std::string rateControl = m_settings->GetRequested("encoder.rate_control").IsString()
                                  ? m_settings->GetRequested("encoder.rate_control").text
                                  : "cbr";
    double gopD = 10;
    m_settings->GetRequested("encoder.gop").AsNumber(gopD);
    bool useGpu;
    const char* codec;
    std::string resolved;
    if (encoder == "auto") {
        useGpu = true;
        codec = nullptr;  // candidate list in the encoder
    } else if (encoder == "libx264") {
        useGpu = false;
        codec = "libx264";
    } else {
        useGpu = true;
        // A name outside the platform candidate list (another platform's
        // encoder, a stale persisted value) resolves to a working candidate
        // (probe evidence prunes the walk) instead of hard-locking the
        // explicit path onto a codec this machine can never open.
        resolved = cbpp::ResolveExplicitEncoderChoice(encoder,
#ifdef _WIN32
            true,
#else
            false,
#endif
            &m_encoderProbes);
        if (resolved != encoder) {
            DriverLog("encoder '%s' is not usable on this platform; using '%s'",
                      encoder.c_str(), resolved.c_str());
        }
        codec = resolved.c_str();
    }
    return ApplyEncoderSettings((int)w, (int)h, (int)fps, (int)kbps * 1000, useGpu, reason,
                                codec, preset.c_str(), rateControl.c_str(), (int)gopD);
}

// One-per-second protocol v2 stats broadcast so connected clients see live
// counters without polling (the legacy BRIDGE_STATS UDP line continues too).
void HmdDriver::BroadcastStreamStats()
{
    if (m_controlServer.client_count() == 0) return;
    long long nowNs = std::chrono::steady_clock::now().time_since_epoch().count();
    if (m_lastStatsBroadcastNs != 0 && nowNs - m_lastStatsBroadcastNs < 1'000'000'000LL) return;
    m_lastStatsBroadcastNs = nowNs;
    cbpp::Json doc = cbpp::Json::OfObj();
    doc.Set("type", cbpp::Json::OfStr("stream_stats"));
    doc.Set("fps", cbpp::Json::OfInt(m_encoderFps));
    doc.Set("bitrate_kbps", cbpp::Json::OfInt(m_encoderBitrate / 1000));
    doc.Set("frames", cbpp::Json::OfInt((int64_t)m_udpFramesSent.load(std::memory_order_relaxed)));
    doc.Set("drops", cbpp::Json::OfInt((int64_t)(m_udpDroppedPreview + m_udpDroppedPhone)));
    doc.Set("encoder", cbpp::Json::OfStr(m_encoderChoice));
    m_controlServer.BroadcastJson(doc);
}
// Called by SteamVR to register the HMD; creates D3D, encoder, UDP/discovery/sensor sockets, encoding thread, bridge SHM, and device properties.
EVRInitError HmdDriver::Activate(uint32_t unObjectId)
{
    m_driverId = unObjectId;
    m_encoderInitialized = false;
    m_encoderPts = 0;
    m_pVideoEncoder = nullptr;
    m_hasSubmit = false;
    m_udpSocket = cbpp::kInvalidSocket;
    m_udpInitialized = false;
    m_udpDroppedPreview = 0;
    m_udpDroppedPhone = 0;
    m_discoverySocket = cbpp::kInvalidSocket;
    m_discoveryInitialized = false;
    m_discoveryRunning = false;
    m_submitLayers.clear();
    m_cachedSyncHandle = 0;
    m_frameQueued = false;
    m_encodeDone = true;
    m_pendingFrame = { 0, false };
    m_streamEnabled.store(1, std::memory_order_relaxed);
    m_presentCount = 0;
    m_lastPresentLogNs = 0;
    m_lastHeartbeatNs = 0;
    m_submitLayers.clear();
    DriverLog("HmdDriver::Activate called");
    // Settings load before any subsystem: the driver is the settings source of
    // truth, so persisted values (not hardcodes) drive encoder/geometry setup.
    if (!InitializeSettings()) {
        DriverLog("WARNING: settings storage unavailable; running on built-in defaults");
    }
#ifdef _WIN32
    D3D_FEATURE_LEVEL featureLevel;
    HRESULT hr = D3D11CreateDevice(
        nullptr,
        D3D_DRIVER_TYPE_HARDWARE,
        nullptr,
        0,
        nullptr,
        0,
        D3D11_SDK_VERSION,
        &m_pHostDevice,
        &featureLevel,
        &m_pHostContext
    );
    if (FAILED(hr)) {
        DriverLog("host device creation failed! HRESULT: 0x%x", hr);
        return VRInitError_Init_Internal;
    }
    DriverLog("host device initialized successfully");
#endif
    // Runtime encoder probing: every candidate encoder must actually open
    // before get_capabilities advertises it. Runs before encoder init and
    // control server start so the schema reflects reality from the start.
    {
        auto probes = cbpp::ProbeEncoders();
        const std::string recommended = cbpp::RecommendEncoder(probes,
#ifdef _WIN32
            true
#else
            false
#endif
        );
        DriverLog("encoder recommendation (deterministic): %s", recommended.c_str());
        m_encoderProbes = probes;
        if (m_settings) {
            cbpp::ApplyProbeToSettings(*m_settings, probes);
        }
    }
    if (!InitializeVulkan()) {
        DriverLog("WARNING: Vulkan initialization failed. Vulkan path disabled.");
    }
    if (!InitializeVideoEncoder()) {
        DriverLog("WARNING: Video encoder initialization failed. Encoding will be disabled.");
    }
    if (!InitializeUDP()) {
        DriverLog("WARNING: UDP initialization failed. Frame transmission will be disabled.");
    }
    if (!InitializeDiscovery()) {
        DriverLog("WARNING: Discovery initialization failed. Phone auto-detection will be disabled.");
    }
    if (!InitializeSensorSocket()) {
        DriverLog("WARNING: Sensor socket initialization failed. Head tracking will use synthetic data.");
    }
    m_encodingRunning = true;
    m_encodingThread = std::thread(&HmdDriver::EncodingThreadFunc, this);
    DriverLog("Background encoding thread started");
    if (!InitializeBridge()) {
        DriverLog("WARNING: Bridge shared-memory initialization failed. Telemetry disabled.");
    }
    // Protocol v2 control server (TCP): schema/state/set with acknowledgements.
    if (!m_controlServer.Start(cbpp::ControlServer::kDefaultPort, m_settings.get(), DRIVER_BUILD_VERSION)) {
        DriverLog("WARNING: control server failed to start; bridge falls back to UDP-only control");
    } else {
        DriverLog("Control server listening on port %d (protocol v2)", (int)cbpp::ControlServer::kDefaultPort);
    }
    PropertyContainerHandle_t props = VRProperties()->TrackedDeviceToPropertyContainer(m_driverId);
    VRProperties()->SetStringProperty(props, Prop_ModelNumber_String, "CardboardPlusPlus");
    VRProperties()->SetStringProperty(props, Prop_RenderModelName_String, "CardboardPlusPlus");
    VRProperties()->SetStringProperty(props, Prop_SerialNumber_String, "CBPP_VIRTUAL_HMD_001");
    VRProperties()->SetInt32Property(props, Prop_DeviceClass_Int32, TrackedDeviceClass_HMD);
    VRProperties()->SetStringProperty(props, Prop_ManufacturerName_String, "CardboardPlusPlus");
    VRProperties()->SetStringProperty(props, Prop_TrackingSystemName_String, "cardboardplusplus");
#ifndef _WIN32
    {
        // SteamVR stays in Room Setup until a play area exists for this
        // universe. Point it at the driver's bundled seated play area.
        Dl_info dl = {};
        std::string chapPath;
        if (dladdr((void*)&cbpp_dl_anchor, &dl) && dl.dli_fname) {
            std::string soPath = dl.dli_fname;
            size_t slash = soPath.find_last_of('/');
            if (slash != std::string::npos) {
                std::string binDir = soPath.substr(0, slash);       // <root>/bin/linux64
                slash = binDir.find_last_of('/');
                if (slash != std::string::npos) {
                    std::string rootDir = binDir.substr(0, slash);  // <root>/bin
                    slash = rootDir.find_last_of('/');
                    if (slash != std::string::npos) {
                        chapPath = rootDir.substr(0, slash) + "/resources/chaperone_info.vrchap";
                    }
                }
            }
        }
        if (!chapPath.empty() && std::ifstream(chapPath).good()) {
            VRProperties()->SetStringProperty(props, Prop_DriverProvidedChaperonePath_String,
                                              chapPath.c_str());
            DriverLog("HMD chaperone: %s", chapPath.c_str());
        }
    }
#endif
    VRProperties()->SetFloatProperty(props, Prop_UserIpdMeters_Float, m_ipdMeters);
    // SteamVR defaults this to true for direct-mode drivers, which makes it
    // pass small client-owned indices instead of our shared texture handles.
    VRProperties()->SetBoolProperty(props, (ETrackedDeviceProperty)2116, false);
    // Track the configured stream fps (settings-loaded by InitializeVideoEncoder
    // above), not a hardcoded 60: SteamVR derives frame pacing/reprojection
    // from this, so a 72/90/120 fps stream reported as 60 judders in-game.
    VRProperties()->SetFloatProperty(props, Prop_DisplayFrequency_Float,
                                     m_encoderFps > 0 ? (float)m_encoderFps : 60.0f);
    VRProperties()->SetFloatProperty(props, Prop_SecondsFromVsyncToPhotons_Float, 0.011f);
    VRProperties()->SetBoolProperty(props, Prop_ReportsTimeSinceVSync_Bool, true);
    VRProperties()->SetUint64Property(props, Prop_CurrentUniverseId_Uint64, 2);
    VRProperties()->SetFloatProperty(props, Prop_UserHeadToEyeDepthMeters_Float, 0.f);
    VRProperties()->SetBoolProperty(props, Prop_IsOnDesktop_Bool, false);
    VRProperties()->SetBoolProperty(props, Prop_DisplayDebugMode_Bool, false);
    VRProperties()->SetBoolProperty(props, Prop_DeviceProvidesBatteryStatus_Bool, false);
    VRDriverInput()->CreateBooleanComponent(props, "/proximity", &m_proximityHandle);
    VRDriverInput()->UpdateBooleanComponent(m_proximityHandle, true, 0);
#ifdef DRIVER_NO_DIRECT_MODE
    VRProperties()->SetBoolProperty(props, Prop_HasDriverDirectModeComponent_Bool, false);
    DriverLog("HMD properties set: HasDriverDirectModeComponent=false (DIRECT MODE DISABLED), IsDisplayOnDesktop=false, DebugMode=false");
#else
    VRProperties()->SetBoolProperty(props, Prop_HasDriverDirectModeComponent_Bool, true);
    DriverLog("HMD properties set: HasDriverDirectModeComponent=true, IsDisplayOnDesktop=false, DebugMode=false");
#endif
    HmdMatrix34_t eyeToHeadLeft = { 0 };
    eyeToHeadLeft.m[0][0] = 1.0f;
    eyeToHeadLeft.m[1][1] = 1.0f;
    eyeToHeadLeft.m[2][2] = 1.0f;
    eyeToHeadLeft.m[0][3] = -0.032f;
    HmdMatrix34_t eyeToHeadRight = { 0 };
    eyeToHeadRight.m[0][0] = 1.0f;
    eyeToHeadRight.m[1][1] = 1.0f;
    eyeToHeadRight.m[2][2] = 1.0f;
    eyeToHeadRight.m[0][3] = 0.032f;
    VRServerDriverHost()->SetDisplayEyeToHead(m_driverId, eyeToHeadLeft, eyeToHeadRight);
    return VRInitError_None;
}
// Creates a Vulkan device on the same GPU adapter as the host device; failure
// is non-fatal, the driver keeps running and drops video frames.
bool HmdDriver::InitializeVulkan()
{
#ifdef _WIN32
    LUID luid = {};
    IDXGIDevice* pDxgiDevice = nullptr;
    if (SUCCEEDED(m_pHostDevice->QueryInterface(__uuidof(IDXGIDevice), (void**)&pDxgiDevice))) {
        IDXGIAdapter* pAdapter = nullptr;
        if (SUCCEEDED(pDxgiDevice->GetAdapter(&pAdapter))) {
            DXGI_ADAPTER_DESC desc = {};
            if (SUCCEEDED(pAdapter->GetDesc(&desc))) {
                luid = desc.AdapterLuid;
            }
            pAdapter->Release();
        }
        pDxgiDevice->Release();
    }
    return m_vulkan.Initialize(&luid);
#else
    // No D3D adapter to match against on this platform; the first device with a
    // graphics queue is the one the compositor hands us frames from.
    return m_vulkan.Initialize(nullptr);
#endif
}
// Called by SteamVR at unload; joins threads, releases textures/sockets/encoder/bridge, then drops the software device.
void HmdDriver::Deactivate()
{
    DriverLog("HmdDriver::Deactivate called");
    m_encodingRunning = false;
    m_encodeCv.notify_all();
    if (m_encodingThread.joinable()) {
        m_encodingThread.join();
    }
    DriverLog("Background encoding thread stopped");
    ReleaseSyncTexture();
    m_cachedSyncHandle = 0;
    m_syncAcquired = false;
#ifndef _WIN32
    // The imported compositor-sync semaphore is owned by this driver and
    // only ever destroyed when the handle changes in AcquireSyncTexture;
    // without this teardown it leaked one VkSemaphore per session (driver
    // reload / SteamVR restart). Must run before the device is destroyed.
    if (m_syncSemaphore) {
        auto destroySem = (PFN_vkDestroySemaphore)m_vulkan.GetDeviceProc("vkDestroySemaphore");
        if (destroySem && m_vulkan.IsReady()) destroySem(m_vulkan.Device(), m_syncSemaphore, nullptr);
        m_syncSemaphore = VK_NULL_HANDLE;
    }
#endif
#ifdef _WIN32
    if (m_pSyncMutex) {
        m_pSyncMutex->Release();
        m_pSyncMutex = nullptr;
    }
    if (m_pSyncTexture) {
        m_pSyncTexture->Release();
        m_pSyncTexture = nullptr;
    }
    for (auto& c : m_layerCopies) {
        if (c.leftSyncHeld && c.syncLeft) c.syncLeft->ReleaseSync(0);
        if (c.rightSyncHeld && c.syncRight) c.syncRight->ReleaseSync(0);
        if (c.syncLeft) { c.syncLeft->Release(); c.syncLeft = nullptr; }
        if (c.syncRight) { c.syncRight->Release(); c.syncRight = nullptr; }
        if (c.pLeft) { c.pLeft->Release(); c.pLeft = nullptr; }
        if (c.pRight) { c.pRight->Release(); c.pRight = nullptr; }
        // hLeft/hRight are non-owning KMT handles from GetSharedHandle:
        // they die with the texture Release above and must NOT be passed to
        // CloseHandle (see DirectMode.cpp makeCopy comment): doing so can
        // close an unrelated handle value the kernel has since recycled.
        c.hLeft = nullptr;
        c.hRight = nullptr;
        c.leftSyncHeld = c.rightSyncHeld = false;
    }
    m_layerCopies.clear();
#endif
    m_controlServer.Stop();
    ShutdownDiscovery();
    ShutdownSensorSocket();
    ShutdownUDP();
    ShutdownVideoEncoder();
    m_vulkan.Destroy();
    ShutdownBridge();
    std::vector<uint32_t> pids;
    pids.reserve(m_swapTextureSets.size());
    for (const auto& kv : m_swapTextureSets) {
        pids.push_back(kv.first);
    }
    for (uint32_t pid : pids) {
        DestroyAllSwapTextureSets(pid);
    }
#ifdef _WIN32
    if (m_pHostContext) {
        m_pHostContext->Release();
        m_pHostContext = nullptr;
    }
    if (m_pHostDevice) {
        m_pHostDevice->Release();
        m_pHostDevice = nullptr;
    }
#endif
    m_driverId = k_unTrackedDeviceIndexInvalid;
}
// Standby hook (no-op); SteamVR calls it when the HMD would sleep.
// Exposes IVRDisplayComponent and IVRDriverDirectModeComponent to the compositor; null for other interfaces.
void HmdDriver::EnterStandby() {}
// Exposes IVRDisplayComponent and IVRDriverDirectModeComponent to the compositor; null for other interfaces.
void* HmdDriver::GetComponent(const char* pchComponentNameAndVersion)
{
    DriverLog("GetComponent called with: %s", pchComponentNameAndVersion);
    if (strcmp(pchComponentNameAndVersion, IVRDisplayComponent_Version) == 0)
    {
        return static_cast<IVRDisplayComponent*>(this);
    }
#ifndef DRIVER_NO_DIRECT_MODE
    if (strcmp(pchComponentNameAndVersion, IVRDriverDirectModeComponent_Version) == 0)
    {
        return static_cast<IVRDriverDirectModeComponent*>(this);
    }
#endif
    return NULL;
}
// Answers SteamVR debug console queries with an empty string; pchRequest selects the query.
// Called by SteamVR each frame; reports the phone quaternion when fresh, otherwise an out-of-range pose.
void HmdDriver::DebugRequest(const char* pchRequest, char* pchResponseBuffer, uint32_t unResponseBufferSize)
{
    if (unResponseBufferSize >= 1)
    {
        pchResponseBuffer[0] = 0;
    }
}
// Called by SteamVR each frame; reports the phone quaternion when fresh, otherwise an out-of-range pose.
DriverPose_t HmdDriver::GetPose()
{
    DriverPose_t pose = { 0 };
    pose.poseIsValid = true;
    pose.result = TrackingResult_Running_OK;
    pose.deviceIsConnected = true;
    pose.qWorldFromDriverRotation.w = 1.0;
    pose.qWorldFromDriverRotation.x = 0.0;
    pose.qWorldFromDriverRotation.y = 0.0;
    pose.qWorldFromDriverRotation.z = 0.0;
    static constexpr int64_t kSensorStaleMs = 2000;
    const int64_t lastRecv = m_lastSensorRecvMs.load(std::memory_order_relaxed);
    const int64_t nowMs = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now().time_since_epoch()).count();
    const bool fresh = lastRecv != 0 && (nowMs - lastRecv) < kSensorStaleMs;
    const int64_t lastRot = m_lastRotationRecvMs.load(std::memory_order_relaxed);
    const bool rotFresh = lastRot != 0 && (nowMs - lastRot) < kSensorStaleMs;
    bool hasQ = rotFresh && m_hasQuaternion.load(std::memory_order_relaxed);
    const float height = (float)HeadHeightMeters();
    if (!fresh) {
#ifndef _WIN32
        // No phone is connected: keep the virtual HMD present at a fixed pose
        // so the bridge can be tested without a handset. Real phone rotations
        // take over as soon as they arrive.
        pose.poseIsValid = true;
        pose.result = TrackingResult_Running_OK;
        pose.vecPosition[0] = 0.0;
        pose.vecPosition[1] = height;
        pose.vecPosition[2] = 0.0;
        pose.qRotation.w = 1.0;
        pose.qRotation.x = 0.0;
        pose.qRotation.y = 0.0;
        pose.qRotation.z = 0.0;
#else
        pose.poseIsValid = false;
        pose.result = TrackingResult_Running_OutOfRange;
        pose.qRotation.w = 1.0;
        pose.qRotation.x = 0.0;
        pose.qRotation.y = 0.0;
        pose.qRotation.z = 0.0;
#endif
        pose.qDriverFromHeadRotation.w = 1.0;
        pose.qDriverFromHeadRotation.x = 0.0;
        pose.qDriverFromHeadRotation.y = 0.0;
        pose.qDriverFromHeadRotation.z = 0.0;
        return pose;
    }
    HmdQuaternion_t quat;
    quat.w = 1.0;
    quat.x = 0.0;
    quat.y = 0.0;
    quat.z = 0.0;
    if (hasQ) {
        std::lock_guard<std::mutex> lock(m_sensorMutex);
        quat.w = m_sensorQuat[0];
        quat.x = m_sensorQuat[1];
        quat.y = m_sensorQuat[2];
        quat.z = m_sensorQuat[3];
    }
    pose.vecPosition[0] = 0.0;
    pose.vecPosition[1] = height;
    pose.vecPosition[2] = 0.0;
    pose.qDriverFromHeadRotation.w = 1.0;
    pose.qDriverFromHeadRotation.x = 0.0;
    pose.qDriverFromHeadRotation.y = 0.0;
    pose.qDriverFromHeadRotation.z = 0.0;
    pose.qRotation = quat;
    return pose;
}
// Floor-to-eye height from the settings store; Hot-applied (no restart).
double HmdDriver::HeadHeightMeters() const
{
    if (!m_settings) return 1.6;
    double v = 1.6;
    if (!m_settings->GetEffective("headset.height_meters").AsNumber(v)) return 1.6;
    if (!(v >= 1.00 && v <= 2.10)) return 1.6;
    return v;
}
// Called by DeviceProvider each frame; publishes the pose and emits the 1 Hz status publish.
void HmdDriver::RunFrame()
{
    DriverPose_t pose = GetPose();
    VRServerDriverHost()->TrackedDevicePoseUpdated(m_driverId, pose, sizeof(DriverPose_t));
    {
        static int rfCount = 0;
        rfCount++;
        if (rfCount % 300 == 1) {
            DriverLog("RunFrame #%d driverId=%u hasQ=%d", rfCount, m_driverId,
                      m_hasQuaternion.load(std::memory_order_relaxed) ? 1 : 0);
        }
    }
    if (m_bridgeInitialized.load(std::memory_order_relaxed)) {
        RunBridgeHeartbeat();
    }
    BroadcastStreamStats();
}
// Returns a snapshot of the skeleton hand data for the given hand (0=left, 1=right).
// Returns false when no data ever arrived or the last packet is older than
// the staleness gate; callers publish poseIsValid=false while this is false.
bool HmdDriver::GetSkeletonHand(int handId, SkeletonHand& out)
{
    if (handId < 0 || handId >= 2) return false;
    std::lock_guard<std::mutex> lock(m_skeletonMutex);
    auto& hand = m_skeletonHands[handId];
    if (!hand.connected) return false;
    static constexpr int64_t kSkeletonStaleMs = 1500;
    const int64_t nowMs = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now().time_since_epoch()).count();
    if (nowMs - hand.timestamp_ms > kSkeletonStaleMs) return false;
    out = hand;
    return true;
}
// Snapshot input capabilities once per provider frame, so every device uses the
// same ownership decision even if settings arrive during publication.
cbpp::InputCapabilities HmdDriver::GetInputCapabilities() const
{
    const uint32_t flags = m_inputFlags.load(std::memory_order_relaxed);
    return {m_handsEnabled.load(std::memory_order_relaxed), (flags & 1) != 0,
            (flags & 2) != 0,
            m_controllerMode.load(std::memory_order_relaxed) ? cbpp::ControllerMode::Gamepad
                                                            : cbpp::ControllerMode::HandTracking};
}
bool HmdDriver::GetControllerInput(int handId, cbpp::ControllerInput& out, double& timeOffset)
{
    const int64_t nowMs = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now().time_since_epoch()).count();
    std::lock_guard<std::mutex> lock(m_inputMutex);
    return m_controllerInputs.Get(handId, nowMs, out, timeOffset);
}
// Reports the virtual window origin/size; the SBS frame is two eye widths wide.
// Values come from the driver-owned settings (render.*), not hardcodes.
void HmdDriver::GetWindowBounds( int32_t *pnX, int32_t *pnY, uint32_t *pnWidth, uint32_t *pnHeight )
{
    if (pnX) *pnX = 0;
    if (pnY) *pnY = 0;
    if (pnWidth) *pnWidth = (uint32_t)(m_renderW * 2);
    if (pnHeight) *pnHeight = (uint32_t)m_renderH;
}
// Reports that the display is a direct-mode panel rather than a desktop mirror.
// Reports that the display is virtual rather than a physical monitor.
bool HmdDriver::IsDisplayOnDesktop()
{
    return false;
}
// Reports that the display is virtual rather than a physical monitor.
bool HmdDriver::IsDisplayRealDisplay()
{
    return false;
}
// Per-eye render size from the driver-owned settings (render.width_per_eye /
// render.height_per_eye). This is the value SteamVR scales with its own render
// scale; it is unrelated to the encoded stream size (stream.*). Loaded at
// Activate because changes are SteamVRRestart-applied.
void HmdDriver::GetRecommendedRenderTargetSize( uint32_t *pnWidth, uint32_t *pnHeight )
{
    if (pnWidth) *pnWidth = (uint32_t)m_renderW;
    if (pnHeight) *pnHeight = (uint32_t)m_renderH;
}
// Left/right viewports tile the SBS frame; geometry follows the settings.
void HmdDriver::GetEyeOutputViewport( EVREye eEye, uint32_t *pnX, uint32_t *pnY, uint32_t *pnWidth, uint32_t *pnHeight )
{
    *pnY = 0;
    *pnWidth = (uint32_t)m_renderW;
    *pnHeight = (uint32_t)m_renderH;
    if (eEye == Eye_Left) {
        *pnX = 0;
    }
    else {
        *pnX = (uint32_t)m_renderW;
    }
}
// Provides a symmetric 90-degree frustum per eye; eEye is ignored because both eyes share it.
// Passes UVs through unchanged; the phone performs lens correction in its renderer.
void HmdDriver::GetProjectionRaw( EVREye eEye, float *pfLeft, float *pfRight, float *pfTop, float *pfBottom )
{
    *pfLeft = -1.0;
    *pfRight = 1.0;
    *pfTop = -1.0;
    *pfBottom = 1.0;
}
// Passes UVs through unchanged; the phone performs lens correction in its renderer.
DistortionCoordinates_t HmdDriver::ComputeDistortion( EVREye eEye, float fU, float fV )
{
    DistortionCoordinates_t coordinates;
    coordinates.rfBlue[0] = fU;
    coordinates.rfBlue[1] = fV;
    coordinates.rfGreen[0] = fU;
    coordinates.rfGreen[1] = fV;
    coordinates.rfRed[0] = fU;
    coordinates.rfRed[1] = fV;
    return coordinates;
}
// Republishes the cached telemetry once per second; called from RunFrame when the bridge region is live.
void HmdDriver::RunBridgeHeartbeat()
{
    long long nowNs = std::chrono::steady_clock::now().time_since_epoch().count();
    if (m_lastHeartbeatNs == 0) {
        m_lastHeartbeatNs = nowNs;
        return;
    }
    if (nowNs - m_lastHeartbeatNs >= 1'000'000'000LL) {
        m_lastHeartbeatNs = nowNs;
        if (m_bridgeServer.running()) {
            m_bridgeServer.PublishStatus();
        }
    }
}
// Reports the stream/encoder settings as effective after a successful rebuild.
void HmdDriver::MarkStreamSettingsEffective()
{
    if (!m_settings) return;
    m_settings->MarkSettingsEffective({"stream.width", "stream.height", "stream.fps",
                                       "stream.bitrate_kbps", "encoder.name", "encoder.preset",
                                       "encoder.rate_control", "encoder.gop"});
}
// Creates the telemetry SHM region and emits an initial status; called from Activate.
bool HmdDriver::InitializeBridge()
{
    if (m_bridgeServer.Start()) {
        m_bridgeInitialized.store(true, std::memory_order_relaxed);
        DriverLog("Bridge shared-memory region created at %s", cbpp::kRegionName);
        m_bridgeServer.PublishStatus();
        return true;
    }
    m_bridgeInitialized.store(false, std::memory_order_relaxed);
    return false;
}
// Destroys the telemetry region; called from Deactivate.
void HmdDriver::ShutdownBridge()
{
    m_bridgeInitialized.store(false, std::memory_order_relaxed);
    m_bridgeServer.Stop();
    DriverLog("Bridge shared-memory region released");
}
// Binds the sensor UDP socket and starts the sensor thread; called from Activate.
bool HmdDriver::InitializeSensorSocket()
{
    DriverLog("Initializing sensor socket...");
    m_sensorSocket = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    if (m_sensorSocket == cbpp::kInvalidSocket) {
        DriverLog("sensor socket() failed! Error: %d", cbpp::PlatformSocketError());
        return false;
    }
    int reuseAddr = 1;
    setsockopt(m_sensorSocket, SOL_SOCKET, SO_REUSEADDR, (const char*)&reuseAddr, sizeof(reuseAddr));
    sockaddr_in addr;
    addr.sin_family = AF_INET;
    addr.sin_port = htons(wire::kSensorPort);
    addr.sin_addr.s_addr = INADDR_ANY;
    if (bind(m_sensorSocket, (sockaddr*)&addr, sizeof(addr)) < 0) {
        DriverLog("sensor bind() failed on port %d! Error: %d", wire::kSensorPort, cbpp::PlatformSocketError());
        cbpp::PlatformCloseSocket(m_sensorSocket);
        m_sensorSocket = cbpp::kInvalidSocket;
        return false;
    }
    m_sensorInitialized = true;
    m_sensorRunning = true;
    m_sensorThread = std::thread(&HmdDriver::SensorThreadFunc, this);
    DriverLog("Sensor socket initialized. Listening on port %d", wire::kSensorPort);
    return true;
}
// Stops the sensor thread via a loopback wake packet, then closes the socket; called from Deactivate.
void HmdDriver::ShutdownSensorSocket()
{
    DriverLog("Shutting down sensor socket...");
    if (m_sensorInitialized) {
        m_sensorRunning = false;
        cbpp::PlatformSocket wakeSocket = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
        if (wakeSocket != cbpp::kInvalidSocket) {
            sockaddr_in localAddr;
            localAddr.sin_family = AF_INET;
            localAddr.sin_port = htons(wire::kSensorPort);
            inet_pton(AF_INET, "127.0.0.1", &localAddr.sin_addr);
            const char wake[] = { 0x00 };
            sendto(wakeSocket, wake, 1, 0, (sockaddr*)&localAddr, sizeof(localAddr));
            cbpp::PlatformCloseSocket(wakeSocket);
        }
        if (m_sensorThread.joinable()) {
            m_sensorThread.join();
        }
        if (m_sensorSocket != cbpp::kInvalidSocket) {
            cbpp::PlatformCloseSocket(m_sensorSocket);
            m_sensorSocket = cbpp::kInvalidSocket;
        }
        m_sensorInitialized = false;
    }
    DriverLog("Sensor socket shutdown complete.");
}
// Reads bridge-forwarded 0x10 gyro and 0x12 quaternion packets on the sensor thread; GetPose consumes the cached sample.
void HmdDriver::SensorThreadFunc()
{
    DriverLog("Sensor thread started on port %d", wire::kSensorPort);
    static constexpr int kSensorPacketLen = 45;
    uint8_t buffer[1024]; // large enough for skeleton packets (31 bones � 28 + header � 871)
    sockaddr_in senderAddr;
    cbpp::PlatformSockLen senderAddrLen = sizeof(senderAddr);
    cbpp::PlatformSetRecvTimeout(m_sensorSocket, 2000);
    int logCounter = 0;
    int recvCount = 0;
    while (m_sensorRunning) {
        senderAddrLen = sizeof(senderAddr);
        int bytesReceived = recvfrom(m_sensorSocket, (char*)buffer, sizeof(buffer), 0,
                                     (sockaddr*)&senderAddr, &senderAddrLen);
        if (!m_sensorRunning) break;
        if (bytesReceived < 0) {
            int err = cbpp::PlatformSocketError();
            if (cbpp::PlatformTimedOut(err) || cbpp::PlatformInterrupted(err)) {
                logCounter++;
                DebugLogThrottle(3, "Sensor: no data received after %d timeouts (hasData=%d)", logCounter, m_hasSensorData.load() ? 1 : 0);
                continue;
            }
            if (m_sensorRunning) {
                DriverLog("Sensor recvfrom error: %d", err);
            }
            continue;
        }
        DebugLogThrottle(50, "Sensor recv: %d bytes, tag=0x%02x", bytesReceived, buffer[0]);
        if (bytesReceived >= kSensorPacketLen && buffer[0] == 0x10) {
            uint64_t timestamp = 0;
            std::memcpy(&timestamp, &buffer[1], 8);
            float gyro[3], accel[3], mag[3];
            std::memcpy(gyro,  &buffer[9],  12);
            std::memcpy(accel, &buffer[21], 12);
            std::memcpy(mag,   &buffer[33], 12);
            {
                std::lock_guard<std::mutex> lock(m_sensorMutex);
                std::memcpy(m_sensorGyro, gyro, 12);
                std::memcpy(m_sensorAccel, accel, 12);
                std::memcpy(m_sensorMag, mag, 12);
                m_sensorTimestampMs = timestamp;
            }
            m_hasSensorData.store(true, std::memory_order_relaxed);
            m_lastSensorRecvMs.store(
                std::chrono::duration_cast<std::chrono::milliseconds>(
                    std::chrono::steady_clock::now().time_since_epoch()).count(),
                std::memory_order_relaxed);
            recvCount++;
            DebugLog("Sensor pkt #%d: gyro=(%.3f,%.3f,%.3f) accel=(%.1f,%.1f,%.1f) ts=%llu",
                recvCount, gyro[0], gyro[1], gyro[2], accel[0], accel[1], accel[2], (unsigned long long)timestamp);
        } else if (bytesReceived >= 25 && buffer[0] == 0x12) {
            uint64_t timestamp = 0;
            std::memcpy(&timestamp, &buffer[1], 8);
            float quat[4];
            std::memcpy(quat, &buffer[9], 16);
            {
                std::lock_guard<std::mutex> lock(m_sensorMutex);
                std::memcpy(m_sensorQuat, quat, 16);
                m_sensorTimestampMs = timestamp;
            }
            m_hasQuaternion.store(true, std::memory_order_relaxed);
            m_hasSensorData.store(true, std::memory_order_relaxed);
            m_lastSensorRecvMs.store(
                std::chrono::duration_cast<std::chrono::milliseconds>(
                    std::chrono::steady_clock::now().time_since_epoch()).count(),
                std::memory_order_relaxed);
            m_lastRotationRecvMs.store(
                std::chrono::duration_cast<std::chrono::milliseconds>(
                    std::chrono::steady_clock::now().time_since_epoch()).count(),
                std::memory_order_relaxed);
            recvCount++;
            DebugLog("Rotation pkt #%d: quat=(%.3f,%.3f,%.3f,%.3f) ts=%llu",
                recvCount, quat[0], quat[1], quat[2], quat[3], (unsigned long long)timestamp);
        } else if (bytesReceived > 0 && buffer[0] == wire::kControllerInputTag) {
            const int64_t nowMs = std::chrono::duration_cast<std::chrono::milliseconds>(
                std::chrono::steady_clock::now().time_since_epoch()).count();
            std::lock_guard<std::mutex> lock(m_inputMutex);
            m_controllerInputs.Accept(buffer, static_cast<std::size_t>(bytesReceived), nowMs);
        } else if (bytesReceived >= 4 && buffer[0] == 0x13 && m_handsEnabled.load(std::memory_order_relaxed)) {
            // Skeleton packet: [tag=0x13][timestamp_ms u64 LE][hand_id u8][num_bones u8][bone0..boneN as 7�f32 LE]
            // Convention (parent-relative, like Valve's sample driver):
            // bone 0 (root) = absolute wrist position (device pose anchor,
            // identity rotation); bones 1..30 = parent-relative offsets and
            // orientations. See ovr_bones.rs.
            static constexpr int kSkeletonPacketLen = 11 + SKELETON_BONE_COUNT * 7 * 4;
            if (bytesReceived < kSkeletonPacketLen) {
                DriverLog("Sensor: short skeleton packet (%d bytes, need %d)", bytesReceived, kSkeletonPacketLen);
                continue;
            }
            uint64_t pktTs = 0;
            std::memcpy(&pktTs, &buffer[1], 8);
            uint8_t handId = buffer[9];
            uint8_t numBones = buffer[10];
            if (handId < 2 && numBones == SKELETON_BONE_COUNT) {
                std::lock_guard<std::mutex> lock(m_skeletonMutex);
                auto& hand = m_skeletonHands[handId];
                // Out-of-order UDP arrivals carry older sender timestamps;
                // they lose to the newest accepted packet.
                if (hand.connected && pktTs < hand.packet_ts) {
                    DebugLogThrottle(100, "Skeleton pkt: dropped stale hand=%d ts=%llu (current=%llu)",
                        handId, (unsigned long long)pktTs, (unsigned long long)hand.packet_ts);
                    continue;
                }
                const uint8_t* p = &buffer[11];
                for (int i = 0; i < SKELETON_BONE_COUNT; i++) {
                    std::memcpy(hand.bones[i].pos, p, 12); p += 12;
                    std::memcpy(hand.bones[i].rot, p, 16); p += 16;
                }
                hand.connected = true;
                hand.packet_ts = pktTs;
                hand.timestamp_ms = std::chrono::duration_cast<std::chrono::milliseconds>(
                    std::chrono::steady_clock::now().time_since_epoch()).count();
                DebugLogThrottle(100, "Skeleton pkt: hand=%d bones=%d", handId, numBones);
            }
        } else {
            DriverLog("Sensor: got %d bytes, tag=0x%02x (not 0x10/0x12)", bytesReceived, buffer[0]);
        }
    }
    DriverLog("Sensor thread exiting (received %d packets total)", recvCount);
}

// Records shared-handle values whose backing resources we destroyed (KMT
// handles on Windows, dma-buf fds on Linux). The encode thread drains the
// queue before each compose (EncodePendingFrame) and evicts matching
// VulkanCompose eye-cache entries, so a recycled handle value can never be
// sampled through a stale import. Defined here (not DirectMode.cpp) so the
// POSIX build links it too.
void HmdDriver::RetireEyeHandles(const uint64_t* handles, size_t count)
{
    if (!handles || count == 0) return;
    std::lock_guard<std::mutex> lock(m_retiredMutex);
    for (size_t i = 0; i < count; i++) {
        if (handles[i] == 0) continue;
        m_retiredHandles.push_back(handles[i]);
    }
    // Bounded: if the encoder thread is not draining (no frames queued -
    // e.g. stream paused), keep the newest retirements only.
    if (m_retiredHandles.size() > 256) {
        m_retiredHandles.erase(m_retiredHandles.begin(), m_retiredHandles.end() - 256);
    }
}
