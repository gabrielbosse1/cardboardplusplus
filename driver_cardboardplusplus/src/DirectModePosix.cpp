// Linux compositor path: SteamVR allocates the swap images through its IPC
// resource manager and renders into them; we import the same memory into our
// Vulkan device and sample it in the compose pass. Present publishes the
// submitted texture's fd so the composer reads the slot drawn that frame.
#include "HmdDriver.h"
#ifndef _WIN32
#include "LinuxDmabuf.h"
#endif
#include "DriverLog.h"
#include "DebugLog.h"
#include <vulkan/vulkan.h>
#include <algorithm>
#include <chrono>
#include <fcntl.h>
#include <mutex>
#include <unistd.h>
#include <vector>
using namespace vr;

namespace {
constexpr uint32_t kSwapImages = 3;
constexpr uint64_t kSemaphoreTimeoutNs = 1000000000ull; // 1s
}  // namespace

#ifndef _WIN32
// Lets SteamVR allocate each swap image through its IPC resource manager, then
// imports that allocation into our Vulkan device. The handle published back to
// the compositor is the IPC handle, not a raw fd. OPAQUE_FD import matches how
// SteamVR created the image: same format, MUTABLE_FORMAT, no modifier list.
static bool CreateSharedEye(VulkanContext* ctx, uint32_t width, uint32_t height,
                            VkFormat format, VkImage* outImage, VkDeviceMemory* outMem,
                            int* outFd, vr::SharedTextureHandle_t* outHandle)
{
    vr::IVRIPCResourceManagerClient* ipc = vr::IPCResourceManager();
    if (!ipc) {
        DriverLog("DirectMode: IPC resource manager unavailable");
        return false;
    }
    VkImageUsageFlags usage = VK_IMAGE_USAGE_TRANSFER_SRC_BIT |
                              VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT;
    uint32_t creationFlags = (uint32_t)VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT;
    if (!ipc->NewSharedVulkanImage((uint32_t)format, width, height, true, false, false,
                                   1, 1, creationFlags, usage, outHandle) || !*outHandle) {
        DriverLog("DirectMode: NewSharedVulkanImage failed for %ux%u fmt=%u",
                  width, height, (uint32_t)format);
        return false;
    }
    uint64_t ipcHandle = 0;
    int fd = -1;
    if (!ipc->RefResource(*outHandle, &ipcHandle) ||
        !ipc->ReceiveSharedFd(ipcHandle, &fd) || fd < 0) {
        DriverLog("DirectMode: could not get fd for shared eye");
        ipc->UnrefResource(*outHandle);
        *outHandle = 0;
        return false;
    }
    auto createImage = (PFN_vkCreateImage)ctx->GetDeviceProc("vkCreateImage");
    auto getReq = (PFN_vkGetImageMemoryRequirements)ctx->GetDeviceProc("vkGetImageMemoryRequirements");
    auto allocMem = (PFN_vkAllocateMemory)ctx->GetDeviceProc("vkAllocateMemory");
    auto bindImage = (PFN_vkBindImageMemory)ctx->GetDeviceProc("vkBindImageMemory");
    auto getMemProps = (PFN_vkGetPhysicalDeviceMemoryProperties)
        ctx->GetInstanceProc("vkGetPhysicalDeviceMemoryProperties");
    if (!createImage || !getReq || !allocMem || !bindImage || !getMemProps) {
        ::close(fd);
        return false;
    }
    VkImageCreateInfo ici = {};
    ici.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
    ici.imageType = VK_IMAGE_TYPE_2D;
    ici.flags = VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT;
    ici.format = format;
    ici.extent = { width, height, 1 };
    ici.mipLevels = 1;
    ici.arrayLayers = 1;
    ici.samples = VK_SAMPLE_COUNT_1_BIT;
    ici.tiling = VK_IMAGE_TILING_OPTIMAL;
    ici.usage = usage;
    ici.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ici.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    VkExternalMemoryImageCreateInfo ext = {};
    ext.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO;
    ext.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
    ici.pNext = &ext;
    VkImage img = VK_NULL_HANDLE;
    if (createImage(ctx->Device(), &ici, nullptr, &img) != VK_SUCCESS) {
        DriverLog("DirectMode: vkCreateImage(shared eye) failed");
        ::close(fd);
        return false;
    }
    VkMemoryRequirements req = {};
    getReq(ctx->Device(), img, &req);
    VkPhysicalDeviceMemoryProperties memProps = {};
    getMemProps(ctx->Physical(), &memProps);
    uint32_t type = UINT32_MAX;
    for (uint32_t t = 0; t < memProps.memoryTypeCount; t++) {
        if ((req.memoryTypeBits & (1u << t)) &&
            (memProps.memoryTypes[t].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)) {
            type = t; break;
        }
    }
    if (type == UINT32_MAX) {
        for (uint32_t t = 0; t < memProps.memoryTypeCount; t++) {
            if (req.memoryTypeBits & (1u << t)) { type = t; break; }
        }
    }
    if (type == UINT32_MAX) { ::close(fd); return false; }
    VkImportMemoryFdInfoKHR import = {};
    import.sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR;
    import.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
    import.fd = ::dup(fd); // Vulkan consumes its copy; keep ours for the composer
    VkMemoryDedicatedAllocateInfo dedicated = {};
    dedicated.sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO;
    dedicated.image = img;
    dedicated.pNext = &import;
    VkMemoryAllocateInfo ai = {};
    ai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    ai.allocationSize = req.size;
    ai.memoryTypeIndex = type;
    ai.pNext = &dedicated;
    VkDeviceMemory mem = VK_NULL_HANDLE;
    if (allocMem(ctx->Device(), &ai, nullptr, &mem) != VK_SUCCESS ||
        bindImage(ctx->Device(), img, mem, 0) != VK_SUCCESS) {
        DriverLog("DirectMode: shared eye import failed");
        ::close(fd);
        return false;
    }
    *outImage = img; *outMem = mem; *outFd = fd;
    return true;
}
#endif

// Called by the compositor for each application: creates one triple-buffered set
// of IPC shared images and publishes their shared texture handles.
void HmdDriver::CreateSwapTextureSet(uint32_t unPid, const SwapTextureSetDesc_t* pDesc,
                                     SwapTextureSet_t* pOutSwapTextureSet)
{
    if (!pDesc || !pOutSwapTextureSet || !m_vulkan.IsReady()) return;
    uint32_t width = pDesc->nWidth ? pDesc->nWidth : (uint32_t)m_encoderW;
    uint32_t height = pDesc->nHeight ? pDesc->nHeight : (uint32_t)m_encoderH;
    VkFormat format = (VkFormat)pDesc->nFormat;
    if (format == (VkFormat)0) format = VK_FORMAT_B8G8R8A8_UNORM;
    if (format != VK_FORMAT_B8G8R8A8_UNORM && format != VK_FORMAT_B8G8R8A8_SRGB &&
        format != VK_FORMAT_R8G8B8A8_UNORM && format != VK_FORMAT_R8G8B8A8_SRGB) {
        DriverLog("DirectMode: unsupported swap-chain format %u; using B8G8R8A8_UNORM", (uint32_t)format);
        format = VK_FORMAT_B8G8R8A8_UNORM;
    }
    auto set = std::make_shared<SwapTextureSet>();
    set->width = width;
    set->height = height;
    set->format = (uint32_t)format;
    for (uint32_t i = 0; i < kSwapImages; i++) {
        VkImage img = VK_NULL_HANDLE;
        VkDeviceMemory mem = VK_NULL_HANDLE;
        int fd = -1;
        vr::SharedTextureHandle_t shared = 0;
        bool ok = false;
        ok = CreateSharedEye(&m_vulkan, width, height, format, &img, &mem, &fd, &shared);
        if (!ok) {
            auto destroyImage = (PFN_vkDestroyImage)m_vulkan.GetDeviceProc("vkDestroyImage");
            auto freeMem = (PFN_vkFreeMemory)m_vulkan.GetDeviceProc("vkFreeMemory");
            for (uint32_t j = 0; j < i; j++) {
                if (destroyImage) destroyImage(m_vulkan.Device(), set->images[j], nullptr);
                if (freeMem) freeMem(m_vulkan.Device(), set->memory[j], nullptr);
                if (set->fds[j] >= 0) ::close(set->fds[j]);
            }
            DriverLog("DirectMode: swap set creation failed, frame dropped");
            return;
        }
        set->images[i] = img;
        set->memory[i] = mem;
        set->fds[i] = fd;
        set->ipcHandles[i] = shared;
        pOutSwapTextureSet->rSharedTextureHandles[i] = shared;
    }
    pOutSwapTextureSet->unTextureFlags = 0;
    {
        // SteamVR tears sets down on a different thread than Present runs on;
        // the maps must be mutated under the shared map lock (parity with the
        // Windows path, which had this lock and the POSIX path did not).
        std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
        m_swapTextureSets[unPid].push_back(set);
        m_orderedSets.push_back(set);
        for (uint32_t i = 0; i < kSwapImages; i++)
            m_setByHandle[pOutSwapTextureSet->rSharedTextureHandles[i]] = set;
    }
    DriverLog("DirectMode: swap set %ux%u fmt=%u for pid=%u (%u shared images)", width, height,
              (uint32_t)format, unPid, kSwapImages);
}

void HmdDriver::DestroySwapTextureSet(vr::SharedTextureHandle_t sharedTextureHandle)
{
    // Let the encode thread finish importing these fds before we close them:
    // closing an fd the composer is mid-import on yields EBADF frame drops,
    // and the retired-fd queue keeps the eye cache from going stale when the
    // kernel recycles the fd number (parity with Windows, which idles the
    // encoder and retires handles here).
    WaitEncoderIdle();
    std::shared_ptr<SwapTextureSet> set;
    uint64_t retired[kSwapImages] = {};
    {
        std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
        auto it = m_setByHandle.find(sharedTextureHandle);
        if (it == m_setByHandle.end()) return;
        set = it->second;
        // Drop the set from every index it can still be resolved through:
        // m_setByHandle, the owning pid's list, AND m_orderedSets (the
        // 1-based fallback index). Leaving stale entries behind let Present
        // resolve a destroyed set and read closed fds.
        for (uint32_t i = 0; i < kSwapImages; i++) {
            m_setByHandle.erase(set->ipcHandles[i]);
            retired[i] = (uint64_t)set->ipcHandles[i];
        }
        m_setByHandle.erase(sharedTextureHandle);
        for (auto& pair : m_swapTextureSets) {
            for (auto sit = pair.second.begin(); sit != pair.second.end(); ++sit) {
                if (*sit == set) { pair.second.erase(sit); break; }
            }
        }
        m_orderedSets.erase(std::remove(m_orderedSets.begin(), m_orderedSets.end(), set),
                            m_orderedSets.end());
    }
    if (vr::IVRIPCResourceManagerClient* ipc = vr::IPCResourceManager()) {
        for (uint32_t i = 0; i < kSwapImages; i++) {
            if (set->ipcHandles[i]) ipc->UnrefResource(set->ipcHandles[i]);
        }
    }
    // Retire before close: the eye cache is keyed by fd value, and the value
    // becomes reusable the instant it is closed.
    RetireEyeHandles(retired, kSwapImages);
    auto destroyImage = (PFN_vkDestroyImage)m_vulkan.GetDeviceProc("vkDestroyImage");
    auto freeMem = (PFN_vkFreeMemory)m_vulkan.GetDeviceProc("vkFreeMemory");
    for (uint32_t i = 0; i < kSwapImages; i++) {
        if (set->images[i] && destroyImage) destroyImage(m_vulkan.Device(), set->images[i], nullptr);
        if (set->memory[i] && freeMem) freeMem(m_vulkan.Device(), set->memory[i], nullptr);
        if (set->fds[i] >= 0) ::close(set->fds[i]);
        set->images[i] = VK_NULL_HANDLE;
        set->memory[i] = VK_NULL_HANDLE;
        set->fds[i] = -1;
    }
}

void HmdDriver::DestroyAllSwapTextureSets(uint32_t unPid)
{
    // Same teardown choreography as Windows: idle the encoder, drop any
    // queued frame, then unhook this pid's sets under the map lock and
    // destroy them outside it.
    WaitEncoderIdle();
    {
        std::lock_guard<std::mutex> lock(m_encodeMutex);
        m_frameQueued = false;
        m_pendingFrame = { 0, false };
    }
    std::vector<std::shared_ptr<SwapTextureSet>> dying;
    std::vector<uint64_t> retired;
    {
        std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
        auto it = m_swapTextureSets.find(unPid);
        if (it != m_swapTextureSets.end()) {
            for (auto& set : it->second) {
                for (uint32_t i = 0; i < kSwapImages; i++) {
                    m_setByHandle.erase(set->ipcHandles[i]);
                    retired.push_back((uint64_t)set->ipcHandles[i]);
                }
                // Only THIS pid's entries leave m_orderedSets. The old code
                // called m_orderedSets.clear(), which shifted the 1-based
                // handles other live pids had published and made Present
                // resolve their frames to the wrong set.
                m_orderedSets.erase(std::remove(m_orderedSets.begin(), m_orderedSets.end(), set),
                                    m_orderedSets.end());
                dying.push_back(set);
            }
            m_swapTextureSets.erase(it);
        }
    }
    if (!retired.empty()) RetireEyeHandles(retired.data(), retired.size());
    if (vr::IVRIPCResourceManagerClient* ipc = vr::IPCResourceManager()) {
        for (auto& set : dying) {
            for (uint32_t i = 0; i < kSwapImages; i++) {
                if (set->ipcHandles[i]) ipc->UnrefResource(set->ipcHandles[i]);
            }
        }
    }
    auto destroyImage = (PFN_vkDestroyImage)m_vulkan.GetDeviceProc("vkDestroyImage");
    auto freeMem = (PFN_vkFreeMemory)m_vulkan.GetDeviceProc("vkFreeMemory");
    for (auto& set : dying) {
        for (uint32_t i = 0; i < kSwapImages; i++) {
            if (set->images[i] && destroyImage) destroyImage(m_vulkan.Device(), set->images[i], nullptr);
            if (set->memory[i] && freeMem) freeMem(m_vulkan.Device(), set->memory[i], nullptr);
            if (set->fds[i] >= 0) ::close(set->fds[i]);
            set->images[i] = VK_NULL_HANDLE;
            set->memory[i] = VK_NULL_HANDLE;
            set->fds[i] = -1;
        }
    }
}

std::shared_ptr<SwapTextureSet> HmdDriver::ResolveSwapSet(vr::SharedTextureHandle_t handle)
{
    std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
    auto it = m_setByHandle.find(handle);
    if (it != m_setByHandle.end()) return it->second;
    if (handle >= 1 && handle <= m_orderedSets.size()) return m_orderedSets[handle - 1];
    return {};
}

// Finds which of the three swap slots a submitted texture handle belongs to.
// The compositor rotates slots on its own; the index reported by
// GetNextSwapTextureSetIndex is only a hint for the next frame.
static int SwapIndexForHandle(const SwapTextureSet& set, vr::SharedTextureHandle_t handle)
{
    for (uint32_t i = 0; i < kSwapImages; i++) {
        if (set.ipcHandles[i] == handle) return (int)i;
    }
    return -1;
}

void HmdDriver::GetNextSwapTextureSetIndex(vr::SharedTextureHandle_t sharedTextureHandles[2],
                                           uint32_t (*pIndices)[2])
{
    pIndices[0][0] = 0;
    pIndices[1][0] = 0;
    // Each eye has its own triple-buffered set. Advance them independently so
    // the compositor renders each eye into the slot Present will actually read.
    for (int eye = 0; eye < 2; eye++) {
        auto set = ResolveSwapSet(sharedTextureHandles[eye]);
        if (!set) {
            // A zero handle means the compositor did not supply an eye here.
            // Only unexpected handles are worth logging, and only occasionally:
            // every log line crosses SteamVR's IPC pipe.
            if (sharedTextureHandles[eye]) {
                static unsigned unknownLogs = 0;
                if (++unknownLogs <= 5 || unknownLogs % 300 == 0) {
                    DriverLog("GetNextSwapTextureSetIndex: unknown handle %llu (eye %d, total=%u)",
                              (unsigned long long)sharedTextureHandles[eye], eye, unknownLogs);
                }
            }
            continue;
        }
        set->nextIndex = (set->nextIndex + 1) % kSwapImages;
        pIndices[eye][0] = set->nextIndex;
    }
}

// Queues one compositor layer per eye; Present consumes the list and hands the
// dma-buf fds to the Vulkan composer without any intermediate copy.
void HmdDriver::SubmitLayer(const SubmitLayerPerEye_t (&perEye)[2])
{
    std::lock_guard<std::mutex> lock(m_submitLayersMutex);
    m_submitLayers.clear();
    SubmitLayerInfo info;
    info.hTextureLeft = perEye[0].hTexture;
    info.hTextureRight = perEye[1].hTexture;
    info.boundsLeft = perEye[0].bounds;
    info.boundsRight = perEye[1].bounds;
    m_submitLayers.push_back(info);
    m_hasSubmit.store(true, std::memory_order_release);
    static bool loggedFirstSubmit = false;
    if (!loggedFirstSubmit) {
        loggedFirstSubmit = true;
        DriverLog("SubmitLayer: first layer queued");
    }
}

// Composites the queued layers into the encoder frame. The compositor's own sync
// primitive arrives as an external semaphore fd; waiting on it here is what keeps
// the imported images from being read mid-render.
void HmdDriver::Present(vr::SharedTextureHandle_t syncTexture)
{
    // Same gate as the Windows path: while streaming is paused/disabled the
    // compositor still calls Present; composing here would encode frames the
    // phone is not receiving and burn a full compose+encode per vsync.
    if (!m_streamEnabled.load(std::memory_order_relaxed)) {
        return;
    }
    m_presentCount++;
    static uint32_t presentLogs = 0;
    if (++presentLogs == 1 || presentLogs % 300 == 1) {
        DriverLog("Present: call=%u sync=%llu", presentLogs, (unsigned long long)syncTexture);
    }
    if (!m_vulkan.IsReady() || !m_encoderInitialized || !m_pVideoEncoder) {
        m_hasSubmit.store(false, std::memory_order_release);
        return;
    }
    // Some SteamVR builds hand Present a null sync handle in direct mode.
    // That means there is nothing extra to wait on, not that the frame is bad.
    const bool hasSync = syncTexture != 0;
    if (hasSync && !AcquireSyncTexture(syncTexture)) {
        m_hasSubmit.store(false, std::memory_order_release);
        return;
    }
    std::vector<SubmitLayerInfo> layers;
    {
        std::lock_guard<std::mutex> lock(m_submitLayersMutex);
        if (!m_hasSubmit.load(std::memory_order_acquire)) {
            if (hasSync) ReleaseSyncTexture();
            return;
        }
        layers = m_submitLayers;
        m_hasSubmit.store(false, std::memory_order_release);
    }
    {
        std::lock_guard<std::mutex> lock(m_encodeMutex);
        m_pendingFrame = { m_encoderPts++, true };
        m_pendingFrame.layers.clear();
        // Resolve + copy fd values under the map lock: this is the POSIX
        // equivalent of the Windows path's AddRef-under-lock. A concurrent
        // DestroySwapTextureSet/DestroyAll closes the fds; reading them
        // unlocked could hand the composer an already-closed (or recycled)
        // fd number. The map lock also serializes against the resolve in
        // GetNextSwapTextureSetIndex.
        std::lock_guard<std::mutex> mapLock(m_textureMapMutex);
        for (const auto& l : layers) {
            auto resolve = [&](vr::SharedTextureHandle_t h) -> std::shared_ptr<SwapTextureSet> {
                auto it = m_setByHandle.find(h);
                if (it != m_setByHandle.end()) return it->second;
                if (h >= 1 && h <= m_orderedSets.size()) return m_orderedSets[h - 1];
                return {};
            };
            auto set = resolve(l.hTextureLeft);
            auto setRight = resolve(l.hTextureRight);
            if (!set || !setRight) {
                DriverLog("Present: unknown swap handle (left=%llu right=%llu)",
                          (unsigned long long)l.hTextureLeft, (unsigned long long)l.hTextureRight);
                continue;
            }
            // Read the slot the compositor actually rendered into this frame.
            // The next-index hint is for the compositor's next write, not ours.
            int idxLeft = SwapIndexForHandle(*set, l.hTextureLeft);
            int idxRight = SwapIndexForHandle(*setRight, l.hTextureRight);
            if (idxLeft < 0 || idxRight < 0) {
                static unsigned slotMisses = 0;
                if (++slotMisses <= 5 || slotMisses % 300 == 0) {
                    DriverLog("Present: swap slot not found (left=%llu/%d right=%llu/%d, drop=%u)",
                              (unsigned long long)l.hTextureLeft, idxLeft,
                              (unsigned long long)l.hTextureRight, idxRight, slotMisses);
                }
                continue;
            }
            // A closed-out slot (teardown racing this Present) must drop the
            // layer, not hand -1 to the composer as an "fd".
            if (set->fds[idxLeft] < 0 || setRight->fds[idxRight] < 0) {
                static unsigned closedFds = 0;
                if (++closedFds <= 5 || closedFds % 300 == 0) {
                    DriverLog("Present: swap slot already destroyed (drop=%u)", closedFds);
                }
                continue;
            }
            PendingFrame::PendingLayer pl;
            pl.left.handle = (uint64_t)(uintptr_t)set->fds[idxLeft];
            pl.left.width = set->width;
            pl.left.height = set->height;
            pl.left.format = set->format;
            pl.right.handle = (uint64_t)(uintptr_t)setRight->fds[idxRight];
            pl.right.width = setRight->width;
            pl.right.height = setRight->height;
            pl.right.format = setRight->format;
            static bool loggedBounds = false;
            if (!loggedBounds) {
                loggedBounds = true;
                DriverLog("Present layer: L=%llu R=%llu bounds L=(%.3f,%.3f)-(%.3f,%.3f) R=(%.3f,%.3f)-(%.3f,%.3f)",
                          (unsigned long long)l.hTextureLeft, (unsigned long long)l.hTextureRight,
                          l.boundsLeft.uMin, l.boundsLeft.vMin, l.boundsLeft.uMax, l.boundsLeft.vMax,
                          l.boundsRight.uMin, l.boundsRight.vMin, l.boundsRight.uMax, l.boundsRight.vMax);
            }
            pl.boundsLeft = l.boundsLeft;
            pl.boundsRight = l.boundsRight;
            m_pendingFrame.layers.push_back(pl);
        }
        m_frameQueued = true;
    }
    m_encodeCv.notify_one();
    {
        std::lock_guard<std::mutex> lock(m_encodeDoneMutex);
        m_encodeDone = false;
    }
    if (hasSync) ReleaseSyncTexture();
}

void HmdDriver::PostPresent()
{
    // Frame timing is reported from the compositor, not from here.
}

// Imports the compositor's sync handle as an external semaphore and waits on it.
// Reuses the imported semaphore while the handle stays the same, because importing
// per frame would leak one semaphore per frame.
bool HmdDriver::AcquireSyncTexture(vr::SharedTextureHandle_t syncTexture)
{
    if (!m_vulkan.IsReady() || !syncTexture) return false;
    if (m_cachedSyncHandle != (uint64_t)syncTexture || !m_syncSemaphore) {
        if (m_syncSemaphore) {
            auto destroy = (PFN_vkDestroySemaphore)m_vulkan.GetDeviceProc("vkDestroySemaphore");
            if (destroy) destroy(m_vulkan.Device(), m_syncSemaphore, nullptr);
            m_syncSemaphore = VK_NULL_HANDLE;
        }
        auto importFd = (PFN_vkImportSemaphoreFdKHR)m_vulkan.GetDeviceProc("vkImportSemaphoreFdKHR");
        if (!importFd) {
            DriverLog("AcquireSyncTexture: vkImportSemaphoreFdKHR missing (is VK_KHR_external_semaphore_fd enabled?)");
            return false;
        }
        int syncFd = (int)syncTexture;
        if (syncFd < 0 || ::fcntl(syncFd, F_GETFD) < 0) {
            static unsigned s_badHandles = 0;
            if (++s_badHandles <= 3 || s_badHandles % 300 == 0) {
                DriverLog("AcquireSyncTexture: sync handle is not a usable fd (%llu, drop=%u)",
                          (unsigned long long)syncTexture, s_badHandles);
            }
            return false;
        }
        // Vulkan consumes the fd on a successful import. Import a duplicate so
        // an unexpected handle cannot close a descriptor owned by vrserver.
        int semaphoreFd = ::dup(syncFd);
        if (semaphoreFd < 0) return false;
        VkSemaphoreCreateInfo sci = {};
        sci.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO;
        VkImportSemaphoreFdInfoKHR import = {};
        import.sType = VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_FD_INFO_KHR;
        import.handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT_KHR;
        import.fd = semaphoreFd;
        sci.pNext = &import;
        VkSemaphore sem = VK_NULL_HANDLE;
        VkResult res = ((PFN_vkCreateSemaphore)m_vulkan.GetDeviceProc("vkCreateSemaphore"))(
            m_vulkan.Device(), &sci, nullptr, &sem);
        if (res != VK_SUCCESS) {
            ::close(semaphoreFd);
            DriverLog("AcquireSyncTexture: sync semaphore import failed (%d)", res);
            return false;
        }
        m_syncSemaphore = sem;
        m_cachedSyncHandle = (uint64_t)syncTexture;
    }
    auto wait = (PFN_vkWaitSemaphores)m_vulkan.GetDeviceProc("vkWaitSemaphores");
    if (!wait) return false;
    // The vendored Vulkan headers expose core 1.1 vkWaitSemaphores only (no
    // vkGetSemaphoreStatusKHR), so skip the already-signaled early-out and let
    // the bounded wait below resolve the compositor sync.
    VkSemaphoreWaitInfo wi = {};
    wi.sType = VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO;
    wi.semaphoreCount = 1;
    wi.pSemaphores = &m_syncSemaphore;
    wi.pValues = nullptr;
    VkResult res = wait(m_vulkan.Device(), &wi, kSemaphoreTimeoutNs);
    if (res != VK_SUCCESS) {
        static unsigned s_timeouts = 0;
        if (++s_timeouts <= 3 || s_timeouts % 300 == 0)
            DriverLog("AcquireSyncTexture: semaphore wait returned %d (drop=%u)", res, s_timeouts);
        return false;
    }
    m_syncAcquired = true;
    return true;
}

// The semaphore is consumed by the wait in AcquireSyncTexture; the compositor owns
// the fence, so there is nothing to signal back here.
void HmdDriver::ReleaseSyncTexture()
{
    m_syncAcquired = false;
}

// Blocks until the encode thread drained the previous frame, keeping the swap chain
// from recycling a texture the encoder is still importing.
void HmdDriver::WaitEncoderIdle()
{
    // Bounded so a stalled encode thread cannot hold the compositor during teardown.
    std::unique_lock<std::mutex> lock(m_encodeDoneMutex);
    m_encodeDoneCv.wait_for(lock, std::chrono::milliseconds(250), [this] { return m_encodeDone; });
}

void HmdDriver::GetFrameTiming(DriverDirectMode_FrameTiming* pFrameTiming)
{
    if (!pFrameTiming) return;
    // The vendored OpenVR header exposes the version-007 struct, which carries
    // present/drop counters only (no timing fields). Fill the size and counters.
    pFrameTiming->m_nSize = (uint32_t)sizeof(DriverDirectMode_FrameTiming);
    pFrameTiming->m_nNumFramePresents = (uint32_t)m_presentCount;
    pFrameTiming->m_nNumDroppedFrames = 0;
    pFrameTiming->m_nNumMisPresented = 0;
    pFrameTiming->m_nReprojectionFlags = 0;
}