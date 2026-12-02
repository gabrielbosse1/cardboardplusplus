#include "HmdDriver.h"
#include "DriverLog.h"
#include "DebugLog.h"
#include "EncoderSettings.h"
#include <cstring>
using namespace vr;
// Creates VideoEncoder from the driver-owned settings store (never from
// bridge-side defaults); called from HmdDriver::Activate after settings load.
bool HmdDriver::InitializeVideoEncoder()
{
    DriverLog("========================================");
    DriverLog("Initializing Video Encoder...");
    DriverLog("========================================");
    if (!m_vulkan.IsReady()) {
        DriverLog("Cannot initialize encoder: no Vulkan device!");
        return false;
    }
    if (!m_settings) {
        DriverLog("Cannot initialize encoder: settings store missing!");
        return false;
    }
    m_pVideoEncoder = new VideoEncoder();
    if (!m_pVideoEncoder) {
        DriverLog("Failed to allocate VideoEncoder!");
        return false;
    }
    double w, h, fpsD, kbps, gop;
    m_settings->GetRequested("stream.width").AsNumber(w);
    m_settings->GetRequested("stream.height").AsNumber(h);
    m_settings->GetRequested("stream.fps").AsNumber(fpsD);
    m_settings->GetRequested("stream.bitrate_kbps").AsNumber(kbps);
    m_settings->GetRequested("encoder.gop").AsNumber(gop);
    m_encoderW = (int)w;
    m_encoderH = (int)h;
    m_encoderFps = (int)fpsD;
    m_encoderBitrate = (int)kbps * 1000;
    m_encoderGop = (int)gop;
    m_encoderPreset = m_settings->GetRequested("encoder.preset").IsString()
                          ? m_settings->GetRequested("encoder.preset").text
                          : "auto";
    m_encoderRateControl = m_settings->GetRequested("encoder.rate_control").IsString()
                               ? m_settings->GetRequested("encoder.rate_control").text
                               : "cbr";
    {
        std::string name = m_settings->GetRequested("encoder.name").IsString()
                               ? m_settings->GetRequested("encoder.name").text
                               : "auto";
        if (name == "libx264") {
            m_encoderUseGpu = false;
            m_encoderChoice = "libx264";
        } else if (name == "auto") {
            m_encoderUseGpu = true;
            m_encoderChoice = "";
        } else {
            m_encoderUseGpu = true;
            m_encoderChoice = name;
        }
    }
    // Seed the decoder cap from the settings store (persisted from the last
    // phone announcement / v2 set) so the very first init already respects
    // the phone's decoder limit before it re-announces over UDP.
    if (m_pendingCapW <= 0 || m_pendingCapH <= 0) {
        double capW = 0, capH = 0;
        m_settings->GetEffective("decoder.cap_width").AsNumber(capW);
        m_settings->GetEffective("decoder.cap_height").AsNumber(capH);
        if (capW >= 320 && capH >= 180 && capW <= 7680 && capH <= 7680) {
            m_pendingCapW = (int)capW & ~1;
            m_pendingCapH = (int)capH & ~1;
            DriverLog("decoder cap seeded from settings store: %dx%d", m_pendingCapW, m_pendingCapH);
        }
    }
    SanitizeEncoderDims(m_encoderW, m_encoderH);
    ClampEncoderToCap();
    int width = m_encoderW;
    int height = m_encoderH;
    int fps = m_encoderFps;
    int bitrate = m_encoderBitrate;
    bool useGpuEncoding = m_encoderUseGpu;
    DriverLog("Encoder configuration:");
    DriverLog("  Resolution: %dx%d (SBS: %dx%d per eye)", width, height, width / 2, height);
    DriverLog("  FPS: %d", fps);
    DriverLog("  Bitrate: %d bps (%d kbps)", bitrate, bitrate / 1000);
    DriverLog("  GPU Encoding: %s", useGpuEncoding ? "YES" : "NO");
    RegisterEncoderCallbacks(m_pVideoEncoder);
    if (!m_pVideoEncoder->Initialize(width, height, fps, bitrate, useGpuEncoding, &m_vulkan,
                                     m_encoderChoice.empty() ? nullptr : m_encoderChoice.c_str(),
                                     m_encoderPreset.c_str(), m_encoderRateControl.c_str(),
                                     m_encoderGop)) {
        DriverLog("VideoEncoder::Initialize failed!");
        delete m_pVideoEncoder;
        m_pVideoEncoder = nullptr;
        return false;
    }
    m_encoderInitialized = true;
    m_encoderPts = 0;
    // The store reflects what actually runs now (an init fallback can differ
    // from the requested values, e.g. a rejected codec falling back).
    MarkStreamSettingsEffective();
    DriverLog("Video Encoder initialized successfully!");
    return true;
}
// Tears down and deletes the encoder; called from Deactivate and before every re-init.
void HmdDriver::ShutdownVideoEncoder()
{
    DriverLog("Shutting down Video Encoder...");
    if (m_pVideoEncoder) {
        m_pVideoEncoder->Shutdown();
        delete m_pVideoEncoder;
        m_pVideoEncoder = nullptr;
    }
    m_encoderInitialized = false;
    DriverLog("Video Encoder shutdown complete.");
}
// Scales m_encoderW/H down to fit the phone decoder cap while keeping 16-pixel alignment; no-op without a stored cap.
void HmdDriver::ClampEncoderToCap()
{
    if (m_pendingCapW <= 0 || m_pendingCapH <= 0) {
        return;
    }
    double scale = 1.0;
    double sx = (double)m_pendingCapW / (double)m_encoderW;
    double sy = (double)m_pendingCapH / (double)m_encoderH;
    if (sx < scale) scale = sx;
    if (sy < scale) scale = sy;
    if (scale >= 0.999) {
        return;
    }
    int newW = (int)(m_encoderW * scale);
    int newH = (int)(m_encoderH * scale);
    newW = (newW / 16) * 16;
    newH = (newH / 16) * 16;
    if (newW < 320 || newH < 160) {
        DriverLog("Hardware cap %dx%d would clamp to degenerate %dx%d, keeping %dx%d",
                  m_pendingCapW, m_pendingCapH, newW, newH, m_encoderW, m_encoderH);
        return;
    }
    {
        DriverLog("Clamping encoder to hardware cap %dx%d: %dx%d -> %dx%d",
                  m_pendingCapW, m_pendingCapH, m_encoderW, m_encoderH, newW, newH);
        m_encoderW = newW;
        m_encoderH = newH;
    }
}
// Validates w/h against the 320x180..7680 range and rounds down to multiples of 16 for the H.264 encoder.
// Rules live in EncoderSettings.h so the unit tests pin exactly what ships.
bool HmdDriver::SanitizeEncoderDims(int& w, int& h)
{
    return cbpp::SanitizeEncoderDims(w, h);
}
// Routes encoded packets to OnEncodedPacket (UDP fan-out) and telemetry to the bridge SHM publisher.
void HmdDriver::RegisterEncoderCallbacks(VideoEncoder* enc)
{
    enc->SetEncodedPacketCallback([this](uint8_t* data, int size, int64_t pts, bool keyframe) {
        OnEncodedPacket(data, size, pts, keyframe);
    });
    enc->SetTelemetryCallback([this](const cbpp::PayloadTelemetry& t) {
        if (m_bridgeInitialized.load(std::memory_order_relaxed) && m_bridgeServer.running()) {
            m_bridgeServer.PublishTelemetry(t);
        }
    });
}
// Validates and stores w/h/fps/bitrate/gpu choice labeled by reason, then rebuilds the encoder when values change meaningfully.
bool HmdDriver::ApplyEncoderSettings(int w, int h, int fps, int bitrateBps, bool useGpu, const char* reason,
                                     const char* codec, const char* preset, const char* rateControl, int gop)
{
    WaitEncoderIdle();
    std::lock_guard<std::mutex> lock(m_encoderMutex);
    DebugLog("%s: request %dx%d @%d fps, %d bps, gpu=%d (current %dx%d @%d, %d bps, gpu=%d)",
             reason, w, h, fps, bitrateBps, useGpu ? 1 : 0,
             m_encoderW, m_encoderH, m_encoderFps, m_encoderBitrate, m_encoderUseGpu ? 1 : 0);
    const cbpp::ValidatedEncoderSettings v =
        cbpp::ValidateEncoderSettings(w, h, fps, bitrateBps,
                                      m_encoderW, m_encoderH, m_encoderFps, m_encoderBitrate);
    int newW = v.width, newH = v.height;
    if (!v.dimsValid) {
        DriverLog("%s: rejecting bad dims %dx%d, keeping %dx%d",
                  reason, w, h, m_encoderW, m_encoderH);
    }
    int newFps = v.fps;
    int newBitrate = v.bitrateBps;
    if (v.fpsAdjusted || v.bitrateAdjusted) {
        DebugLog("%s: out-of-range values dropped -> fps=%d bps=%d", reason, newFps, newBitrate);
    }
    bool newGpu = useGpu;
    int oldW = m_encoderW;
    int oldH = m_encoderH;
    int oldFps = m_encoderFps;
    int oldBitrate = m_encoderBitrate;
    bool oldGpu = m_encoderUseGpu;
    std::string oldChoice = m_encoderChoice;
    std::string oldPreset = m_encoderPreset;
    std::string oldRateControl = m_encoderRateControl;
    int oldGop = m_encoderGop;
    if (codec) m_encoderChoice = codec;
    else if (useGpu != oldGpu) m_encoderChoice = useGpu ? "gpu" : "cpu";
    if (preset) m_encoderPreset = preset;
    if (rateControl) m_encoderRateControl = rateControl;
    if (gop > 0) m_encoderGop = gop;
    m_encoderW = newW;
    m_encoderH = newH;
    m_encoderFps = newFps;
    m_encoderBitrate = newBitrate;
    m_encoderUseGpu = newGpu;
    ClampEncoderToCap();
    DebugLog("%s: applied %dx%d @%d fps, %d bps, gpu=%d",
             reason, m_encoderW, m_encoderH, m_encoderFps, m_encoderBitrate, m_encoderUseGpu ? 1 : 0);
    if (!m_encoderInitialized || !m_pVideoEncoder) {
        DriverLog("%s stored (encoder not ready, applied on init)", reason);
        return true;
    }
    bool meaningful = (m_encoderW != oldW || m_encoderH != oldH || m_encoderFps != oldFps ||
                       m_encoderBitrate != oldBitrate || m_encoderUseGpu != oldGpu || m_encoderChoice != oldChoice ||
                       m_encoderPreset != oldPreset || m_encoderRateControl != oldRateControl || m_encoderGop != oldGop);
    if (!meaningful) {
        // The requested values are already the running values. "Nothing to do"
        // is success, not a failed apply — otherwise the store keeps the change
        // pending forever.
        return true;
    }
    DriverLog("Re-initializing encoder from %s: %dx%d @%d fps, %d kbps, gpu=%d",
              reason, m_encoderW, m_encoderH, m_encoderFps, m_encoderBitrate / 1000, m_encoderUseGpu ? 1 : 0);
    m_pVideoEncoder->Shutdown();
    delete m_pVideoEncoder;
    m_pVideoEncoder = nullptr;
    m_encoderInitialized = false;
    m_pVideoEncoder = new VideoEncoder();
    if (!m_pVideoEncoder) {
        DriverLog("Failed to allocate VideoEncoder during %s re-init!", reason);
        return false;
    }
    RegisterEncoderCallbacks(m_pVideoEncoder);
    if (!m_pVideoEncoder->Initialize(m_encoderW, m_encoderH, m_encoderFps, m_encoderBitrate, m_encoderUseGpu,
                                     &m_vulkan, m_encoderChoice.c_str(), m_encoderPreset.c_str(),
                                     m_encoderRateControl.c_str(), m_encoderGop)) {
        DriverLog("VideoEncoder re-init failed under %s!", reason);
        delete m_pVideoEncoder;
        m_pVideoEncoder = nullptr;
        return false;
    }
    m_encoderInitialized = true;
    m_encoderPts = 0;
    DriverLog("Encoder re-initialized at %dx%d @%d fps from %s", m_encoderW, m_encoderH, m_encoderFps, reason);
    return true;
}
// Maps BRIDGE_CFG onto the encoder path. Named codecs are attempted explicitly.
bool HmdDriver::ApplyBridgeCfg(int fps, int bitrateKbps, const char* codec)
{
    if (!codec) return false;
    bool newGpu;
    if (strcmp(codec, "libx264") == 0 || strcmp(codec, "cpu") == 0) newGpu = false;
    else if (strcmp(codec, "h264_amf") == 0 || strcmp(codec, "h264_nvenc") == 0 ||
             strcmp(codec, "h264_qsv") == 0 || strcmp(codec, "h264_vaapi") == 0 ||
             strcmp(codec, "gpu") == 0 || strcmp(codec, "auto") == 0) newGpu = true;
    else { DriverLog("Unknown encoder choice: %s", codec); return false; }
    int bps = (bitrateKbps >= 1 && bitrateKbps <= 100000) ? bitrateKbps * 1000 : -1;
    return ApplyEncoderSettings(m_encoderW, m_encoderH, fps, bps, newGpu, "BRIDGE_CFG", codec);
}
// Stores the phone CARDBOARD_CAP size and clamps the running encoder to it; held for init when the encoder is absent.
bool HmdDriver::ApplyHardwareCap(int capW, int capH)
{
    if (capW < 320 || capH < 180 || capW > 7680 || capH > 7680) {
        DriverLog("Hardware cap %dx%d out of range (320x180-7680), ignored", capW, capH);
        return false;
    }
    capW &= ~1;
    capH &= ~1;
    // Persist into the driver-fact store: InitializeVideoEncoder seeds
    // m_pendingCap from GetEffective("decoder.cap_*") on the next init, so
    // without SetFact the cap only lived in m_pendingCapW/H and a SteamVR
    // restart (before the phone re-announces) re-initialized the encoder
    // unclamped. SetFact is the only writer for read_only facts.
    m_settings->SetFact("decoder.cap_width", cbpp::Json::OfInt(capW));
    m_settings->SetFact("decoder.cap_height", cbpp::Json::OfInt(capH));
    int clampedW, clampedH, fps, bitrate;
    bool gpu;
    {
        std::lock_guard<std::mutex> lock(m_encoderMutex);
        m_pendingCapW = capW;
        m_pendingCapH = capH;
        if (!m_encoderInitialized || !m_pVideoEncoder) {
            DriverLog("Hardware cap %dx%d received (encoder not ready, applied on init)", capW, capH);
            return true;
        }
        int oldW = m_encoderW;
        int oldH = m_encoderH;
        ClampEncoderToCap();
        if (m_encoderW == oldW && m_encoderH == oldH) {
            DriverLog("Hardware cap %dx%d >= current encoder %dx%d, no change", capW, capH, oldW, oldH);
            return false;
        }
        DriverLog("Re-initializing encoder under hardware cap %dx%d: %dx%d -> %dx%d",
                  capW, capH, oldW, oldH, m_encoderW, m_encoderH);
        clampedW = m_encoderW;
        clampedH = m_encoderH;
        fps = m_encoderFps;
        bitrate = m_encoderBitrate;
        gpu = m_encoderUseGpu;
    }
    return ApplyEncoderSettings(clampedW, clampedH, fps, bitrate, gpu, "hardware-cap");
}