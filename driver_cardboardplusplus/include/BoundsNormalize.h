#pragma once

// A bounds rect with descending coordinates is still a valid full/sub frame:
// SteamVR Media Player submits (0,1)-(1,0) for the whole texture. Normalizing
// the min/max before deriving the source subrect keeps the layer from being
// treated as zero-height and skipped (which cleared the frame to black).
struct NormalizedBounds {
    float uMin, vMin, uMax, vMax;
};

inline NormalizedBounds NormalizeBounds(float uMin, float vMin, float uMax, float vMax) {
    if (uMax < uMin) { float t = uMin; uMin = uMax; uMax = t; }
    if (vMax < vMin) { float t = vMin; vMin = vMax; vMax = t; }
    return { uMin, vMin, uMax, vMax };
}
