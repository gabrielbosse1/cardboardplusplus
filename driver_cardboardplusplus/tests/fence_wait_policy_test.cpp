// Pure tests for the compose fence-wait policy. A single VK_TIMEOUT during an
// app transition used to call Fail() and leave the Vulkan pipeline disabled for
// the rest of the session (black/frozen phone view + reprojection), so these
// assertions pin the boundary between a dropped frame and a dead pipeline.
// Build: g++ -std=c++17 -I driver_cardboardplusplus/include -o fence_wait_policy_tests
//        driver_cardboardplusplus/tests/fence_wait_policy_test.cpp
#include "FenceWaitPolicy.h"

#include <cstdio>

static int g_failures = 0;

static void Check(bool ok, const char* what) {
    printf("%s %s\n", ok ? "== PASS" : "== FAIL", what);
    if (!ok) g_failures++;
}

int main() {
    printf("=== Fence wait policy tests ===\n");
    for (uint32_t n = 1; n <= kMaxTransientFenceTimeouts; n++) {
        Check(!FenceWaitDisablesCompose(kFenceResultTimeout, n, kMaxTransientFenceTimeouts),
              "one transient timeout drops its frame and keeps composing");
    }
    Check(FenceWaitDisablesCompose(kFenceResultTimeout,
                                   kMaxTransientFenceTimeouts + 1,
                                   kMaxTransientFenceTimeouts),
          "sustained timeouts disable the pipeline");
    Check(FenceWaitDisablesCompose(kFenceResultDeviceLost, 1, kMaxTransientFenceTimeouts),
          "device loss disables the pipeline immediately");
    Check(FenceWaitDisablesCompose(0, 1, kMaxTransientFenceTimeouts),
          "unexpected result disables the pipeline");
    Check(FenceWaitDisablesCompose(kFenceResultTimeout, 1, 0),
          "zero transient budget disables on the first timeout");
    printf("=== Fence wait policy tests: %s (%d failures) ===\n",
           g_failures ? "FAIL" : "PASS", g_failures);
    return g_failures ? 1 : 0;
}
