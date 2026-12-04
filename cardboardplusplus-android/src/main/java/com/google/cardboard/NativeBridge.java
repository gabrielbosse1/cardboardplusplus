package com.google.cardboard;

/**
 * JNI boundary implemented by VrActivity for GL, camera, video, and diagnostics callers.
 */
public interface NativeBridge {
    void onSurfaceCreated();
    void onDrawFrame();
    void onTriggerEvent();
    void onNativePause();
    void onNativeResume();
    void setScreenParams(int width, int height);
    void switchViewer();

    void onCameraTextureInitialized(int textureId, int width, int height);
    int createCameraTexture();
    void resetCameraTexture();

    int createVideoTexture();
    void setVideoDecoder(Object decoder);
    void onVideoActive();
    void setVideoVMax(float vMax);
    void startVideoReceiver(int port);
    void stopVideoReceiver();
    void requestVideoKeyframe();

    void setPassthroughEnabled(boolean enabled);
    boolean isPassthroughEnabled();

    void markCameraFrameReady(boolean ready);
    void markVideoFrameReady(boolean ready);

    void setCameraTransformMatrix(float[] matrix16);
    void setVideoTransformMatrix(float[] matrix16);

    String getVideoSenderIp();
    long[] getNativeDiagnosticsCounters();
}
