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

#include <android/log.h>
#include <jni.h>

#include <string>

#include "cardboardplusplus_app.h"

#define JNI_METHOD(return_type, method_name) \
  JNIEXPORT return_type JNICALL              \
      Java_com_google_cardboard_VrActivity_##method_name

namespace {

inline jlong jptr(ndk_cardboardplusplus::CardboardPlusPlusApp* native_app) {
  return reinterpret_cast<intptr_t>(native_app);
}

inline ndk_cardboardplusplus::CardboardPlusPlusApp* native(jlong ptr) {
  return reinterpret_cast<ndk_cardboardplusplus::CardboardPlusPlusApp*>(ptr);
}

#define JNI_APP_OR_RETURN(expr)      \
  do {                               \
    auto* app_ = native(native_app); \
    if (app_ == nullptr) return;     \
    expr;                            \
  } while (0)

#define JNI_APP_OR_RETURN_VALUE(val, expr) \
  do {                                     \
    auto* app_ = native(native_app);       \
    if (app_ == nullptr) return (val);     \
    expr;                                  \
  } while (0)

JavaVM* javaVm;

}  // namespace

extern "C" {

JNIEXPORT jint JNI_OnLoad(JavaVM* vm, void* /*reserved*/) {
  javaVm = vm;
  return JNI_VERSION_1_6;
}

JNI_METHOD(jlong, nativeOnCreate)
(JNIEnv* /*env*/, jobject obj, jobject asset_mgr) {
  return jptr(new ndk_cardboardplusplus::CardboardPlusPlusApp(javaVm, obj, asset_mgr));
}

JNI_METHOD(void, nativeOnDestroy)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  auto* app_ = native(native_app);
  if (app_ == nullptr) return;
  delete app_;
}

JNI_METHOD(void, nativeOnSurfaceCreated)
(JNIEnv* env, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->OnSurfaceCreated(env));
}

JNI_METHOD(void, nativeOnDrawFrame)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->OnDrawFrame());
}

JNI_METHOD(void, nativeOnTriggerEvent)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->OnTriggerEvent());
}

JNI_METHOD(void, nativeOnPause)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->OnPause());
}

JNI_METHOD(void, nativeOnResume)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->OnResume());
}

JNI_METHOD(void, nativeSetScreenParams)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app, jint width, jint height) {
  JNI_APP_OR_RETURN(app_->SetScreenParams(width, height));
}

JNI_METHOD(void, nativeSwitchViewer)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->SwitchViewer());
}

JNI_METHOD(void, nativeOnCameraTextureInitialized)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app, jint textureId, jint width, jint height) {
  JNI_APP_OR_RETURN(app_->OnCameraTextureInitialized(textureId, width, height));
}

JNI_METHOD(jint, nativeCreateCameraTexture)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN_VALUE(0, return app_->CreateCameraTexture());
}

JNI_METHOD(jint, nativeCreateVideoTexture)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN_VALUE(0, return app_->CreateVideoTexture());
}

JNI_METHOD(void, nativeSetVideoDecoder)
(JNIEnv* env, jobject /*obj*/, jlong native_app, jobject decoder) {
  JNI_APP_OR_RETURN(app_->SetVideoDecoder(env, decoder));
}

JNI_METHOD(void, nativeOnVideoActive)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->OnVideoActive());
}

JNI_METHOD(void, nativeSetVideoVMax)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app, jfloat v_max) {
  JNI_APP_OR_RETURN(app_->SetVideoVMax(v_max));
}

JNI_METHOD(void, nativeResetCameraTexture)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->ResetCameraTexture());
}

JNI_METHOD(void, nativeStartVideoReceiver)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app, jint port) {
  JNI_APP_OR_RETURN(app_->StartVideoReceiver(port));
}

JNI_METHOD(void, nativeStopVideoReceiver)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->StopVideoReceiver());
}

JNI_METHOD(void, nativeSetPassthroughEnabled)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app, jboolean enabled) {
  JNI_APP_OR_RETURN(app_->SetPassthroughEnabled(enabled == JNI_TRUE));
}

JNI_METHOD(jboolean, nativeIsPassthroughEnabled)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN_VALUE(JNI_FALSE,
                          return app_->IsPassthroughEnabled() ? JNI_TRUE : JNI_FALSE);
}

JNI_METHOD(void, nativeMarkCameraFrameReady)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app, jboolean ready) {
  JNI_APP_OR_RETURN(app_->MarkCameraFrameReady(ready == JNI_TRUE));
}

JNI_METHOD(void, nativeMarkVideoFrameReady)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app, jboolean ready) {
  JNI_APP_OR_RETURN(app_->MarkVideoFrameReady(ready == JNI_TRUE));
}

JNI_METHOD(void, nativeSetCameraTransformMatrix)
(JNIEnv* env, jobject /*obj*/, jlong native_app, jfloatArray matrix) {
  auto* app_ = native(native_app);
  if (app_ == nullptr || matrix == nullptr || env->GetArrayLength(matrix) < 16) {
    return;
  }
  jfloat vals[16];
  env->GetFloatArrayRegion(matrix, 0, 16, vals);
  app_->SetCameraTransformMatrix(vals);
}

JNI_METHOD(void, nativeSetVideoTransformMatrix)
(JNIEnv* env, jobject /*obj*/, jlong native_app, jfloatArray matrix) {
  auto* app_ = native(native_app);
  if (app_ == nullptr || matrix == nullptr || env->GetArrayLength(matrix) < 16) {
    return;
  }
  jfloat vals[16];
  env->GetFloatArrayRegion(matrix, 0, 16, vals);
  app_->SetVideoTransformMatrix(vals);
}

JNI_METHOD(void, nativeRequestVideoKeyframe)
(JNIEnv* /*env*/, jobject /*obj*/, jlong native_app) {
  JNI_APP_OR_RETURN(app_->RequestVideoKeyframe());
}

JNI_METHOD(jstring, nativeGetVideoSenderIp)
(JNIEnv* env, jobject /*obj*/, jlong native_app) {
  auto* app_ = native(native_app);
  if (app_ == nullptr) {
    return env->NewStringUTF("");
  }
  const std::string ip = app_->GetVideoSenderIp();
  return env->NewStringUTF(ip.c_str());
}

JNI_METHOD(jlongArray, nativeGetDiagnosticsCounters)
(JNIEnv* env, jobject /*obj*/, jlong native_app) {
  constexpr jsize kCount = 19;
  jlongArray out = env->NewLongArray(kCount);
  if (out == nullptr) {
    return nullptr;
  }
  jlong vals[kCount] = {0};
  auto* app_ = native(native_app);
  if (app_ != nullptr) {
    const auto v = app_->GetVideoStatsSnapshot();
    const auto r = app_->GetRenderDiagnostics();
    vals[0] = static_cast<jlong>(r.gl_context_generation);
    vals[1] = static_cast<jlong>(r.mode_switch_count);
    vals[2] = static_cast<jlong>(r.video_frames_rendered);
    vals[3] = static_cast<jlong>(r.camera_frames_rendered);
    vals[4] = static_cast<jlong>(r.gl_error_count);
    vals[5] = static_cast<jlong>(r.video_texture_id);
    vals[6] = static_cast<jlong>(r.camera_texture_id);
    vals[7] = r.passthrough_enabled ? 1 : 0;
    vals[8] = r.video_active ? 1 : 0;
    vals[9] = r.video_frame_ready ? 1 : 0;
    vals[10] = r.camera_frame_ready ? 1 : 0;
    vals[11] = r.textures_isolated ? 1 : 0;
    vals[12] = static_cast<jlong>(v.datagrams_received);
    vals[13] = static_cast<jlong>(v.frames_completed);
    vals[14] = static_cast<jlong>(v.keyframes_completed);
    vals[15] = static_cast<jlong>(v.incomplete_frames_dropped);
    vals[16] = static_cast<jlong>(v.corrupt_headers_dropped);
    vals[17] = static_cast<jlong>(v.dependent_pframes_skipped);
    vals[18] = static_cast<jlong>(v.keyframe_requests_sent);
  }
  env->SetLongArrayRegion(out, 0, kCount, vals);
  return out;
}

}  // extern "C"
