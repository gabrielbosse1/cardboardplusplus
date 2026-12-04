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

// Phone microphone encoder: 48 kHz mono, 20 ms frames, VOIP application
// (matches the Bridge uplink decoder in audio/uplink.rs).
extern "C" JNIEXPORT jlong JNICALL
Java_com_google_cardboard_audio_MicStreamer_nativeCreateEncoder(JNIEnv*, jclass, jint bitrate) {
    int error = OPUS_OK;
    OpusEncoder* encoder = opus_encoder_create(48000, 1, OPUS_APPLICATION_VOIP, &error);
    if (error != OPUS_OK || !encoder) return 0;
    opus_encoder_ctl(encoder, OPUS_SET_BITRATE(bitrate));
    opus_encoder_ctl(encoder, OPUS_SET_COMPLEXITY(5));
    opus_encoder_ctl(encoder, OPUS_SET_SIGNAL(OPUS_SIGNAL_VOICE));
    // In-band FEC lets the Bridge recover single losses on Wi-Fi.
    opus_encoder_ctl(encoder, OPUS_SET_INBAND_FEC(1));
    opus_encoder_ctl(encoder, OPUS_SET_PACKET_LOSS_PERC(5));
    return reinterpret_cast<jlong>(encoder);
}
extern "C" JNIEXPORT void JNICALL
Java_com_google_cardboard_audio_MicStreamer_nativeDestroyEncoder(JNIEnv*, jclass, jlong ptr) {
    if (ptr) opus_encoder_destroy(reinterpret_cast<OpusEncoder*>(ptr));
}
extern "C" JNIEXPORT jint JNICALL
Java_com_google_cardboard_audio_MicStreamer_nativeEncode(JNIEnv* env, jclass, jlong ptr,
                                                         jshortArray input, jbyteArray output) {
    if (!ptr || !input || !output || env->GetArrayLength(input) < 960) return OPUS_BAD_ARG;
    jint capacity = env->GetArrayLength(output);
    if (capacity < 1) return OPUS_BAD_ARG;
    jshort pcm[960];
    env->GetShortArrayRegion(input, 0, 960, pcm);
    unsigned char packet[1275];
    int max = capacity < 1275 ? capacity : 1275;
    int n = opus_encode(reinterpret_cast<OpusEncoder*>(ptr), pcm, 960, packet, max);
    if (n > 0) env->SetByteArrayRegion(output, 0, n, reinterpret_cast<jbyte*>(packet));
    return n;
}
