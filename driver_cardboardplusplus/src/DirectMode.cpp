#include "HmdDriver.h"
#include <cstdarg>
#include "DriverLog.h"
#include <dxgi.h>
#include <dxgi1_2.h>
#include <atomic>
#include <chrono>
#include <cstring>
#include <memory>
#include <mutex>
#include <vector>
#pragma comment(lib, "d3d11.lib")
#pragma comment(lib, "dxgi.lib")
using namespace vr;

namespace {
// Compositor-facing driver calls run on SteamVR's render thread, so a slow one
// can trip the compositor watchdog and abort it. The compositor log then only
// says "Render thread in CRenderThread::Update", naming no driver call; this
// reports which callback stalled and for how long.

// Rate-limited always-on log (30 s window), used for the failure paths that
// explain user-visible black/frozen windows: DRIVER_DIAG builds log these
// loudly, but release builds the user runs must still leave a trace.
static void LogThrottled(const char* pFormat, ...)
{
    static std::atomic<long long> s_lastNs{0};
    long long nowNs = std::chrono::steady_clock::now().time_since_epoch().count();
    long long prev = s_lastNs.load(std::memory_order_relaxed);
    if (nowNs - prev < 30LL * 1000 * 1000 * 1000) return;
    if (!s_lastNs.compare_exchange_strong(prev, nowNs, std::memory_order_relaxed)) return;
    char buf[512];
    va_list ap;
    va_start(ap, pFormat);
    vsnprintf(buf, sizeof(buf), pFormat, ap);
    va_end(ap);
    DriverLog("%s", buf);
}

class StallScope {
 public:
    explicit StallScope(const char* name)
        : name_(name), start_(std::chrono::steady_clock::now()) {}
    ~StallScope() {
        long long us = std::chrono::duration_cast<std::chrono::microseconds>(
                           std::chrono::steady_clock::now() - start_).count();
        if (us < kStallLogUs) return;
        static unsigned s_count = 0;
        if (++s_count <= 5 || s_count % 20 == 0) {
            DriverLog("[STALL] %s took %lld ms (stalls=%u)", name_, us / 1000, s_count);
        }
    }
 private:
    // A stall long enough to reach SteamVR's ~6 s watchdog budget; anything
    // under this is normal jitter on a busy compositor.
    static constexpr long long kStallLogUs = 200000;
    const char* name_;
    std::chrono::steady_clock::time_point start_;
};
}  // namespace

#ifdef _DEBUG
#define DRIVER_DIAG
#endif
#ifdef DRIVER_DIAG
static std::atomic<int> g_submitLayerCount{ 0 };
#endif
// SteamVR per-process diagnostic counter, active only in debug/diag builds.
// Called by the SteamVR compositor to allocate 3 shared host textures on the
// Windows platform layer; records their shared handles in the handle maps.
void HmdDriver::CreateSwapTextureSet(uint32_t unPid, const SwapTextureSetDesc_t* pSwapTextureSetDesc, SwapTextureSet_t* pOutSwapTextureSet)
{
    if (pOutSwapTextureSet) {
        std::memset(pOutSwapTextureSet, 0, sizeof(*pOutSwapTextureSet));
    }
    if (!pSwapTextureSetDesc || !pOutSwapTextureSet) return;
    if (pSwapTextureSetDesc->nSampleCount > 1) {
        DriverLog("CreateSwapTextureSet: unsupported sample count %u", pSwapTextureSetDesc->nSampleCount);
        return;
    }
    StallScope stall("CreateSwapTextureSet");
    DriverLog("CreateSwapTextureSet called: width=%d, height=%d, format=%d, samples=%d",
        pSwapTextureSetDesc->nWidth, pSwapTextureSetDesc->nHeight, pSwapTextureSetDesc->nFormat, pSwapTextureSetDesc->nSampleCount);
    WaitEncoderIdle();
    {
        std::lock_guard<std::mutex> lock(m_encoderMutex);
        D3D11_TEXTURE2D_DESC desc = {};
        desc.Width = pSwapTextureSetDesc->nWidth;
        desc.Height = pSwapTextureSetDesc->nHeight;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.Format = (DXGI_FORMAT)pSwapTextureSetDesc->nFormat;
        desc.SampleDesc.Count = 1;
        desc.SampleDesc.Quality = 0;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        desc.CPUAccessFlags = 0;
        desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED;
        std::shared_ptr<SwapTextureSet> set = std::make_shared<SwapTextureSet>();
        set->nextIndex = 0;
        auto rollback = [&](int created) {
            for (int j = 0; j < created; j++) {
                m_textureHandleMap.erase((vr::SharedTextureHandle_t)set->sharedHandles[j]);
                m_setByHandle.erase((vr::SharedTextureHandle_t)set->sharedHandles[j]);
                if (set->images[j]) {
                    set->images[j]->Release();
                    set->images[j] = nullptr;
                }
            }
        };
        for (int i = 0; i < 3; i++) {
            ID3D11Texture2D* pTexture = nullptr;
            HRESULT hr = m_pHostDevice->CreateTexture2D(&desc, nullptr, &pTexture);
            if (FAILED(hr)) {
                DriverLog("Failed to create texture %d! HRESULT: 0x%x", i, hr);
                rollback(i);
                return;
            }
            IDXGIResource* pResource = nullptr;
            hr = pTexture->QueryInterface(__uuidof(IDXGIResource), (void**)&pResource);
            if (FAILED(hr)) {
                DriverLog("Failed to get the host resource for texture %d! HRESULT: 0x%x", i, hr);
                pTexture->Release();
                rollback(i);
                return;
            }
            HANDLE hSharedHandle = nullptr;
            hr = pResource->GetSharedHandle(&hSharedHandle);
            pResource->Release();
            if (FAILED(hr)) {
                DriverLog("Failed to get shared handle for texture %d! HRESULT: 0x%x", i, hr);
                pTexture->Release();
                rollback(i);
                return;
            }
            pOutSwapTextureSet->rSharedTextureHandles[i] = (vr::SharedTextureHandle_t)hSharedHandle;
            set->images[i] = pTexture;
            set->sharedHandles[i] = hSharedHandle;
            {
                std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
                m_textureHandleMap[(vr::SharedTextureHandle_t)hSharedHandle] = pTexture;
                m_setByHandle[(vr::SharedTextureHandle_t)hSharedHandle] = set;
            }
            DriverLog("Texture %d: handle=%llu", i, (uint64_t)hSharedHandle);
        }
        pOutSwapTextureSet->unTextureFlags = 0;
        m_swapTextureSets[unPid].push_back(set);
    }
    DriverLog("CreateSwapTextureSet complete for pid=%d", unPid);
}
// Called by the compositor to release one triple-set; waits for the encoder to idle, then erases its handle entries.
void HmdDriver::DestroySwapTextureSet(vr::SharedTextureHandle_t sharedTextureHandle)
{
    StallScope stall("DestroySwapTextureSet");
    DriverLog("DestroySwapTextureSet called: handle=%llu", (uint64_t)sharedTextureHandle);
    WaitEncoderIdle();
    std::shared_ptr<SwapTextureSet> set;
    uint64_t retired[3] = { 0, 0, 0 };
    {
        // Erase under the map lock so a concurrent Present can neither resolve
        // a dying texture nor race the map mutation itself. The actual Release
        // happens after unlock; Present holds AddRefs on anything it is using,
        // so this cannot destroy a texture mid-copy any more.
        std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
        auto it = m_setByHandle.find(sharedTextureHandle);
        if (it == m_setByHandle.end()) {
            return;
        }
        set = it->second;
        for (int i = 0; i < 3; i++) {
            m_textureHandleMap.erase((vr::SharedTextureHandle_t)set->sharedHandles[i]);
            m_setByHandle.erase((vr::SharedTextureHandle_t)set->sharedHandles[i]);
            retired[i] = (uint64_t)(uintptr_t)set->sharedHandles[i];
        }
        for (auto& pair : m_swapTextureSets) {
            for (auto sit = pair.second.begin(); sit != pair.second.end(); ++sit) {
                if (*sit == set) {
                    pair.second.erase(sit);
                    break;
                }
            }
        }
    }
    for (int i = 0; i < 3; i++) {
        if (set->images[i]) {
            set->images[i]->Release();
            set->images[i] = nullptr;
        }
    }
    RetireEyeHandles(retired, 3);
}
// Called when a VR app exits; drops every swap-set for unPid and clears any queued frame.
void HmdDriver::DestroyAllSwapTextureSets(uint32_t unPid)
{
    StallScope stall("DestroyAllSwapTextureSets");
    DriverLog("DestroyAllSwapTextureSets called for pid=%d", unPid);
    m_sceneTearingDown = true;
    WaitEncoderIdle();
    {
        std::lock_guard<std::mutex> lock(m_encodeMutex);
        m_frameQueued = false;
        m_pendingFrame = { 0, false };
    }
    std::vector<uint64_t> retired;
    std::vector<ID3D11Texture2D*> toRelease;
    {
        std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
        auto it = m_swapTextureSets.find(unPid);
        if (it != m_swapTextureSets.end()) {
            for (auto& set : it->second) {
                for (int i = 0; i < 3; i++) {
                    m_textureHandleMap.erase((vr::SharedTextureHandle_t)set->sharedHandles[i]);
                    m_setByHandle.erase((vr::SharedTextureHandle_t)set->sharedHandles[i]);
                    retired.push_back((uint64_t)(uintptr_t)set->sharedHandles[i]);
                    if (set->images[i]) toRelease.push_back(set->images[i]);
                }
            }
            m_swapTextureSets.erase(it);
        }
    }
    // Releases happen outside the map lock; Present holds AddRefs on any
    // texture it is still copying from, so this cannot destroy a texture
    // mid-copy. The encoder already idled above.
    for (ID3D11Texture2D* tex : toRelease) tex->Release();
    if (!retired.empty()) RetireEyeHandles(retired.data(), retired.size());
    m_sceneTearingDown = false;
}
// Called by the compositor to rotate each eye's triple-buffer index; writes the next index into pIndices.
void HmdDriver::GetNextSwapTextureSetIndex(vr::SharedTextureHandle_t sharedTextureHandles[2], uint32_t(*pIndices)[2])
{
    if (!pIndices) return;
    std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
    for (int eye = 0; eye < 2; eye++) {
        auto it = m_setByHandle.find(sharedTextureHandles[eye]);
        if (it == m_setByHandle.end()) {
            (*pIndices)[eye] = 0;
            continue;
        }
        uint32_t idx = it->second->nextIndex;
        it->second->nextIndex = (idx + 1) % 3;
        (*pIndices)[eye] = idx;
    }
}
// Called by the compositor per submitted layer; queues handles + bounds for the Present thread (cap 16).
void HmdDriver::SubmitLayer(const SubmitLayerPerEye_t(&perEye)[2])
{
#ifdef DRIVER_DIAG
    static long long lastLog = 0;
    long long nowNs = std::chrono::steady_clock::now().time_since_epoch().count();
    if (nowNs - lastLog >= 1'000'000'000LL) {
        lastLog = nowNs;
        DriverLog("SubmitLayer called - left: %llu, right: %llu",
            (uint64_t)perEye[0].hTexture, (uint64_t)perEye[1].hTexture);
    }
#endif
    SubmitLayerInfo info;
    info.hTextureLeft = perEye[0].hTexture;
    info.hTextureRight = perEye[1].hTexture;
    info.boundsLeft = perEye[0].bounds;
    info.boundsRight = perEye[1].bounds;
    {
        std::lock_guard<std::mutex> lock(m_submitLayersMutex);
        if (m_submitLayers.size() < 16) {
            m_submitLayers.push_back(info);
            m_hasSubmit.store(true, std::memory_order_release);
        }
    }
#ifdef DRIVER_DIAG
    g_submitLayerCount++;
#endif
}
// Called by the compositor at vsync with the sync texture; resolves queued layers into private copies and wakes the encoding thread.
void HmdDriver::Present(vr::SharedTextureHandle_t syncTexture)
{
    StallScope stall("Present");
    if (!m_streamEnabled.load(std::memory_order_relaxed)) {
        return;
    }
    m_presentCount++;
#ifdef DRIVER_DIAG
    {
        long long nowNs = std::chrono::steady_clock::now().time_since_epoch().count();
        if (m_lastPresentLogNs == 0) m_lastPresentLogNs = nowNs;
        if (nowNs - m_lastPresentLogNs >= 1'000'000'000LL) {
            double presentFps = m_presentCount * 1e9 / (nowNs - m_lastPresentLogNs);
            DriverLog("Present rate: %.1f fps (count=%d)", presentFps, m_presentCount);
            m_presentCount = 0;
            m_lastPresentLogNs = nowNs;
        }
    }
#endif
    if (!AcquireSyncTexture(syncTexture)) {
#ifdef DRIVER_DIAG
        static int syncFailCount = 0;
        if (++syncFailCount <= 5 || syncFailCount % 30 == 0)
            DriverLog("Present SKIPPED: AcquireSync failed (count=%d)", syncFailCount);
#endif
        return;
    }
    if (!m_hasSubmit.load(std::memory_order_acquire) || !m_encoderInitialized || !m_pVideoEncoder) {
#ifdef DRIVER_DIAG
        static int skipCount = 0;
        if (++skipCount <= 5 || skipCount % 30 == 0)
            DriverLog("Present SKIPPED: hasSubmit=%d encInit=%d enc=%p (count=%d)",
                      (int)m_hasSubmit.load(std::memory_order_relaxed), m_encoderInitialized, m_pVideoEncoder, skipCount);
#endif
        ReleaseSyncTexture();
        return;
    }
    std::vector<SubmitLayerInfo> submitted;
    {
        std::lock_guard<std::mutex> lock(m_submitLayersMutex);
        submitted.swap(m_submitLayers);
        m_submitLayers.clear();
        m_hasSubmit.store(false, std::memory_order_release);
    }
    if (m_sceneTearingDown) {
        ReleaseSyncTexture();
        return;
    }
    std::vector<SubmitLayerInfo> validLayers;
    std::vector<std::pair<ID3D11Texture2D*, ID3D11Texture2D*>> resolved;
    validLayers.reserve(submitted.size());
    resolved.reserve(submitted.size());
    {
        // Resolve under the map lock and AddRef every texture we hand out:
        // teardown on another thread may erase + Release concurrently. The
        // extra COM refs keep the objects alive until we finish copying.
        std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
        for (const auto& layer : submitted) {
            ID3D11Texture2D* pL = nullptr;
            ID3D11Texture2D* pR = nullptr;
            auto itL = m_textureHandleMap.find(layer.hTextureLeft);
            if (itL != m_textureHandleMap.end()) { pL = itL->second; pL->AddRef(); }
            auto itR = m_textureHandleMap.find(layer.hTextureRight);
            if (itR != m_textureHandleMap.end()) { pR = itR->second; pR->AddRef(); }
            if (pL && pR) {
                validLayers.push_back(layer);
                resolved.push_back({ pL, pR });
            } else {
                if (pL) pL->Release();
                if (pR) pR->Release();
            }
        }
    }
    if (resolved.empty()) {
        LogThrottled("Present: no submitted layer resolves (submitted=%zu, map_size=%zu) - phone keeps the last frame",
                     submitted.size(), m_textureHandleMap.size());
        ReleaseSyncTexture();
        return;
    }
#ifdef DRIVER_DIAG
    {
        static int s_diagPresent = 0;
        if (++s_diagPresent % 120 == 0) {
            D3D11_TEXTURE2D_DESC dL = {}, dR = {};
            resolved.front().first->GetDesc(&dL);
            resolved.front().second->GetDesc(&dR);
            int submits = g_submitLayerCount.exchange(0);
            DriverLog("[DIAG Present] #%d AcquireOK=%d layers=%zu submits/120f=%d firstLfmt=0x%x(%ux%u) firstRfmt=0x%x(%ux%u)",
                s_diagPresent, (int)(m_syncAcquired ? 1 : 0), submitted.size(), submits,
                (uint32_t)dL.Format, dL.Width, dL.Height,
                (uint32_t)dR.Format, dR.Width, dR.Height);
        }
    }
#endif
    {
        std::lock_guard<std::mutex> lock(m_encodeDoneMutex);
        if (!m_encodeDone) {
#ifdef DRIVER_DIAG
            static int dropCount = 0;
            if (++dropCount <= 5 || dropCount % 60 == 0)
                DriverLog("Present DROPPED: encoder busy (drop=%d)", dropCount);
#endif
            for (auto& pr : resolved) { pr.first->Release(); pr.second->Release(); }
            ReleaseSyncTexture();
            return;
        }
    }
    // Pace the stream to the configured fps. The compositor presents at the
    // HMD refresh rate (often 90-120 Hz); encoding every frame overruns the
    // phone decoder, which then drops frames and re-requests keyframes in a
    // loop. A due-time accumulator keeps the average rate at stream.fps even
    // when the present rate is not a multiple of it, and the next Present
    // supersedes a skipped frame.
    if (m_encoderFps > 0) {
        const uint64_t nowUs = std::chrono::duration_cast<std::chrono::microseconds>(
            std::chrono::steady_clock::now().time_since_epoch()).count();
        if (m_nextEncodeDueUs == 0) m_nextEncodeDueUs = nowUs;
        if (nowUs < m_nextEncodeDueUs) {
            for (auto& pr : resolved) { pr.first->Release(); pr.second->Release(); }
            ReleaseSyncTexture();
            return;
        }
        m_nextEncodeDueUs = std::max(nowUs, m_nextEncodeDueUs + 1000000ULL / (uint64_t)m_encoderFps);
    }
        // Layers whose copy succeeded this frame (present-thread scope so the
        // queue phase below can skip the timed-out ones).
        std::vector<size_t> copied;
        {
        if (!EnsureLayerCopies(validLayers, resolved)) {
            DriverLog("Failed to create private eye copies on Present thread");
            for (auto& pr : resolved) { pr.first->Release(); pr.second->Release(); }
            ReleaseSyncTexture();
            return;
        }
        // Acquire + copy PER LAYER with a 40 ms mutex bound. WAIT_TIMEOUT and
        // WAIT_ABANDONED are positive HRESULTs, but do not grant the mutex.
        // An app tearing down while holding its mutexes must not stall
        // Present long enough for SteamVR to reproject: one stuck layer costs
        // at most 80 ms (two eyes) and loses only its own half of one frame;
        // the other layers still compose.
        copied.reserve(resolved.size());
        for (size_t i = 0; i < resolved.size(); i++) {
            LayerCopy& c = m_layerCopies[i];
            HRESULT left = c.syncLeft ? c.syncLeft->AcquireSync(0, 40) : E_FAIL;
            bool leftHeld = left == S_OK;
            HRESULT right = leftHeld && c.syncRight ? c.syncRight->AcquireSync(0, 40) : E_FAIL;
            bool rightHeld = right == S_OK;
            if (!leftHeld || !rightHeld) {
                LogThrottled("Eye copy mutex acquisition failed (layer %zu/%zu): left=0x%x right=0x%x - layer skipped",
                             i, resolved.size(), left, right);
                // Force the affected copy to be recreated on the next frame if
                // either keyed mutex reports an abandoned resource.
                if (left == WAIT_ABANDONED || right == WAIT_ABANDONED) c.width = 0;
                if (leftHeld && c.syncLeft) c.syncLeft->ReleaseSync(0);
                continue;
            }
            m_pHostContext->CopySubresourceRegion(c.pLeft, 0, 0, 0, 0,
                                                 resolved[i].first, 0, nullptr);
            m_pHostContext->CopySubresourceRegion(c.pRight, 0, 0, 0, 0,
                                                 resolved[i].second, 0, nullptr);
            m_pHostContext->Flush();
            c.syncLeft->ReleaseSync(0);
            c.syncRight->ReleaseSync(0);
            copied.push_back(i);
        }
        if (copied.empty()) {
            LogThrottled("Present: every layer's copy mutex timed out (%zu layers) - frame dropped",
                         resolved.size());
            for (auto& pr : resolved) { pr.first->Release(); pr.second->Release(); }
            ReleaseSyncTexture();
            return;
        }
        }
    {
        std::lock_guard<std::mutex> lock(m_encodeMutex);
        m_pendingFrame = { m_encoderPts++, true };
        m_pendingFrame.layers.clear();
        for (size_t i = 0; i < resolved.size() && i < m_layerCopies.size(); i++) {
            if (!m_layerCopies[i].hLeft || !m_layerCopies[i].hRight) continue;
            // Skip layers whose copy mutex timed out above (content not
            // refreshed this frame; queueing stale content would smear).
            bool wasCopied = false;
            for (size_t ci : copied) { if (ci == i) { wasCopied = true; break; } }
            if (!wasCopied) continue;
            PendingFrame::PendingLayer pl;
            const LayerCopy& c = m_layerCopies[i];
            pl.left.handle = (uint64_t)(uintptr_t)c.hLeft;
            pl.left.width = (uint32_t)c.width;
            pl.left.height = (uint32_t)c.height;
            pl.left.format = (uint32_t)c.format;
            pl.left.synchronized = c.syncLeft != nullptr;
            pl.right.handle = (uint64_t)(uintptr_t)c.hRight;
            pl.right.width = (uint32_t)c.width;
            pl.right.height = (uint32_t)c.height;
            pl.right.format = (uint32_t)c.format;
            pl.right.synchronized = c.syncRight != nullptr;
            pl.boundsLeft = validLayers[i].boundsLeft;
            pl.boundsRight = validLayers[i].boundsRight;
            m_pendingFrame.layers.push_back(pl);
        }
        // Publish busy before waking the worker: it may otherwise finish and
        // signal completion before Present resets the flag.
        {
            std::lock_guard<std::mutex> doneLock(m_encodeDoneMutex);
            m_encodeDone = false;
        }
        m_frameQueued = true;
    }
    m_encodeCv.notify_one();
    for (auto& pr : resolved) { pr.first->Release(); pr.second->Release(); }
    ReleaseSyncTexture();
}
// Post-present hook (no-op); the compositor calls it after Present returns.
// Opens and acquires the compositor keyed-mutex sync texture; caches the handle while it stays valid.
void HmdDriver::PostPresent()
{
}
// Opens and acquires the compositor keyed-mutex sync texture; caches the handle while it stays valid.
bool HmdDriver::AcquireSyncTexture(vr::SharedTextureHandle_t syncTexture)
{
    StallScope stall("AcquireSyncTexture");
    if (!syncTexture) return false;
    HANDLE hSync = (HANDLE)syncTexture;
    if (hSync == INVALID_HANDLE_VALUE) return false;
    if (m_cachedSyncHandle != (uint64_t)(uintptr_t)hSync || !m_pSyncMutex) {
        ReleaseSyncTexture();
        ID3D11Texture2D* pSyncTex = nullptr;
        HRESULT hr = m_pHostDevice->OpenSharedResource(hSync, __uuidof(ID3D11Texture2D), (void**)&pSyncTex);
        if (FAILED(hr)) {
            DriverLog("OpenSharedResource(sync) failed! HRESULT: 0x%x", hr);
            return false;
        }
        IDXGIKeyedMutex* pMutex = nullptr;
        hr = pSyncTex->QueryInterface(__uuidof(IDXGIKeyedMutex), (void**)&pMutex);
        if (FAILED(hr)) {
            DriverLog("Sync texture has no sync object! HRESULT: 0x%x", hr);
            pSyncTex->Release();
            return false;
        }
        m_cachedSyncHandle = (uint64_t)(uintptr_t)hSync;
        m_pSyncTexture = pSyncTex;
        m_pSyncMutex = pMutex;
    }
    HRESULT hr = m_pSyncMutex->AcquireSync(0, 10);
    if (hr != S_OK) {
        DriverLog("AcquireSync(0,10) failed! HRESULT: 0x%x (skipping frame)", hr);
        return false;
    }
    m_syncAcquired = true;
    return true;
}
// Releases the keyed-mutex acquired above; called on every Present exit path.
void HmdDriver::ReleaseSyncTexture()
{
    if (m_pSyncMutex && m_syncAcquired) {
        m_pSyncMutex->ReleaseSync(0);
        m_syncAcquired = false;
    }
}
// Creates or resizes private per-eye copies matching each submitted layer; lets the encoder hold textures past compositor reuse.
bool HmdDriver::EnsureLayerCopies(const std::vector<SubmitLayerInfo>& layers,
                                  const std::vector<std::pair<ID3D11Texture2D*, ID3D11Texture2D*>>& resolved)
{
    StallScope stall("EnsureLayerCopies");
    if (m_layerCopies.size() < layers.size()) {
        m_layerCopies.resize(layers.size());
    }
    for (size_t i = 0; i < layers.size() && i < resolved.size(); i++) {
        // Present already resolved + AddRef'd these textures under the map
        // lock; re-reading the map here would be a TOCTOU (the texture could
        // be erased + released between the two lookups).
        ID3D11Texture2D* texL = resolved[i].first;
        ID3D11Texture2D* texR = resolved[i].second;
        D3D11_TEXTURE2D_DESC dL = {}, dR = {};
        texL->GetDesc(&dL);
        texR->GetDesc(&dR);
        LayerCopy& c = m_layerCopies[i];
        bool needRecreate = (!c.pLeft || !c.pRight ||
                             c.width != (int)dL.Width || c.height != (int)dL.Height ||
                             c.format != dL.Format);
        if (!needRecreate) continue;
        // The old private copies die here: retire their KMT handle values so
        // the encoder's import cache cannot hit them after the kernel reuses
        // the values for a different texture (stale samples -> black frames).
        {
            uint64_t dead[2] = { (uint64_t)(uintptr_t)c.hLeft, (uint64_t)(uintptr_t)c.hRight };
            RetireEyeHandles(dead, 2);
        }
        if (c.pLeft) { c.pLeft->Release(); c.pLeft = nullptr; }
        if (c.pRight) { c.pRight->Release(); c.pRight = nullptr; }
        c.hLeft = nullptr; // GetSharedHandle returns a non-owning KMT handle.
        c.hRight = nullptr; // KMT handles are not closed with CloseHandle.
        if (c.leftSyncHeld && c.syncLeft) c.syncLeft->ReleaseSync(0);
        if (c.rightSyncHeld && c.syncRight) c.syncRight->ReleaseSync(0);
        if (c.syncLeft) { c.syncLeft->Release(); c.syncLeft = nullptr; }
        if (c.syncRight) { c.syncRight->Release(); c.syncRight = nullptr; }
        c.leftSyncHeld = c.rightSyncHeld = false;
        auto makeCopy = [&](ID3D11Texture2D* srcTex, D3D11_TEXTURE2D_DESC srcDesc,
                            ID3D11Texture2D** ppOut, HANDLE* phOut) -> bool {
            D3D11_TEXTURE2D_DESC desc = srcDesc;
            desc.MipLevels = 1;
            desc.ArraySize = 1;
            desc.SampleDesc.Count = 1;
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
            desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX;
            HRESULT hr = m_pHostDevice->CreateTexture2D(&desc, nullptr, ppOut);
            if (FAILED(hr)) {
                DriverLog("Failed to create private eye copy! HRESULT: 0x%x", hr);
                return false;
            }
            IDXGIResource* pRes = nullptr;
            HANDLE h = nullptr;
            if (SUCCEEDED((*ppOut)->QueryInterface(__uuidof(IDXGIResource), (void**)&pRes))) {
                pRes->GetSharedHandle(&h);
                pRes->Release();
            }
            if (!h) {
                DriverLog("Failed to get shared handle for private eye copy");
                (*ppOut)->Release(); *ppOut = nullptr;
                return false;
            }
            // A newly created keyed-mutex resource starts owned by the creator.
            // Release it so Present can acquire it for the D3D copy.
            IDXGIKeyedMutex* pMutex = nullptr;
            if (SUCCEEDED((*ppOut)->QueryInterface(__uuidof(IDXGIKeyedMutex), (void**)&pMutex))) {
                pMutex->ReleaseSync(0);
                pMutex->Release();
            }
            *phOut = h;
            return true;
        };
        if (!makeCopy(texL, dL, &c.pLeft, &c.hLeft)) return false;
        if (!makeCopy(texR, dR, &c.pRight, &c.hRight)) {
            if (c.pLeft) { c.pLeft->Release(); c.pLeft = nullptr; }
            c.hLeft = nullptr; // GetSharedHandle returns a non-owning KMT handle.
            return false;
        }
        if (c.pLeft) c.pLeft->QueryInterface(__uuidof(IDXGIKeyedMutex), (void**)&c.syncLeft);
        if (c.pRight) c.pRight->QueryInterface(__uuidof(IDXGIKeyedMutex), (void**)&c.syncRight);
        c.width = (int)dL.Width;
        c.height = (int)dL.Height;
        c.format = dL.Format;
    }
    return true;
}
// Blocks texture teardown/re-init paths until the encoding thread signals
// completion. Kept short because the compositor calls this on its own threads:
// a long wait here shows up as a stalled compositor render thread.
void HmdDriver::WaitEncoderIdle()
{
    std::unique_lock<std::mutex> lock(m_encodeDoneMutex);
    m_encodeDoneCv.wait_for(lock, std::chrono::milliseconds(250), [this] { return m_encodeDone; });
}
// RetireEyeHandles lives in HmdDriver.cpp so both the Windows and POSIX
// DirectMode builds link the same implementation.
// Frame-timing hook (timing output intentionally left empty); the compositor calls it per frame.
void HmdDriver::GetFrameTiming(DriverDirectMode_FrameTiming* pFrameTiming)
{
#ifdef DRIVER_DIAG
    static long long lastLog = 0;
    long long nowNs = std::chrono::steady_clock::now().time_since_epoch().count();
    if (nowNs - lastLog >= 1'000'000'000LL) {
        lastLog = nowNs;
        DriverLog("GetFrameTiming called");
    }
#endif
}