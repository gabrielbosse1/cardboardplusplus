#pragma once
// Partial animation depends only on scalar curls and fixed bind/fist tables.
// The camera skeleton supplies the device pose, not these finger joint poses.
#include "ControllerInput.h"
#include "OpenHandPose.h"
#include "openvr_driver.h"
#include <cmath>

namespace cbpp {
inline void MultiplyHandQuat(const float* a, const float* b, float* q) {
    q[0] = a[0]*b[0]-a[1]*b[1]-a[2]*b[2]-a[3]*b[3];
    q[1] = a[0]*b[1]+a[1]*b[0]+a[2]*b[3]-a[3]*b[2];
    q[2] = a[0]*b[2]-a[1]*b[3]+a[2]*b[0]+a[3]*b[1];
    q[3] = a[0]*b[3]+a[1]*b[2]-a[2]*b[1]+a[3]*b[0];
}
inline void RotateHandPoint(const float* q, const float* p, float* out) {
    float v[4] = {0, p[0], p[1], p[2]}, a[4], b[4];
    const float inv[4] = {q[0], -q[1], -q[2], -q[3]};
    MultiplyHandQuat(q, v, a);
    MultiplyHandQuat(a, inv, b);
    for (int j = 0; j < 3; ++j) out[j] = b[j+1];
}
inline void BuildPartialHandSkeleton(int hand, const ControllerInput& input, vr::VRBoneTransform_t* out) {
    const auto* open = hand == 0 ? kOpenHandLeft : kOpenHandRight;
    const auto* fist = hand == 0 ? kGripLimitLeft : kGripLimitRight;
    const int parent[31] = {-1,0,1,2,3,4,1,6,7,8,9,1,11,12,13,14,1,16,17,18,19,1,21,22,23,24,0,0,0,0,0};
    const int last_knuckle[5] = {4,9,14,19,24};
    float model_pos[31][3]{}, model_rot[31][4]{};
    for (int i = 0; i < 31; ++i) {
        int finger = i < 2 ? -1 : i <= 5 ? 0 : i <= 10 ? 1 : i <= 15 ? 2 : i <= 20 ? 3 : i <= 25 ? 4 : -1;
        const bool tip = i == 5 || i == 10 || i == 15 || i == 20 || i == 25;
        const float curl = finger < 0 || tip ? 0 : input.scalars[wire::FingerThumb + finger];
        float q[4], dot = 0;
        for (int j = 0; j < 4; ++j) dot += open[i].rot[j] * fist[i].rot[j];
        float length = 0;
        for (int j = 0; j < 4; ++j) {
            q[j] = (1-curl)*open[i].rot[j] + curl*(dot < 0 ? -1.f : 1.f)*fist[i].rot[j];
            length += q[j]*q[j];
        }
        length = std::sqrt(length);
        for (float& v : q) v /= length;
        for (int j = 0; j < 3; ++j) out[i].position.v[j] = open[i].pos[j];
        out[i].position.v[3] = 1;
        out[i].orientation = {q[0], q[1], q[2], q[3]};
        if (i >= 26) {
            const int k = last_knuckle[i-26];
            for (int j = 0; j < 3; ++j) out[i].position.v[j] = model_pos[k][j];
            out[i].orientation = {model_rot[k][0], model_rot[k][1], model_rot[k][2], model_rot[k][3]};
        } else if (parent[i] < 0) {
            model_rot[i][0] = 1;
        } else {
            const int p = parent[i];
            float offset[3];
            RotateHandPoint(model_rot[p], open[i].pos, offset);
            for (int j = 0; j < 3; ++j) model_pos[i][j] = model_pos[p][j] + offset[j];
            MultiplyHandQuat(model_rot[p], q, model_rot[i]);
        }
    }
}
} // namespace cbpp
