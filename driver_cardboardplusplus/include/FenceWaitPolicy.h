#pragma once
#include <cstdint>

// VkResult values used by the compose fence-wait policy. Kept as plain ints so
// the policy can be unit-tested without the Vulkan headers.
static constexpr int kFenceResultTimeout = 1;       // VK_TIMEOUT
static constexpr int kFenceResultDeviceLost = -4;   // VK_ERROR_DEVICE_LOST
static constexpr uint32_t kMaxTransientFenceTimeouts = 4;

// A compose fence that misses its bounded wait is usually a GPU stall while a
// VR app changes scene, not a dead pipeline. Drop that one frame and keep
// composing. Device loss or a sustained run of timeouts still ends the stream.
inline bool FenceWaitDisablesCompose(int result, uint32_t consecutiveFailures,
                                     uint32_t maxTransientTimeouts) {
    if (result == kFenceResultDeviceLost) return true;
    if (result == kFenceResultTimeout && consecutiveFailures <= maxTransientTimeouts) return false;
    return true;
}
