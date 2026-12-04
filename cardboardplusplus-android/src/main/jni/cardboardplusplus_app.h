/*
 * Copyright 2019 Google LLC
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

#ifndef CARDBOARD_PLUS_PLUS_ANDROID_SRC_MAIN_JNI_CARDBOARD_PLUS_PLUS_APP_H_
#define CARDBOARD_PLUS_PLUS_ANDROID_SRC_MAIN_JNI_CARDBOARD_PLUS_PLUS_APP_H_

#include <android/asset_manager.h>
#include <jni.h>

#include <array>
#include <atomic>
#include <cstdint>
#include <memory>
#include <mutex>
#include <string>
#include <thread>

#include <GLES2/gl2.h>
#include "VideoReceiver.h"
#include "cardboard.h"
#include "util.h"

namespace ndk_cardboardplusplus {

class CardboardPlusPlusApp {
 public:
  struct NativeRenderDiagnostics {
    uint64_t gl_context_generation = 0;
    uint64_t mode_switch_count = 0;
    uint64_t video_frames_rendered = 0;
    uint64_t camera_frames_rendered = 0;
    uint64_t gl_error_count = 0;
    uint32_t video_texture_id = 0;
    uint32_t camera_texture_id = 0;
    bool passthrough_enabled = false;
    bool video_active = false;
    bool video_frame_ready = false;
    bool camera_frame_ready = false;
    bool textures_isolated = false;
  };

  CardboardPlusPlusApp(JavaVM* vm, jobject obj, jobject asset_mgr_obj);
  ~CardboardPlusPlusApp();

  void OnSurfaceCreated(JNIEnv* env);
  void SetScreenParams(int width, int height);
  void OnDrawFrame();
  void OnTriggerEvent();
  void OnPause();
  void OnResume();
  void SwitchViewer();

  void OnCameraTextureInitialized(int texture_id, int width, int height);
  int CreateCameraTexture();
  void ResetCameraTexture();

  int CreateVideoTexture();
  void SetVideoDecoder(JNIEnv* env, jobject decoder);
  void OnVideoActive();
  void SetVideoVMax(float v_max);

  void SetPassthroughEnabled(bool enabled);
  bool IsPassthroughEnabled() const;

  void MarkCameraFrameReady(bool ready);
  void MarkVideoFrameReady(bool ready);

  void SetCameraTransformMatrix(const float matrix[16]);
  void SetVideoTransformMatrix(const float matrix[16]);

  void StartVideoReceiver(int port);
  void StopVideoReceiver();
  void RequestVideoKeyframe();

  float GetIpdMeters() const;
  int GetVideoFps();
  float GetVideoBandwidthMbps();
  std::string GetVideoSenderIp() const;

  VideoReceiver::StatsSnapshot GetVideoStatsSnapshot() const;
  NativeRenderDiagnostics GetRenderDiagnostics() const;

 private:
  static constexpr float kZNear = 0.1f;
  static constexpr float kZFar = 100.0f;

  bool UpdateDeviceParams();
  void GlSetup();
  void GlTeardown();
  void ResetContextBoundHandles();
  Matrix4x4 GetPose();

  void DrawSteamVrQuad(float u_min, float u_max);
  void DrawPassthroughQuad();
  void DrawEyeQuad(GLuint texture_id);
  void DecodeLoop();

  jobject java_asset_mgr_;
  AAssetManager* asset_mgr_;
  JavaVM* java_vm_;

  CardboardHeadTracker* head_tracker_;
  CardboardLensDistortion* lens_distortion_;
  CardboardDistortionRenderer* distortion_renderer_;

  CardboardEyeTextureDescription left_eye_texture_description_;
  CardboardEyeTextureDescription right_eye_texture_description_;

  bool screen_params_changed_;
  bool device_params_changed_;
  bool gl_resources_dirty_;
  int screen_width_;
  int screen_height_;
  float saved_ipd_meters_ = 0.0f;

  Matrix4x4 head_view_;
  float projection_matrices_[2][16];
  float eye_matrices_[2][16];

  GLuint depthRenderBuffer_;
  GLuint framebuffer_;
  GLuint texture_;
  GLuint left_eye_texture_;
  GLuint right_eye_texture_;
  GLuint left_eye_framebuffer_;
  GLuint right_eye_framebuffer_;

  GLuint tex2d_program_;
  GLuint tex2d_position_param_;
  GLuint tex2d_tex_coord_param_;
  GLuint tex2d_mvp_param_;
  GLuint tex2d_texture_param_;

  GLuint tex_program_;
  GLuint tex_position_param_;
  GLuint tex_tex_coord_param_;
  GLuint tex_mvp_param_;
  GLuint tex_texture_param_;
  GLuint tex_umin_param_;
  GLuint tex_umax_param_;
  GLuint tex_matrix_param_;

  TexturedMesh quad_;

  GLuint camera_texture_;
  int camera_width_;
  int camera_height_;
  std::atomic<bool> camera_texture_initialized_{false};
  std::atomic<bool> camera_frame_ready_{false};
  std::atomic<bool> show_camera_texture_{false};

  GLuint left_eye_custom_texture_;
  GLuint right_eye_custom_texture_;
  bool left_eye_texture_set_;
  bool right_eye_texture_set_;

  std::unique_ptr<VideoReceiver> video_receiver_;
  GLuint video_texture_{0};
  GLuint video_texture_pending_delete_{0};
  std::atomic<bool> video_receiver_started_{false};
  std::atomic<bool> video_active_{false};
  std::atomic<bool> video_frame_ready_{false};
  std::atomic<float> tex_vmax_value_{1.0f};

  mutable std::mutex matrix_mutex_;
  std::array<float, 16> video_tex_matrix_;
  std::array<float, 16> camera_tex_matrix_;

  std::atomic<uint64_t> gl_context_generation_{0};
  std::atomic<uint64_t> mode_switch_count_{0};
  std::atomic<uint64_t> video_frames_rendered_{0};
  std::atomic<uint64_t> camera_frames_rendered_{0};
  std::atomic<uint64_t> gl_error_count_{0};

  mutable std::mutex decoder_mutex_;
  jobject video_decoder_obj_{nullptr};
  jmethodID mid_feed_video_{nullptr};
  std::thread decode_thread_;
  std::atomic<bool> decode_thread_running_{false};
  uint8_t* direct_buf_{nullptr};
  size_t direct_buf_cap_{0};
};

}  // namespace ndk_cardboardplusplus

#endif  // CARDBOARD_PLUS_PLUS_ANDROID_SRC_MAIN_JNI_CARDBOARD_PLUS_PLUS_APP_H_
