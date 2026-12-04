package com.google.cardboard.render;

import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.opengl.GLSurfaceView;
import com.google.cardboard.NativeBridge;
import com.google.cardboard.camera.CameraController;
import com.google.cardboard.permissions.PermissionManager;
import com.google.cardboard.streaming.CameraStreamer;
import com.google.cardboard.video.VideoManager;
import javax.microedition.khronos.egl.EGLConfig;
import javax.microedition.khronos.opengles.GL10;

/**
 * Authoritative OpenGL ES thread lifecycle owner. Allocates video and camera
 * OES textures strictly inside an active EGLContext and enforces per-frame
 * mode isolation between SteamVR video rendering and camera passthrough.
 */
public class VrRenderer implements GLSurfaceView.Renderer {

    private static final String TAG = VrRenderer.class.getSimpleName();

    private final NativeBridge bridge;
    private final CameraController cameraController;
    private final VideoManager videoManager;
    private final PermissionManager permissionManager;
    private final CameraStreamer cameraStreamer;
    private final FpsCounter fpsCounter = new FpsCounter(TAG);

    private volatile boolean surfaceReady = false;

    public VrRenderer(
            NativeBridge bridge,
            CameraController cameraController,
            VideoManager videoManager,
            PermissionManager permissionManager) {
        this(bridge, cameraController, videoManager, permissionManager, null);
    }

    public VrRenderer(
            NativeBridge bridge,
            CameraController cameraController,
            VideoManager videoManager,
            PermissionManager permissionManager,
            CameraStreamer cameraStreamer) {
        this.bridge = bridge;
        this.cameraController = cameraController;
        this.videoManager = videoManager;
        this.permissionManager = permissionManager;
        this.cameraStreamer = cameraStreamer;
    }

    @Override
    public void onSurfaceCreated(GL10 gl10, EGLConfig eglConfig) {
        bridge.onSurfaceCreated();
        videoManager.onSurfaceCreated();
        videoManager.start();
        surfaceReady = true;

        if (permissionManager != null && permissionManager.isCameraGranted()) {
            ensureCameraPipelineOnGlThread();
        }
    }

    public void ensureCameraPipelineOnGlThread() {
        if (!surfaceReady || (permissionManager != null && !permissionManager.isCameraGranted())) {
            return;
        }
        if (!cameraController.isTexturePassed()) {
            int textureId = bridge.createCameraTexture();
            if (textureId <= 0) {
                return;
            }
            cameraController.ensureCameraTexture(textureId);
        }
        if (cameraStreamer != null) {
            cameraController.setFrameCallback(cameraStreamer);
            cameraStreamer.start();
        }
        cameraController.openCamera();
    }

    public void onCameraPermissionGranted(GLSurfaceView glView) {
        if (glView != null && surfaceReady) {
            glView.queueEvent(this::ensureCameraPipelineOnGlThread);
        }
    }

    public void onHostPaused() {
        surfaceReady = false;
    }

    public boolean isSurfaceReady() {
        return surfaceReady;
    }

    @Override
    public void onSurfaceChanged(GL10 gl10, int width, int height) {
        bridge.setScreenParams(width, height);
    }

    @Override
    public void onDrawFrame(GL10 gl10) {
        if (!surfaceReady) {
            surfaceReady = true;
            if (!videoManager.isSurfaceReady()) {
                videoManager.onSurfaceCreated();
            }
            videoManager.start();
            if (permissionManager != null && permissionManager.isCameraGranted()) {
                ensureCameraPipelineOnGlThread();
            }
        }
        fpsCounter.onFrameRendered();
        boolean passthrough = bridge.isPassthroughEnabled();
        if (passthrough) {
            cameraController.updateCameraTexture();
            videoManager.drainWithoutRender();
        } else {
            cameraController.drainPreviewWithoutDisplay();
            videoManager.updateTexture();
        }
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, 0);
        bridge.onDrawFrame();
    }
}
