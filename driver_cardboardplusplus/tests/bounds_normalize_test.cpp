// Pure tests for texture-bounds normalization. SteamVR Media Player submits
// (0,1)-(1,0) for a full frame; without normalization the composer sees a
// negative-height subrect, skips the layer and clears the frame to black.
// Build: g++ -std=c++17 -I driver_cardboardplusplus/include -o bounds_tests
//        driver_cardboardplusplus/tests/bounds_normalize_test.cpp
#include "BoundsNormalize.h"

#include <cstdio>
#include <cmath>

static int g_failures = 0;

static void Check(bool ok, const char* what) {
    printf("%s %s\n", ok ? "== PASS" : "== FAIL", what);
    if (!ok) g_failures++;
}

static bool Same(NormalizedBounds b, float u0, float v0, float u1, float v1) {
    return std::fabs(b.uMin - u0) < 1e-6f && std::fabs(b.vMin - v0) < 1e-6f &&
           std::fabs(b.uMax - u1) < 1e-6f && std::fabs(b.vMax - v1) < 1e-6f;
}

int main() {
    printf("=== Bounds normalization tests ===\n");
    Check(Same(NormalizeBounds(0.f, 1.f, 1.f, 0.f), 0.f, 0.f, 1.f, 1.f),
          "inverted V full frame becomes a valid full frame");
    Check(Same(NormalizeBounds(0.f, 0.f, 1.f, 1.f), 0.f, 0.f, 1.f, 1.f),
          "normal full frame is unchanged");
    Check(Same(NormalizeBounds(0.25f, 0.75f, 0.75f, 0.25f), 0.25f, 0.25f, 0.75f, 0.75f),
          "inverted subrect keeps its extent");
    Check(Same(NormalizeBounds(1.f, 0.f, 0.f, 1.f), 0.f, 0.f, 1.f, 1.f),
          "inverted U full frame becomes a valid full frame");
    Check(Same(NormalizeBounds(0.f, 0.f, 0.f, 0.f), 0.f, 0.f, 0.f, 0.f),
          "zero rect stays degenerate (C18 skip policy unchanged)");
    printf("=== Bounds normalization tests: %s (%d failures) ===\n",
           g_failures ? "FAIL" : "PASS", g_failures);
    return g_failures ? 1 : 0;
}
