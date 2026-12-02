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

#include <memory>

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

// VrActivity nulls its nativeApp field after nativeOnDestroy; any callback
// racing that teardown (or arriving with a 0 handle from a failed create)
// must no-op instead of dereferencing null. Every entry point routes here.
#define JNI_APP_OR_RETURN(expr)                             \
  do {                                                      \
    auto* app_ = native(native_app);                        \
    if (app_ == nullptr) return;                            \
    expr;                                                   \
  } while (0)
#define JNI_APP_OR_RETURN_VALUE(val, expr)                  \
  do {                                                      \
    auto* app_ = native(native_app);                        \
    if (app_ == nullptr) return (val);                      \
    expr;                                                   \
  } while (0)

JavaVM* javaVm;

}  // anonymous namespace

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
  // Double-destroy (activity recreated, old callback) would delete a freed
  // pointer; delete nullptr is a defined no-op, so guard explicitly.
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

}  // extern "C"
