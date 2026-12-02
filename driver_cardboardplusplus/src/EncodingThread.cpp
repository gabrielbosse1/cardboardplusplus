#include "HmdDriver.h"
#include "DriverLog.h"
#include "EncoderProbe.h"
#include <chrono>
#include <mutex>
#include <utility>
#include <vector>
using namespace vr;
namespace {
// Any encode stage slower than this is reported with its name; the compositor
// log can only say the render thread stalled, not which stage held it up.
constexpr long long kSlowStageUs = 200000;
}  // namespace
// Encoding thread loop started from Activate; waits for Present to queue a frame, encodes it, then signals idle.
void HmdDriver::EncodingThreadFunc()
{
    while (m_encodingRunning) {
        std::unique_lock<std::mutex> lock(m_encodeMutex);
#ifdef _WIN32
        // Windows-only idle heartbeat: when SteamVR stops presenting (no app,
        // dashboard idle), no new frames reach this thread and the UDP stream
        // freezes on the last picture — a late-joining bridge or phone then
        // never sees an IDR and shows nothing. Re-encode the last composed
        // NV12 every 100 ms so the stream stays decodable while idle (the
        // encoder's short GOP turns every 10th re-send into an IDR). Linux
        // keeps the original blocking wait (protected baseline).
        bool queued = m_encodeCv.wait_for(lock, std::chrono::milliseconds(100),
                                          [this] { return m_frameQueued || !m_encodingRunning; });
        if (!m_encodingRunning) break;
        if (!queued) {
            lock.unlock();
            HeartbeatEncode();
            continue;
        }
#else
        m_encodeCv.wait(lock, [this] { return m_frameQueued || !m_encodingRunning; });
        if (!m_encodingRunning) break;
#endif
        m_frameQueued = false;
        PendingFrame frame = m_pendingFrame;
        lock.unlock();
        EncodePendingFrame(frame);
        ApplyRuntimeEncoderFallback();
        {
            std::lock_guard<std::mutex> lock(m_encodeDoneMutex);
            m_encodeDone = true;
        }
        m_encodeDoneCv.notify_all();
    }
}

// One-shot runtime fallback: routes encoder.name=libx264 through the settings
// store so the change persists, rebuilds the encoder via the apply hook, and
// broadcasts `changed` to every control client. Runs on the encoding thread
// with NO lock held — the store's apply hook re-enters the encoder mutex.
void HmdDriver::ApplyRuntimeEncoderFallback()
{
    if (!m_encoderFallbackPending.exchange(false)) {
        return;
    }
    if (!m_settings) {
        return;
    }
    const cbpp::SetOutcome out = m_settings->RequestChange("encoder.name", cbpp::Json::OfStr("libx264"));
    if (out.result == cbpp::SetValueResult::Ok) {
        DriverLog("runtime fallback: encoder.name=libx264 requested through the settings store");
    } else {
        DriverLog("runtime fallback request failed: %s", out.detail.c_str());
    }
}

// Re-encodes the last produced frame while SteamVR is idle (see
// EncodingThreadFunc). Runs on the encoding thread; the encoder lock is the
// same one EncodePendingFrame holds, so the frame source cannot change under
// us. Done-flag bookkeeping is deliberately skipped: no Present queued a frame.
void HmdDriver::HeartbeatEncode()
{
    std::lock_guard<std::mutex> lock(m_encoderMutex);
    if (!m_encoderInitialized || !m_pVideoEncoder) return;
    if (!m_pVideoEncoder->ReencodeLastFrame(m_lastFramePts + 1)) return;
    m_lastFramePts++;
}
// Runs the full GPU compose + readback + NV12 convert + FFmpeg encode chain for one queued frame.
void HmdDriver::EncodePendingFrame(const PendingFrame& frame)
{
    std::lock_guard<std::mutex> lock(m_encoderMutex);
    if (!m_encoderInitialized || !m_pVideoEncoder) return;
    // Evict eye-import cache entries for shared handles the Present thread
    // destroyed since the last frame (private-copy recreation, swap-set
    // teardown). The kernel recycles KMT handle values (Windows) and dma-buf
    // fds (Linux), so a stale entry would sample a DIFFERENT texture after an
    // app switch - black/garbage frames. Runs on both platforms: the POSIX
    // path used to skip this and hit the same fd-reuse staleness.
    {
        std::vector<uint64_t> retired;
        {
            std::lock_guard<std::mutex> rlock(m_retiredMutex);
            retired.swap(m_retiredHandles);
        }
        if (!retired.empty()) m_pVideoEncoder->InvalidateCachedEyes(retired.data(), retired.size());
    }
    if (frame.layers.empty()) return;
    static bool loggedFirstEncode = false;
    if (!loggedFirstEncode) {
        loggedFirstEncode = true;
        DriverLog("Encode: first frame, layers=%zu", frame.layers.size());
    }
    auto stageStart = std::chrono::steady_clock::now();
    auto noteStage = [&](const char* name) {
        long long us = std::chrono::duration_cast<std::chrono::microseconds>(
                           std::chrono::steady_clock::now() - stageStart).count();
        if (us >= kSlowStageUs) {
            static unsigned s_count = 0;
            if (++s_count <= 5 || s_count % 20 == 0) {
                DriverLog("[STALL] encode %s took %lld ms (stalls=%u)", name, us / 1000, s_count);
            }
        }
        stageStart = std::chrono::steady_clock::now();
    };
    std::vector<GpuImage> lefts, rights;
    lefts.reserve(frame.layers.size());
    rights.reserve(frame.layers.size());
    for (const auto& l : frame.layers) {
        lefts.push_back(l.left);
        rights.push_back(l.right);
    }
    std::vector<VideoEncoder::LayerBounds> lbL, lbR;
    lbL.reserve(frame.layers.size());
    lbR.reserve(frame.layers.size());
    for (const auto& l : frame.layers) {
        lbL.push_back({ l.boundsLeft.uMin, l.boundsLeft.vMin, l.boundsLeft.uMax, l.boundsLeft.vMax });
        lbR.push_back({ l.boundsRight.uMin, l.boundsRight.vMin, l.boundsRight.uMax, l.boundsRight.vMax });
    }
    if (!m_pVideoEncoder->ComposeSBSGPU(lefts, rights, lbL, lbR)) {
        // While the compose pipeline is down this runs once per queued frame;
        // an unthrottled line per frame filled vrserver.txt in seconds and
        // rotated away the app-transition evidence.
        static unsigned s_composeFailLog = 0;
        if (++s_composeFailLog <= 5 || s_composeFailLog % 300 == 0) {
            DriverLog("ComposeSBSGPU failed for pts=%lld (drop=%u)",
                      (long long)frame.pts, s_composeFailLog);
        }
        return;
    }
    static bool loggedCompose = false;
    if (!loggedCompose) { loggedCompose = true; DriverLog("Encode: compose ok"); }
    noteStage("ComposeSBSGPU");
    if (!m_pVideoEncoder->ReadbackToBuffer()) {
        // Rate-limited: at frame rate this floods the SteamVR log, and the log
        // write takes a SteamVR-internal lock on the encode thread.
        static unsigned s_readbackFailCount = 0;
        if (++s_readbackFailCount <= 5 || s_readbackFailCount % 60 == 0) {
            DriverLog("ReadbackToBuffer failed for pts=%lld (drop=%u)",
                      (long long)frame.pts, s_readbackFailCount);
        }
        noteStage("ReadbackToBuffer");
        return;
    }
    static bool loggedReadback = false;
    if (!loggedReadback) { loggedReadback = true; DriverLog("Encode: readback ok"); }
    noteStage("ReadbackToBuffer");
    if (!m_pVideoEncoder->ConvertFrame()) {
        DriverLog("ConvertFrame failed for pts=%lld", (long long)frame.pts);
        return;
    }
    static bool loggedConvert = false;
    if (!loggedConvert) { loggedConvert = true; DriverLog("Encode: convert ok"); }
    noteStage("ConvertFrame");
    if (!m_pVideoEncoder->FinishEncode(frame.pts)) {
        // Sustained encoder-stage failure trips the runtime fallback (below)
        // so a dead hardware encoder cannot brick the stream.
        const unsigned streak = ++m_encodeFailStreak;
        if (streak == 30u || streak == 120u || streak % 600u == 0u) {
            DriverLog("FinishEncode failed for pts=%lld (streak=%u)",
                      (long long)frame.pts, streak);
        }
        if (cbpp::ShouldTriggerEncoderFallback(streak, m_encoderChoice, m_encoderFallbackPending.load())) {
            DriverLog("encoder failing repeatedly (%u consecutive); scheduling software fallback", streak);
            m_encoderFallbackPending.store(true);
        }
    } else {
        m_encodeFailStreak.store(0);
        m_lastFramePts = frame.pts;
    }
    static bool loggedFinish = false;
    if (!loggedFinish) { loggedFinish = true; DriverLog("Encode: finish ok"); }
    noteStage("FinishEncode");
}