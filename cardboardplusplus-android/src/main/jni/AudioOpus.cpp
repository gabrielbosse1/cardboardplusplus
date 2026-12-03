// JNI wrapper around the same bundled libopus used by the Bridge.
#include <jni.h>
#include <cstdint>
#include "opus.h"

extern "C" JNIEXPORT jlong JNICALL
Java_com_google_cardboard_audio_AudioReceiver_nativeCreate(JNIEnv*, jclass) {
    int error = OPUS_OK;
    OpusDecoder* decoder = opus_decoder_create(48000, 2, &error);
    return error == OPUS_OK ? reinterpret_cast<jlong>(decoder) : 0;
}
extern "C" JNIEXPORT void JNICALL
Java_com_google_cardboard_audio_AudioReceiver_nativeDestroy(JNIEnv*, jclass, jlong ptr) {
    if (ptr) opus_decoder_destroy(reinterpret_cast<OpusDecoder*>(ptr));
}
extern "C" JNIEXPORT jint JNICALL
Java_com_google_cardboard_audio_AudioReceiver_nativeDecode(JNIEnv* env, jclass, jlong ptr,
                                                            jbyteArray input, jshortArray output) {
    if (!ptr || !output || env->GetArrayLength(output) < 1920) return OPUS_BAD_ARG;
    jbyte* bytes = input ? env->GetByteArrayElements(input, nullptr) : nullptr;
    if (input && !bytes) return OPUS_ALLOC_FAIL;
    jshort pcm[1920];
    int count = opus_decode(reinterpret_cast<OpusDecoder*>(ptr),
            reinterpret_cast<const unsigned char*>(bytes), input ? env->GetArrayLength(input) : 0,
            pcm, 960, 0);
    if (input) env->ReleaseByteArrayElements(input, bytes, JNI_ABORT);
    if (count > 0) env->SetShortArrayRegion(output, 0, count * 2, pcm);
    return count;
}
