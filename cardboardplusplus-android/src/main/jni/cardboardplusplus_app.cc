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

#include "cardboardplusplus_app.h"

#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <android/asset_manager.h>
#include <android/asset_manager_jni.h>
#include <android/log.h>

#include <array>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <vector>

#include "cardboard.h"

namespace ndk_cardboardplusplus {

namespace {

constexpr int kVelocityFilterCutoffFrequency = 6;
constexpr uint64_t kPredictionTimeWithoutVsyncNanos = 50000000;

constexpr std::array<float, 16> kDefaultSurfaceTransform = {
    1.0f,  0.0f, 0.0f, 0.0f,
    0.0f, -1.0f, 0.0f, 0.0f,
    0.0f,  0.0f, 1.0f, 0.0f,
    0.0f,  1.0f, 0.0f, 1.0f,
};

// Reads the inter_lens_distance field (field 4, float) from a serialized
// cardboard::DeviceParams proto2 message without modifying the profile.
bool ReadDeviceParamsIpd(const uint8_t* data, int size, float* saved_ipd) {
  if (data == nullptr || size <= 0 || saved_ipd == nullptr) {
    return false;
  }

  constexpr uint32_t kInterLensDistanceField = 4;
  constexpr uint32_t kWireTypeVarint = 0;
  constexpr uint32_t kWireTypeFixed64 = 1;
  constexpr uint32_t kWireTypeLengthDelimited = 2;
  constexpr uint32_t kWireTypeFixed32 = 5;

  auto read_varint = [data, size](int* pos, uint64_t* value) {
    uint64_t result = 0;
    int shift = 0;
    while (*pos < size && shift < 64) {
      uint8_t byte = data[*pos];
      (*pos)++;
      result |= static_cast<uint64_t>(byte & 0x7F) << shift;
      if (!(byte & 0x80)) {
        *value = result;
        return true;
      }
      shift += 7;
    }
    return false;
  };

  int pos = 0;
  while (pos < size) {
    uint64_t tag;
    if (!read_varint(&pos, &tag)) {
      return false;
    }
    const uint32_t field = static_cast<uint32_t>(tag >> 3);
    const uint32_t wire = static_cast<uint32_t>(tag & 0x7);
    switch (wire) {
      case kWireTypeVarint: {
        uint64_t unused;
        if (!read_varint(&pos, &unused)) {
          return false;
        }
        break;
      }
      case kWireTypeFixed64: {
        if (pos + 8 > size) {
          return false;
        }
        pos += 8;
        break;
      }
      case kWireTypeLengthDelimited: {
        uint64_t length;
        if (!read_varint(&pos, &length)) {
          return false;
        }
        if (length > static_cast<uint64_t>(size) ||
            pos + length > static_cast<uint64_t>(size)) {
          return false;
        }
        pos += static_cast<int>(length);
        break;
      }
      case kWireTypeFixed32: {
        if (pos + 4 > size) {
          return false;
        }
        if (field == kInterLensDistanceField) {
          std::memcpy(saved_ipd, data + pos, sizeof(float));
          return true;
        }
        pos += 4;
        break;
      }
      default:
        return false;
    }
  }
  return false;
}

constexpr const char* kTexVertexShader =
    R"glsl(
    uniform mat4 u_MVPMatrix;
    uniform mat4 u_TexMatrix;
    uniform float u_UMin;
    uniform float u_UMax;
    attribute vec4 a_Position;
    attribute vec2 a_TexCoord;
    varying vec2 v_SampleUv;
    void main() {
      gl_Position = u_MVPMatrix * a_Position;
      float u = u_UMin + a_TexCoord.x * (u_UMax - u_UMin);
      vec4 transformed = u_TexMatrix * vec4(u, a_TexCoord.y, 0.0, 1.0);
      v_SampleUv = transformed.xy;
    })glsl";

constexpr const char* kTexFragmentShader =
    R"glsl(
    #extension GL_OES_EGL_image_external : require
    precision mediump float;
    varying vec2 v_SampleUv;
    uniform samplerExternalOES sTexture;
    void main() {
      gl_FragColor = texture2D(sTexture, v_SampleUv);
    })glsl";

constexpr const char* k2DTexVertexShader =
    R"glsl(
    uniform mat4 u_MVPMatrix;
    attribute vec4 a_Position;
    attribute vec2 a_TexCoord;
    varying vec2 v_TexCoord;
    void main() {
      gl_Position = u_MVPMatrix * a_Position;
      v_TexCoord = a_TexCoord;
    })glsl";

constexpr const char* k2DTexFragmentShader =
    R"glsl(
    precision mediump float;
    varying vec2 v_TexCoord;
    uniform sampler2D sTexture;
    void main() {
      gl_FragColor = texture2D(sTexture, v_TexCoord);
    })glsl";

void RecordGlErrors(std::atomic<uint64_t>* counter, const char* label) {
  GLenum err;
  while ((err = glGetError()) != GL_NO_ERROR) {
    counter->fetch_add(1, std::memory_order_relaxed);
    LOGW("GL error 0x%x at %s", err, label);
  }
}

}  // namespace

CardboardPlusPlusApp::CardboardPlusPlusApp(JavaVM* vm, jobject obj, jobject asset_mgr_obj)
    : java_asset_mgr_(nullptr),
      asset_mgr_(nullptr),
      java_vm_(vm),
      head_tracker_(nullptr),
      lens_distortion_(nullptr),
      distortion_renderer_(nullptr),
      screen_params_changed_(false),
      device_params_changed_(false),
      gl_resources_dirty_(true),
      screen_width_(0),
      screen_height_(0),
      depthRenderBuffer_(0),
      framebuffer_(0),
      texture_(0),
      left_eye_texture_(0),
      right_eye_texture_(0),
      left_eye_framebuffer_(0),
      right_eye_framebuffer_(0),
      tex2d_program_(0),
      tex2d_position_param_(0),
      tex2d_tex_coord_param_(0),
      tex2d_mvp_param_(0),
      tex2d_texture_param_(0),
      tex_program_(0),
      tex_position_param_(0),
      tex_tex_coord_param_(0),
      tex_mvp_param_(0),
      tex_texture_param_(0),
      tex_umin_param_(0),
      tex_umax_param_(0),
      tex_matrix_param_(0),
      camera_texture_(0),
      camera_width_(0),
      camera_height_(0),
      left_eye_custom_texture_(0),
      right_eye_custom_texture_(0),
      left_eye_texture_set_(false),
      right_eye_texture_set_(false),
      video_tex_matrix_(kDefaultSurfaceTransform),
      camera_tex_matrix_(kDefaultSurfaceTransform) {
  JNIEnv* env = nullptr;
  vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6);
  java_asset_mgr_ = env->NewGlobalRef(asset_mgr_obj);
  asset_mgr_ = AAssetManager_fromJava(env, asset_mgr_obj);

  Cardboard_initializeAndroid(vm, obj);
  head_tracker_ = CardboardHeadTracker_create();
  CardboardHeadTracker_setLowPassFilter(head_tracker_, kVelocityFilterCutoffFrequency);
}

CardboardPlusPlusApp::~CardboardPlusPlusApp() {
  StopVideoReceiver();

  std::free(direct_buf_);
  direct_buf_ = nullptr;
  direct_buf_cap_ = 0;

  video_texture_ = 0;
  camera_texture_ = 0;

  if (java_vm_ != nullptr) {
    JNIEnv* env = nullptr;
    if (java_vm_->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK &&
        env != nullptr) {
      {
        std::lock_guard<std::mutex> lock(decoder_mutex_);
        if (video_decoder_obj_ != nullptr) {
          env->DeleteGlobalRef(video_decoder_obj_);
          video_decoder_obj_ = nullptr;
          mid_feed_video_ = nullptr;
        }
      }
      if (java_asset_mgr_ != nullptr) {
        env->DeleteGlobalRef(java_asset_mgr_);
        java_asset_mgr_ = nullptr;
      }
    }
  }

  if (head_tracker_ != nullptr) {
    CardboardHeadTracker_destroy(head_tracker_);
  }
  if (lens_distortion_ != nullptr) {
    CardboardLensDistortion_destroy(lens_distortion_);
  }
  if (distortion_renderer_ != nullptr) {
    CardboardDistortionRenderer_destroy(distortion_renderer_);
  }
}

void CardboardPlusPlusApp::ResetContextBoundHandles() {
  // Surface recreation binds a fresh EGLContext. Drop all GL object IDs from
  // the destroyed context without calling glDelete* on the new context.
  depthRenderBuffer_ = 0;
  framebuffer_ = 0;
  texture_ = 0;
  left_eye_texture_ = 0;
  right_eye_texture_ = 0;
  left_eye_framebuffer_ = 0;
  right_eye_framebuffer_ = 0;

  tex_program_ = 0;
  tex2d_program_ = 0;

  video_texture_ = 0;
  video_texture_pending_delete_ = 0;
  video_frame_ready_.store(false, std::memory_order_release);

  camera_texture_ = 0;
  camera_texture_initialized_.store(false, std::memory_order_release);
  camera_frame_ready_.store(false, std::memory_order_release);

  if (distortion_renderer_ != nullptr) {
    CardboardDistortionRenderer_destroy(distortion_renderer_);
    distortion_renderer_ = nullptr;
  }
  gl_resources_dirty_ = true;
}

void CardboardPlusPlusApp::OnSurfaceCreated(JNIEnv* /*env*/) {
  gl_context_generation_.fetch_add(1, std::memory_order_relaxed);
  ResetContextBoundHandles();

  const GLuint tex_vert = LoadGLShader(GL_VERTEX_SHADER, kTexVertexShader);
  const GLuint tex_frag = LoadGLShader(GL_FRAGMENT_SHADER, kTexFragmentShader);
  tex_program_ = glCreateProgram();
  glAttachShader(tex_program_, tex_vert);
  glAttachShader(tex_program_, tex_frag);
  glLinkProgram(tex_program_);
  glDeleteShader(tex_vert);
  glDeleteShader(tex_frag);
  glUseProgram(tex_program_);

  tex_position_param_ = glGetAttribLocation(tex_program_, "a_Position");
  tex_tex_coord_param_ = glGetAttribLocation(tex_program_, "a_TexCoord");
  tex_mvp_param_ = glGetUniformLocation(tex_program_, "u_MVPMatrix");
  tex_texture_param_ = glGetUniformLocation(tex_program_, "sTexture");
  tex_umin_param_ = glGetUniformLocation(tex_program_, "u_UMin");
  tex_umax_param_ = glGetUniformLocation(tex_program_, "u_UMax");
  tex_matrix_param_ = glGetUniformLocation(tex_program_, "u_TexMatrix");

  const GLuint tex2d_vert = LoadGLShader(GL_VERTEX_SHADER, k2DTexVertexShader);
  const GLuint tex2d_frag = LoadGLShader(GL_FRAGMENT_SHADER, k2DTexFragmentShader);
  tex2d_program_ = glCreateProgram();
  glAttachShader(tex2d_program_, tex2d_vert);
  glAttachShader(tex2d_program_, tex2d_frag);
  glLinkProgram(tex2d_program_);
  glDeleteShader(tex2d_vert);
  glDeleteShader(tex2d_frag);
  glUseProgram(tex2d_program_);

  tex2d_position_param_ = glGetAttribLocation(tex2d_program_, "a_Position");
  tex2d_tex_coord_param_ = glGetAttribLocation(tex2d_program_, "a_TexCoord");
  tex2d_mvp_param_ = glGetUniformLocation(tex2d_program_, "u_MVPMatrix");
  tex2d_texture_param_ = glGetUniformLocation(tex2d_program_, "sTexture");

  CARDBOARDPLUSPLUS_CHECK(
      quad_.Initialize(tex_position_param_, tex_tex_coord_param_, "Quad.obj", asset_mgr_));

  RecordGlErrors(&gl_error_count_, "OnSurfaceCreated");
}

int CardboardPlusPlusApp::CreateVideoTexture() {
  if (eglGetCurrentContext() == EGL_NO_CONTEXT) {
    gl_error_count_.fetch_add(1, std::memory_order_relaxed);
    LOGE("CreateVideoTexture called without a current EGLContext");
    return 0;
  }

  if (video_texture_pending_delete_ != 0) {
    glDeleteTextures(1, &video_texture_pending_delete_);
    video_texture_pending_delete_ = 0;
  }
  if (video_texture_ != 0) {
    video_texture_pending_delete_ = video_texture_;
    video_texture_ = 0;
  }

  // Keep the texture name unbound during allocation so SurfaceTexture(int) and
  // MediaCodec.configure succeed on c2.qti without producer conflicts.
  GLuint texture_id = 0;
  glGenTextures(1, &texture_id);
  if (texture_id != 0 && texture_id == camera_texture_) {
    GLuint distinct = 0;
    glGenTextures(1, &distinct);
    texture_id = distinct;
  }
  if (texture_id == 0) {
    gl_error_count_.fetch_add(1, std::memory_order_relaxed);
    LOGE("CreateVideoTexture: glGenTextures returned 0");
    video_frame_ready_.store(false, std::memory_order_release);
    return 0;
  }

  video_texture_ = texture_id;
  video_frame_ready_.store(false, std::memory_order_release);
  {
    std::lock_guard<std::mutex> lock(matrix_mutex_);
    video_tex_matrix_ = kDefaultSurfaceTransform;
  }

  LOGD("Created video OES texture: id=%u", video_texture_);
  RecordGlErrors(&gl_error_count_, "CreateVideoTexture");
  return static_cast<int>(video_texture_);
}

int CardboardPlusPlusApp::CreateCameraTexture() {
  if (eglGetCurrentContext() == EGL_NO_CONTEXT) {
    gl_error_count_.fetch_add(1, std::memory_order_relaxed);
    LOGE("CreateCameraTexture called without a current EGLContext");
    return 0;
  }

  if (camera_texture_ != 0) {
    glDeleteTextures(1, &camera_texture_);
    camera_texture_ = 0;
  }

  GLuint texture_id = 0;
  glGenTextures(1, &texture_id);
  if (texture_id != 0 && texture_id == video_texture_) {
    GLuint distinct = 0;
    glGenTextures(1, &distinct);
    texture_id = distinct;
  }
  if (texture_id == 0) {
    gl_error_count_.fetch_add(1, std::memory_order_relaxed);
    LOGE("CreateCameraTexture: glGenTextures returned 0");
    camera_texture_initialized_.store(false, std::memory_order_release);
    camera_frame_ready_.store(false, std::memory_order_release);
    return 0;
  }

  camera_texture_ = texture_id;
  glBindTexture(GL_TEXTURE_EXTERNAL_OES, camera_texture_);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);

  {
    std::lock_guard<std::mutex> lock(matrix_mutex_);
    camera_tex_matrix_ = kDefaultSurfaceTransform;
  }

  camera_frame_ready_.store(false, std::memory_order_release);
  LOGD("Created camera OES texture: id=%u", camera_texture_);
  RecordGlErrors(&gl_error_count_, "CreateCameraTexture");
  return static_cast<int>(camera_texture_);
}

void CardboardPlusPlusApp::OnCameraTextureInitialized(int texture_id, int width, int height) {
  if (texture_id <= 0 || static_cast<GLuint>(texture_id) == video_texture_) {
    LOGE("Rejected invalid or colliding camera texture id=%d (video=%u)",
         texture_id, video_texture_);
    camera_texture_initialized_.store(false, std::memory_order_release);
    camera_frame_ready_.store(false, std::memory_order_release);
    return;
  }
  camera_texture_ = static_cast<GLuint>(texture_id);
  camera_width_ = width;
  camera_height_ = height;
  camera_texture_initialized_.store(true, std::memory_order_release);
  LOGD("Camera texture initialized: id=%d, size=%dx%d", texture_id, width, height);
}

void CardboardPlusPlusApp::ResetCameraTexture() {
  camera_texture_initialized_.store(false, std::memory_order_release);
  camera_frame_ready_.store(false, std::memory_order_release);
}

void CardboardPlusPlusApp::SetVideoDecoder(JNIEnv* env, jobject decoder) {
  bool attached_new_decoder = false;
  {
    std::lock_guard<std::mutex> lock(decoder_mutex_);
    if (video_decoder_obj_ != nullptr) {
      env->DeleteGlobalRef(video_decoder_obj_);
      video_decoder_obj_ = nullptr;
    }
    mid_feed_video_ = nullptr;
    if (decoder != nullptr) {
      video_decoder_obj_ = env->NewGlobalRef(decoder);
      jclass cls = env->GetObjectClass(decoder);
      mid_feed_video_ = env->GetMethodID(cls, "feedDirect", "(Ljava/nio/ByteBuffer;IZ)V");
      env->DeleteLocalRef(cls);
      if (mid_feed_video_ == nullptr) {
        LOGE("SetVideoDecoder: feedDirect method not found");
      } else {
        attached_new_decoder = true;
      }
    } else {
      video_frame_ready_.store(false, std::memory_order_release);
    }
  }
  if (attached_new_decoder && video_receiver_) {
    video_receiver_->RequireKeyframeSync();
  }
}

void CardboardPlusPlusApp::OnVideoActive() {
  video_active_.store(true, std::memory_order_release);
}

void CardboardPlusPlusApp::SetVideoVMax(float v_max) {
  if (v_max > 0.0f && v_max <= 1.0f) {
    tex_vmax_value_.store(v_max, std::memory_order_relaxed);
  }
}

void CardboardPlusPlusApp::SetPassthroughEnabled(bool enabled) {
  const bool previous = show_camera_texture_.exchange(enabled, std::memory_order_acq_rel);
  if (previous != enabled) {
    mode_switch_count_.fetch_add(1, std::memory_order_relaxed);
    if (!enabled && video_receiver_) {
      video_receiver_->RequestKeyframeNow();
    }
  }
}

bool CardboardPlusPlusApp::IsPassthroughEnabled() const {
  return show_camera_texture_.load(std::memory_order_acquire);
}

void CardboardPlusPlusApp::MarkCameraFrameReady(bool ready) {
  camera_frame_ready_.store(ready, std::memory_order_release);
}

void CardboardPlusPlusApp::MarkVideoFrameReady(bool ready) {
  video_frame_ready_.store(ready, std::memory_order_release);
}

void CardboardPlusPlusApp::SetCameraTransformMatrix(const float matrix[16]) {
  if (matrix == nullptr) {
    return;
  }
  std::lock_guard<std::mutex> lock(matrix_mutex_);
  std::memcpy(camera_tex_matrix_.data(), matrix, sizeof(float) * 16);
}

void CardboardPlusPlusApp::SetVideoTransformMatrix(const float matrix[16]) {
  if (matrix == nullptr) {
    return;
  }
  std::array<float, 16> adjusted{};
  std::memcpy(adjusted.data(), matrix, sizeof(float) * 16);

  const float vmax = tex_vmax_value_.load(std::memory_order_relaxed);
  if (vmax > 0.0f && vmax < 0.9999f &&
      std::fabs(adjusted[0] - 1.0f) < 1e-4f &&
      std::fabs(adjusted[5] + 1.0f) < 1e-4f &&
      std::fabs(adjusted[12]) < 1e-4f &&
      std::fabs(adjusted[13] - 1.0f) < 1e-4f) {
    adjusted[5] = -vmax;
    adjusted[13] = vmax;
  }

  std::lock_guard<std::mutex> lock(matrix_mutex_);
  video_tex_matrix_ = adjusted;
}

void CardboardPlusPlusApp::SetScreenParams(int width, int height) {
  screen_width_ = width;
  screen_height_ = height;
  screen_params_changed_ = true;
}

void CardboardPlusPlusApp::OnDrawFrame() {
  if (video_texture_pending_delete_ != 0) {
    glDeleteTextures(1, &video_texture_pending_delete_);
    video_texture_pending_delete_ = 0;
  }
  if (!UpdateDeviceParams()) {
    return;
  }

  head_view_ = GetPose();

  const bool passthrough_mode = show_camera_texture_.load(std::memory_order_acquire);

  glEnable(GL_DEPTH_TEST);
  glEnable(GL_CULL_FACE);
  glDisable(GL_SCISSOR_TEST);
  glEnable(GL_BLEND);
  glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);

  glBindFramebuffer(GL_FRAMEBUFFER, left_eye_framebuffer_);
  glViewport(0, 0, screen_width_ / 2, screen_height_);
  glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

  if (passthrough_mode) {
    DrawPassthroughQuad();
  } else if (video_active_.load(std::memory_order_acquire) &&
             video_frame_ready_.load(std::memory_order_acquire) &&
             video_texture_ != 0) {
    DrawSteamVrQuad(0.0f, 0.5f);
  } else if (left_eye_texture_set_) {
    DrawEyeQuad(left_eye_custom_texture_);
  }

  glBindFramebuffer(GL_FRAMEBUFFER, right_eye_framebuffer_);
  glViewport(0, 0, screen_width_ / 2, screen_height_);
  glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
  glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

  if (passthrough_mode) {
    DrawPassthroughQuad();
  } else if (video_active_.load(std::memory_order_acquire) &&
             video_frame_ready_.load(std::memory_order_acquire) &&
             video_texture_ != 0) {
    DrawSteamVrQuad(0.5f, 1.0f);
  } else if (right_eye_texture_set_) {
    DrawEyeQuad(right_eye_custom_texture_);
  }

  left_eye_texture_description_.left_u = 0.0f;
  left_eye_texture_description_.right_u = 1.0f;
  right_eye_texture_description_.left_u = 0.0f;
  right_eye_texture_description_.right_u = 1.0f;

  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  CardboardDistortionRenderer_renderEyeToDisplay(
      distortion_renderer_, 0, 0, 0, screen_width_, screen_height_,
      &left_eye_texture_description_, &right_eye_texture_description_);

  RecordGlErrors(&gl_error_count_, "OnDrawFrame");
}

void CardboardPlusPlusApp::OnTriggerEvent() {
  const bool next = !show_camera_texture_.load(std::memory_order_acquire);
  SetPassthroughEnabled(next);
}

void CardboardPlusPlusApp::OnPause() {
  CardboardHeadTracker_pause(head_tracker_);
}

void CardboardPlusPlusApp::OnResume() {
  CardboardHeadTracker_resume(head_tracker_);
  device_params_changed_ = true;
}

void CardboardPlusPlusApp::SwitchViewer() {
  CardboardQrCode_scanQrCodeAndSaveDeviceParams();
}

bool CardboardPlusPlusApp::UpdateDeviceParams() {
  if (!screen_params_changed_ && !device_params_changed_ && !gl_resources_dirty_) {
    return lens_distortion_ != nullptr && distortion_renderer_ != nullptr;
  }
  if (screen_width_ <= 0 || screen_height_ <= 0) {
    return false;
  }

  uint8_t* saved_buffer = nullptr;
  int saved_size = 0;
  CardboardQrCode_getSavedDeviceParams(&saved_buffer, &saved_size);

  std::vector<uint8_t> params;
  if (saved_buffer != nullptr && saved_size > 0) {
    params.assign(saved_buffer, saved_buffer + saved_size);
  }
  if (saved_buffer != nullptr) {
    CardboardQrCode_destroy(saved_buffer);
  }

  if (params.empty()) {
    uint8_t* default_buffer = nullptr;
    int default_size = 0;
    CardboardQrCode_getCardboardV1DeviceParams(&default_buffer, &default_size);
    if (default_buffer == nullptr || default_size <= 0) {
      LOGE("No saved viewer profile and SDK Cardboard V1 defaults are unavailable");
      return false;
    }
    params.assign(default_buffer, default_buffer + default_size);
  }

  saved_ipd_meters_ = 0.0f;
  if (!ReadDeviceParamsIpd(params.data(), static_cast<int>(params.size()), &saved_ipd_meters_) ||
      !std::isfinite(saved_ipd_meters_) || saved_ipd_meters_ <= 0.0f) {
    saved_ipd_meters_ = 0.0f;
  }

  CardboardLensDistortion* new_lens_distortion = CardboardLensDistortion_create(
      params.data(), static_cast<int>(params.size()), screen_width_, screen_height_);
  if (new_lens_distortion == nullptr) {
    LOGE("Cardboard SDK could not create lens distortion from viewer parameters");
    return false;
  }

  const CardboardOpenGlEsDistortionRendererConfig config{kGlTexture2D};
  CardboardDistortionRenderer* new_distortion_renderer =
      CardboardOpenGlEs2DistortionRenderer_create(&config);
  if (new_distortion_renderer == nullptr) {
    CardboardLensDistortion_destroy(new_lens_distortion);
    LOGE("Cardboard SDK could not create distortion renderer");
    return false;
  }

  CardboardMesh left_mesh;
  CardboardMesh right_mesh;
  CardboardLensDistortion_getDistortionMesh(new_lens_distortion, kLeft, &left_mesh);
  CardboardLensDistortion_getDistortionMesh(new_lens_distortion, kRight, &right_mesh);
  CardboardDistortionRenderer_setMesh(new_distortion_renderer, &left_mesh, kLeft);
  CardboardDistortionRenderer_setMesh(new_distortion_renderer, &right_mesh, kRight);

  if (lens_distortion_ != nullptr) {
    CardboardLensDistortion_destroy(lens_distortion_);
  }
  if (distortion_renderer_ != nullptr) {
    CardboardDistortionRenderer_destroy(distortion_renderer_);
  }
  lens_distortion_ = new_lens_distortion;
  distortion_renderer_ = new_distortion_renderer;

  GlSetup();

  CardboardLensDistortion_getEyeFromHeadMatrix(lens_distortion_, kLeft, eye_matrices_[0]);
  CardboardLensDistortion_getEyeFromHeadMatrix(lens_distortion_, kRight, eye_matrices_[1]);
  CardboardLensDistortion_getProjectionMatrix(
      lens_distortion_, kLeft, kZNear, kZFar, projection_matrices_[0]);
  CardboardLensDistortion_getProjectionMatrix(
      lens_distortion_, kRight, kZNear, kZFar, projection_matrices_[1]);

  screen_params_changed_ = false;
  device_params_changed_ = false;
  gl_resources_dirty_ = false;

  RecordGlErrors(&gl_error_count_, "UpdateDeviceParams");
  return true;
}

void CardboardPlusPlusApp::GlSetup() {
  if (framebuffer_ != 0 || left_eye_framebuffer_ != 0 || right_eye_framebuffer_ != 0) {
    GlTeardown();
  }

  glGenTextures(1, &left_eye_texture_);
  glBindTexture(GL_TEXTURE_2D, left_eye_texture_);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGB, screen_width_ / 2, screen_height_, 0,
               GL_RGB, GL_UNSIGNED_BYTE, nullptr);

  glGenTextures(1, &right_eye_texture_);
  glBindTexture(GL_TEXTURE_2D, right_eye_texture_);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGB, screen_width_ / 2, screen_height_, 0,
               GL_RGB, GL_UNSIGNED_BYTE, nullptr);

  left_eye_texture_description_.texture = left_eye_texture_;
  left_eye_texture_description_.left_u = 0.0f;
  left_eye_texture_description_.right_u = 1.0f;
  left_eye_texture_description_.top_v = 1.0f;
  left_eye_texture_description_.bottom_v = 0.0f;

  right_eye_texture_description_.texture = right_eye_texture_;
  right_eye_texture_description_.left_u = 0.0f;
  right_eye_texture_description_.right_u = 1.0f;
  right_eye_texture_description_.top_v = 1.0f;
  right_eye_texture_description_.bottom_v = 0.0f;

  glGenRenderbuffers(1, &depthRenderBuffer_);
  glBindRenderbuffer(GL_RENDERBUFFER, depthRenderBuffer_);
  glRenderbufferStorage(GL_RENDERBUFFER, GL_DEPTH_COMPONENT16, screen_width_ / 2, screen_height_);

  glGenFramebuffers(1, &framebuffer_);
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffer_);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D,
                         left_eye_texture_, 0);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT,
                            GL_RENDERBUFFER, depthRenderBuffer_);

  glGenFramebuffers(1, &left_eye_framebuffer_);
  glBindFramebuffer(GL_FRAMEBUFFER, left_eye_framebuffer_);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D,
                         left_eye_texture_, 0);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT,
                            GL_RENDERBUFFER, depthRenderBuffer_);

  glGenFramebuffers(1, &right_eye_framebuffer_);
  glBindFramebuffer(GL_FRAMEBUFFER, right_eye_framebuffer_);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D,
                         right_eye_texture_, 0);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT,
                            GL_RENDERBUFFER, depthRenderBuffer_);

  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  glBindTexture(GL_TEXTURE_2D, 0);
  RecordGlErrors(&gl_error_count_, "GlSetup");
}

void CardboardPlusPlusApp::GlTeardown() {
  if (framebuffer_ == 0 && left_eye_framebuffer_ == 0 && right_eye_framebuffer_ == 0) {
    return;
  }
  if (depthRenderBuffer_ != 0) {
    glDeleteRenderbuffers(1, &depthRenderBuffer_);
    depthRenderBuffer_ = 0;
  }
  if (framebuffer_ != 0) {
    glDeleteFramebuffers(1, &framebuffer_);
    framebuffer_ = 0;
  }
  if (texture_ != 0 && texture_ != video_texture_ && texture_ != camera_texture_) {
    glDeleteTextures(1, &texture_);
  }
  texture_ = 0;

  if (left_eye_framebuffer_ != 0) {
    glDeleteFramebuffers(1, &left_eye_framebuffer_);
    left_eye_framebuffer_ = 0;
  }
  if (right_eye_framebuffer_ != 0) {
    glDeleteFramebuffers(1, &right_eye_framebuffer_);
    right_eye_framebuffer_ = 0;
  }
  if (left_eye_texture_ != 0 && left_eye_texture_ != video_texture_ &&
      left_eye_texture_ != camera_texture_) {
    glDeleteTextures(1, &left_eye_texture_);
  }
  left_eye_texture_ = 0;

  if (right_eye_texture_ != 0 && right_eye_texture_ != video_texture_ &&
      right_eye_texture_ != camera_texture_) {
    glDeleteTextures(1, &right_eye_texture_);
  }
  right_eye_texture_ = 0;

  RecordGlErrors(&gl_error_count_, "GlTeardown");
}

Matrix4x4 CardboardPlusPlusApp::GetPose() {
  std::array<float, 4> out_orientation;
  std::array<float, 3> out_position;
  CardboardHeadTracker_getPose(
      head_tracker_, GetBootTimeNano() + kPredictionTimeWithoutVsyncNanos,
      kLandscapeLeft, &out_position[0], &out_orientation[0]);
  return GetTranslationMatrix(out_position) *
         Quatf::FromXYZW(&out_orientation[0]).ToMatrix();
}

void CardboardPlusPlusApp::DrawEyeQuad(GLuint texture_id) {
  glUseProgram(tex2d_program_);

  Matrix4x4 identity = GetIdentityMatrix();
  std::array<float, 16> identity_array = identity.ToGlArray();
  glUniformMatrix4fv(tex2d_mvp_param_, 1, GL_FALSE, identity_array.data());

  glActiveTexture(GL_TEXTURE0);
  glBindTexture(GL_TEXTURE_2D, texture_id);
  glUniform1i(tex2d_texture_param_, 0);

  quad_.Draw();
  glBindTexture(GL_TEXTURE_2D, 0);
}

void CardboardPlusPlusApp::DrawSteamVrQuad(float u_min, float u_max) {
  if (!video_active_.load(std::memory_order_acquire) ||
      !video_frame_ready_.load(std::memory_order_acquire) ||
      video_texture_ == 0 ||
      video_texture_ == camera_texture_) {
    return;
  }

  glUseProgram(tex_program_);
  glDisable(GL_DEPTH_TEST);
  glDisable(GL_CULL_FACE);

  std::array<float, 16> identity_array = GetIdentityMatrix().ToGlArray();
  glUniformMatrix4fv(tex_mvp_param_, 1, GL_FALSE, identity_array.data());
  glUniform1f(tex_umin_param_, u_min);
  glUniform1f(tex_umax_param_, u_max);

  std::array<float, 16> tex_mtx;
  {
    std::lock_guard<std::mutex> lock(matrix_mutex_);
    tex_mtx = video_tex_matrix_;
  }
  glUniformMatrix4fv(tex_matrix_param_, 1, GL_FALSE, tex_mtx.data());

  glActiveTexture(GL_TEXTURE0);
  glBindTexture(GL_TEXTURE_EXTERNAL_OES, video_texture_);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  glUniform1i(tex_texture_param_, 0);

  quad_.Draw();
  glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);

  video_frames_rendered_.fetch_add(1, std::memory_order_relaxed);
  glEnable(GL_DEPTH_TEST);
  glEnable(GL_CULL_FACE);
}

void CardboardPlusPlusApp::DrawPassthroughQuad() {
  if (!camera_texture_initialized_.load(std::memory_order_acquire) ||
      !camera_frame_ready_.load(std::memory_order_acquire) ||
      camera_texture_ == 0 ||
      camera_texture_ == video_texture_) {
    return;
  }

  glUseProgram(tex_program_);
  glDisable(GL_DEPTH_TEST);
  glDisable(GL_CULL_FACE);

  std::array<float, 16> identity_array = GetIdentityMatrix().ToGlArray();
  glUniformMatrix4fv(tex_mvp_param_, 1, GL_FALSE, identity_array.data());
  glUniform1f(tex_umin_param_, 0.0f);
  glUniform1f(tex_umax_param_, 1.0f);

  std::array<float, 16> tex_mtx;
  {
    std::lock_guard<std::mutex> lock(matrix_mutex_);
    tex_mtx = camera_tex_matrix_;
  }
  glUniformMatrix4fv(tex_matrix_param_, 1, GL_FALSE, tex_mtx.data());

  glActiveTexture(GL_TEXTURE0);
  glBindTexture(GL_TEXTURE_EXTERNAL_OES, camera_texture_);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  glUniform1i(tex_texture_param_, 0);

  quad_.Draw();
  glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);

  camera_frames_rendered_.fetch_add(1, std::memory_order_relaxed);
  glEnable(GL_DEPTH_TEST);
  glEnable(GL_CULL_FACE);
}

void CardboardPlusPlusApp::StartVideoReceiver(int port) {
  if (video_receiver_started_.exchange(true, std::memory_order_acq_rel)) {
    return;
  }

  video_receiver_ = std::make_unique<VideoReceiver>(port);
  video_receiver_->Start();

  decode_thread_running_.store(true, std::memory_order_release);
  decode_thread_ = std::thread(&CardboardPlusPlusApp::DecodeLoop, this);
}

void CardboardPlusPlusApp::StopVideoReceiver() {
  if (!video_receiver_started_.exchange(false, std::memory_order_acq_rel)) {
    return;
  }

  decode_thread_running_.store(false, std::memory_order_release);
  if (video_receiver_) {
    video_receiver_->Stop();
  }
  if (decode_thread_.joinable()) {
    decode_thread_.join();
  }

  video_active_.store(false, std::memory_order_release);
  video_frame_ready_.store(false, std::memory_order_release);

  if (video_texture_ != 0) {
    video_texture_pending_delete_ = video_texture_;
    video_texture_ = 0;
  }

  video_receiver_.reset();
}

void CardboardPlusPlusApp::RequestVideoKeyframe() {
  if (video_receiver_) {
    video_receiver_->RequestKeyframeNow();
  }
}

void CardboardPlusPlusApp::DecodeLoop() {
  JNIEnv* env = nullptr;
  bool attached = false;
  if (java_vm_->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_EDETACHED) {
    if (java_vm_->AttachCurrentThread(&env, nullptr) == JNI_OK) {
      attached = true;
    }
  }
  if (env == nullptr) {
    LOGE("DecodeLoop: failed to attach JNIEnv");
    return;
  }

  std::vector<uint8_t> frame_buf;
  while (decode_thread_running_.load(std::memory_order_acquire)) {
    bool is_key = false;
    if (!video_receiver_ || !video_receiver_->PopFrame(frame_buf, &is_key)) {
      if (!decode_thread_running_.load(std::memory_order_acquire)) {
        break;
      }
      continue;
    }

    // Wait for GL surface initialization to register VideoDecoder rather than
    // exiting the forwarding thread. If a frame arrives before decoder attach,
    // mark GOP sync dirty so a clean IDR is requested once attached.
    jobject local_decoder = nullptr;
    jmethodID feed_method = nullptr;
    {
      std::lock_guard<std::mutex> lock(decoder_mutex_);
      if (video_decoder_obj_ != nullptr && mid_feed_video_ != nullptr) {
        local_decoder = env->NewLocalRef(video_decoder_obj_);
        feed_method = mid_feed_video_;
      }
    }

    if (local_decoder == nullptr || feed_method == nullptr) {
      if (local_decoder != nullptr) {
        env->DeleteLocalRef(local_decoder);
      }
      if (video_receiver_) {
        video_receiver_->RequireKeyframeSync();
      }
      continue;
    }

    const size_t frame_size = frame_buf.size();
    if (frame_size > direct_buf_cap_) {
      uint8_t* grown = static_cast<uint8_t*>(std::realloc(direct_buf_, frame_size));
      if (grown == nullptr) {
        LOGE("DecodeLoop: direct buffer realloc failed (%zu)", frame_size);
        env->DeleteLocalRef(local_decoder);
        continue;
      }
      direct_buf_ = grown;
      direct_buf_cap_ = frame_size;
    }

    std::memcpy(direct_buf_, frame_buf.data(), frame_size);
    jobject jbuf = env->NewDirectByteBuffer(direct_buf_, static_cast<jlong>(frame_size));
    if (jbuf != nullptr) {
      env->CallVoidMethod(local_decoder, feed_method, jbuf,
                          static_cast<jint>(frame_size),
                          is_key ? JNI_TRUE : JNI_FALSE);
      env->DeleteLocalRef(jbuf);
      if (env->ExceptionCheck()) {
        env->ExceptionDescribe();
        env->ExceptionClear();
      }
    }
    env->DeleteLocalRef(local_decoder);
  }

  if (attached) {
    java_vm_->DetachCurrentThread();
  }
}

float CardboardPlusPlusApp::GetIpdMeters() const {
  return saved_ipd_meters_;
}

int CardboardPlusPlusApp::GetVideoFps() {
  return video_receiver_ ? video_receiver_->GetFps() : 0;
}

float CardboardPlusPlusApp::GetVideoBandwidthMbps() {
  return video_receiver_ ? video_receiver_->GetBandwidthMbps() : 0.0f;
}

std::string CardboardPlusPlusApp::GetVideoSenderIp() const {
  return video_receiver_ ? video_receiver_->GetLastSenderIp() : "";
}

VideoReceiver::StatsSnapshot CardboardPlusPlusApp::GetVideoStatsSnapshot() const {
  return video_receiver_ ? video_receiver_->GetStatsSnapshot() : VideoReceiver::StatsSnapshot{};
}

CardboardPlusPlusApp::NativeRenderDiagnostics CardboardPlusPlusApp::GetRenderDiagnostics() const {
  NativeRenderDiagnostics d{};
  d.gl_context_generation = gl_context_generation_.load(std::memory_order_relaxed);
  d.mode_switch_count = mode_switch_count_.load(std::memory_order_relaxed);
  d.video_frames_rendered = video_frames_rendered_.load(std::memory_order_relaxed);
  d.camera_frames_rendered = camera_frames_rendered_.load(std::memory_order_relaxed);
  d.gl_error_count = gl_error_count_.load(std::memory_order_relaxed);
  d.video_texture_id = video_texture_;
  d.camera_texture_id = camera_texture_;
  d.passthrough_enabled = show_camera_texture_.load(std::memory_order_relaxed);
  d.video_active = video_active_.load(std::memory_order_relaxed);
  d.video_frame_ready = video_frame_ready_.load(std::memory_order_relaxed);
  d.camera_frame_ready = camera_frame_ready_.load(std::memory_order_relaxed);
  d.textures_isolated = (video_texture_ != 0) &&
                        (camera_texture_ == 0 || camera_texture_ != video_texture_);
  return d;
}

}  // namespace ndk_cardboardplusplus
