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
package com.google.cardboard;

import android.annotation.SuppressLint;
import android.content.Intent;
import android.content.res.AssetManager;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.net.wifi.WifiManager;
import android.opengl.GLSurfaceView;
import android.os.Build.VERSION;
import android.os.Build.VERSION_CODES;
import android.os.Bundle;
import android.os.PowerManager;
import android.provider.Settings;
import android.util.Log;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.WindowManager;
import android.widget.Toast;
import androidx.annotation.NonNull;
import androidx.appcompat.app.AppCompatActivity;
import com.google.cardboard.audio.AudioReceiver;
import com.google.cardboard.audio.MicCoordinator;
import com.google.cardboard.audio.MicStreamer;
import com.google.cardboard.camera.CameraController;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import com.google.cardboard.discovery.DiscoveryManager;
import com.google.cardboard.network.NetworkUtils;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.permissions.PermissionManager;
import com.google.cardboard.render.VrRenderer;
import com.google.cardboard.settings.AppSettings;
import com.google.cardboard.gamepad.GamepadSource;
import com.google.cardboard.settings.SettingsMenuController;
import com.google.cardboard.streaming.CameraStreamer;
import com.google.cardboard.telemetry.TelemetrySender;
import com.google.cardboard.ui.ImmersiveMode;
import com.google.cardboard.video.VideoManager;

@SuppressWarnings("deprecation")
public class VrActivity extends AppCompatActivity implements NativeBridge {

    static {
        System.loadLibrary("cardboard_jni");
    }

    private static final String TAG = VrActivity.class.getSimpleName();
    private static final DebugLog DBG = new DebugLog(TAG);

    private volatile long nativeApp;
    private GLSurfaceView glView;
    private VrRenderer vrRenderer;
    private PermissionManager permissionManager;
    private CameraController cameraController;
    private VideoManager videoManager;
    private AudioReceiver audioReceiver;
    private MicCoordinator micCoordinator;
    private DiscoveryManager discoveryManager;
    private PeerAddressResolver peerResolver;
    private AppSettings appSettings;
    private CameraStreamer cameraStreamer;
    private TelemetrySender telemetrySender;
    private GamepadSource gamepadSource;
    private PowerManager.WakeLock wakeLock;
    private WifiManager.WifiLock wifiLock;
    private SensorManager sensorManager;
    private Sensor proximitySensor;

    private boolean cameraPermissionDenied = false;
    private boolean sessionActive = false;

    private final SensorEventListener proximityListener =
            new SensorEventListener() {
                @Override
                public void onSensorChanged(SensorEvent event) {
                    if (event.sensor.getType() != Sensor.TYPE_PROXIMITY) {
                        return;
                    }
                    acquireWakeLock();
                }

                @Override
                public void onAccuracyChanged(Sensor sensor, int accuracy) {}
            };

    @SuppressLint("ClickableViewAccessibility")
    @Override
    public void onCreate(Bundle savedInstance) {
        super.onCreate(savedInstance);
        nativeApp = nativeOnCreate(getAssets());
        appSettings = new AppSettings(this);
        DebugLog.setGlobalEnabled(appSettings.isDebugLogging());
        DiagnosticsCollector.getInstance().setEnabled(appSettings.isDebugLogging());
        DBG.i("VrActivity created, debug=%b", appSettings.isDebugLogging());

        NetworkUtils.init(getApplicationContext());
        discoveryManager = new DiscoveryManager(appSettings);
        peerResolver = new PeerAddressResolver(
                appSettings::getPcIp, discoveryManager::shouldForceBroadcast);
        discoveryManager.setPeerAddressResolver(peerResolver);

        cameraStreamer = new CameraStreamer(appSettings);
        cameraStreamer.setPeerAddressResolver(peerResolver);

        telemetrySender = new TelemetrySender(this, appSettings);
        telemetrySender.setPeerAddressResolver(peerResolver);

        permissionManager = new PermissionManager(this);
        cameraController = new CameraController(this, this);
        cameraController.setFrameCallback(cameraStreamer);

        videoManager = new VideoManager(this, appSettings);
        videoManager.setTelemetrySender(telemetrySender);
        videoManager.setPeerAddressResolver(peerResolver);

        audioReceiver = new AudioReceiver(this, peerResolver, telemetrySender);
        micCoordinator = new MicCoordinator(
                new MicPermissionHost(),
                telemetrySender,
                listener -> new MicStreamer(peerResolver::resolveUnicastPeer, listener));
        telemetrySender.setControlListener(micCoordinator::onBridgeDesired);
        gamepadSource = new GamepadSource(telemetrySender);
        // The listener needs a context, so registration happens here rather
        // than inside the sender.
        gamepadSource.attach(this);

        Thread capProbe = new Thread(
                () -> {
                    int[] decoderCap = videoManager.queryDecoderCap();
                    discoveryManager.setDecoderCap(decoderCap[0], decoderCap[1]);
                    DBG.i("Decoder cap: %dx%d", decoderCap[0], decoderCap[1]);
                },
                "CbppDecoderCapProbe");
        capProbe.setDaemon(true);
        capProbe.start();

        videoManager.setReconnectAction(discoveryManager::pokeNow);
        videoManager.setReconfigureAction(
                () -> {
                    videoManager.reconfigureDecoder();
                    requestVideoKeyframe();
                    discoveryManager.requestKeyframe();
                });

        registerDiagnosticsSections();

        setContentView(R.layout.activity_vr);
        glView = findViewById(R.id.surface_view);
        glView.setEGLContextClientVersion(2);
        vrRenderer = new VrRenderer(
                this, cameraController, videoManager, permissionManager, cameraStreamer);
        glView.setRenderer(vrRenderer);
        glView.setRenderMode(GLSurfaceView.RENDERMODE_CONTINUOUSLY);
        glView.setOnTouchListener(
                (v, event) -> {
                    if (event.getAction() == MotionEvent.ACTION_DOWN) {
                        glView.queueEvent(this::onTriggerEvent);
                        return true;
                    }
                    return false;
                });

        ImmersiveMode.applySticky(getWindow());
        View decorView = getWindow().getDecorView();
        decorView.setOnSystemUiVisibilityChangeListener(
                visibility -> {
                    if ((visibility & View.SYSTEM_UI_FLAG_FULLSCREEN) == 0) {
                        ImmersiveMode.applySticky(getWindow());
                    }
                });

        WindowManager.LayoutParams layout = getWindow().getAttributes();
        layout.screenBrightness = 1.0f;
        getWindow().setAttributes(layout);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
    }

    private void registerDiagnosticsSections() {
        DiagnosticsCollector diag = DiagnosticsCollector.getInstance();
        diag.registerSection("native", this::buildNativeDiagnosticsJson);
        diag.registerSection("network", peerResolver::toDiagnosticsJson);
        diag.registerSection("discovery", discoveryManager::toDiagnosticsJson);
        diag.registerSection("video", videoManager::toDiagnosticsJson);
        diag.registerSection("audio", audioReceiver::toDiagnosticsJson);
        diag.registerSection("telemetry", telemetrySender::toDiagnosticsJson);
        diag.registerSection("camera", cameraController::toDiagnosticsJson);
        diag.registerSection("cameraStreamer", cameraStreamer::toDiagnosticsJson);
    }

    private void unregisterDiagnosticsSections() {
        DiagnosticsCollector diag = DiagnosticsCollector.getInstance();
        diag.unregisterSection("native");
        diag.unregisterSection("network");
        diag.unregisterSection("discovery");
        diag.unregisterSection("video");
        diag.unregisterSection("audio");
        diag.unregisterSection("telemetry");
        diag.unregisterSection("camera");
        diag.unregisterSection("cameraStreamer");
    }

    public String buildNativeDiagnosticsJson() {
        long[] c = getNativeDiagnosticsCounters();
        if (c == null || c.length < 19) {
            return "{}";
        }
        String mode = (c[7] != 0) ? "CAMERA_PASSTHROUGH" : "STEAMVR";
        return "{\"renderMode\":\"" + mode + "\""
                + ",\"glContextGeneration\":" + c[0]
                + ",\"modeSwitchCount\":" + c[1]
                + ",\"videoEyeDraws\":" + c[2]
                + ",\"cameraEyeDraws\":" + c[3]
                + ",\"glErrorCount\":" + c[4]
                + ",\"videoTextureId\":" + c[5]
                + ",\"cameraTextureId\":" + c[6]
                + ",\"videoActive\":" + (c[8] != 0)
                + ",\"videoFrameReady\":" + (c[9] != 0)
                + ",\"cameraFrameReady\":" + (c[10] != 0)
                + ",\"texturesIsolated\":" + (c[11] != 0)
                + ",\"udpDatagramsReceived\":" + c[12]
                + ",\"h264FramesCompleted\":" + c[13]
                + ",\"h264KeyframesCompleted\":" + c[14]
                + ",\"incompleteFramesDropped\":" + c[15]
                + ",\"corruptHeadersDropped\":" + c[16]
                + ",\"dependentPFramesSkipped\":" + c[17]
                + ",\"keyframeRequestsSent\":" + c[18] + "}";
    }

    @Override
    protected void onPause() {
        super.onPause();
        DBG.i("onPause");
        sessionActive = false;
        // Wait for the GL thread before invalidating renderer state or releasing
        // its camera/video resources. Otherwise an in-flight onDrawFrame can
        // interpret surfaceReady=false as a resume and rebuild them during
        // teardown, leaving Java camera state bound to the old EGLContext.
        glView.onPause();
        if (vrRenderer != null) {
            vrRenderer.onHostPaused();
        }
        onNativePause();
        micCoordinator.onPause();
        audioReceiver.stop();
        discoveryManager.stopDiscovery();
        gamepadSource.stop();
        telemetrySender.stop();

        if (sensorManager != null && proximitySensor != null) {
            sensorManager.unregisterListener(proximityListener, proximitySensor);
        }
        if (wakeLock != null && wakeLock.isHeld()) {
            wakeLock.release();
        }
        if (wifiLock != null && wifiLock.isHeld()) {
            wifiLock.release();
        }

        // Tear down CameraController before the standalone CameraStreamer.stop()
        // call so ImageReader listener detach and callback/sender thread joins
        // complete in the ordered 7-step shutdown before ImageReader.close().
        cameraController.onPause();
        cameraStreamer.stop();
        videoManager.onPause();
    }

    @Override
    protected void onResume() {
        super.onResume();
        resumeSessionFlow();
    }

    private void resumeSessionFlow() {
        DebugLog.setGlobalEnabled(appSettings.isDebugLogging());
        DiagnosticsCollector.getInstance().setEnabled(appSettings.isDebugLogging());
        DBG.i("resumeSessionFlow, debug=%b", appSettings.isDebugLogging());
        if (delayResumeUntilPermissionsGranted()) {
            return;
        }
        startSession();
    }

    /**
     * Starts streaming and resumes GLSurfaceView. GL texture allocation for both
     * video and camera runs strictly inside VrRenderer.onSurfaceCreated once an
     * EGLContext is current.
     */
    private void startSession() {
        if (sessionActive) {
            if (permissionManager != null && permissionManager.isCameraGranted() && vrRenderer != null) {
                vrRenderer.onCameraPermissionGranted(glView);
            }
            return;
        }
        sessionActive = true;

        onNativeResume();
        acquireWakeLock();
        acquireWifiLock();

        if (sensorManager == null) {
            sensorManager = (SensorManager) getSystemService(SENSOR_SERVICE);
        }
        if (sensorManager != null && proximitySensor == null) {
            proximitySensor = sensorManager.getDefaultSensor(Sensor.TYPE_PROXIMITY);
        }
        if (sensorManager != null && proximitySensor != null) {
            sensorManager.registerListener(
                    proximityListener, proximitySensor, SensorManager.SENSOR_DELAY_NORMAL);
        }

        discoveryManager.startDiscovery();
        videoManager.start();
        audioReceiver.start();
        telemetrySender.start();
        gamepadSource.start();
        micCoordinator.onResume();

        if (permissionManager != null && permissionManager.isCameraGranted()) {
            cameraStreamer.start();
        }

        glView.onResume();
        if (permissionManager != null && permissionManager.isCameraGranted() && vrRenderer != null) {
            vrRenderer.onCameraPermissionGranted(glView);
        }
    }

    @SuppressLint("WakelockTimeout")
    private void acquireWakeLock() {
        if (wakeLock == null) {
            PowerManager pm = (PowerManager) getSystemService(POWER_SERVICE);
            if (pm == null) {
                return;
            }
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, TAG);
            wakeLock.setReferenceCounted(false);
        }
        if (!wakeLock.isHeld()) {
            wakeLock.acquire();
        }
    }

    private void acquireWifiLock() {
        try {
            WifiManager wm = (WifiManager) getApplicationContext().getSystemService(WIFI_SERVICE);
            if (wm == null) {
                return;
            }
            if (wifiLock == null) {
                int lockMode = VERSION.SDK_INT >= VERSION_CODES.Q
                        ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                        : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
                wifiLock = wm.createWifiLock(lockMode, TAG);
                wifiLock.setReferenceCounted(false);
            }
            if (!wifiLock.isHeld()) {
                wifiLock.acquire();
            }
        } catch (Exception e) {
            Log.w(TAG, "WiFi lock acquisition failed: " + e.getMessage());
        }
    }

    private boolean delayResumeUntilPermissionsGranted() {
        if (VERSION.SDK_INT < VERSION_CODES.Q && !permissionManager.isReadExternalStorageGranted()) {
            permissionManager.requestReadExternalStorage();
            return true;
        }
        if (!permissionManager.isCameraGranted() && !cameraPermissionDenied) {
            permissionManager.requestCamera();
            return true;
        }
        return false;
    }

    /**
     * Gamepad key reports. Nothing else in the activity reads them, so a real
     * button press is consumed here; anything that is not a pad control falls
     * through to the normal handling.
     */
    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (gamepadSource != null && gamepadSource.onKeyEvent(event)) {
            return true;
        }
        return super.dispatchKeyEvent(event);
    }

    /** Analog stick, trigger and hat reports. */
    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent event) {
        if (gamepadSource != null && gamepadSource.onMotionEvent(event)) {
            return true;
        }
        return super.dispatchGenericMotionEvent(event);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        sessionActive = false;
        unregisterDiagnosticsSections();
        micCoordinator.shutdown();
        audioReceiver.stop();
        gamepadSource.stop();
        telemetrySender.stop();
        discoveryManager.stopDiscovery();
        cameraController.release();
        cameraStreamer.stop();
        long handle = nativeApp;
        nativeApp = 0;
        if (handle != 0) {
            nativeOnDestroy(handle);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            ImmersiveMode.applySticky(getWindow());
        }
    }

    public void closeSample(View view) {
        if (BuildConfig.DEBUG) {
            Log.d(TAG, "Leaving VR sample");
        }
        finish();
    }

    public void showSettings(View view) {
        new SettingsMenuController(view, this, appSettings).show();
    }

    @Override
    public void onRequestPermissionsResult(
            int requestCode, @NonNull String[] permissions, @NonNull int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == AppConstants.PERMISSIONS_REQUEST_CODE
                || requestCode == AppConstants.CAMERA_PERMISSIONS_REQUEST_CODE) {
            handlePermissionRequestResult(requestCode);
        } else if (requestCode == AppConstants.MIC_PERMISSIONS_REQUEST_CODE) {
            micCoordinator.onPermissionResult(permissionManager.isMicGranted());
        }
    }

    private final class MicPermissionHost implements MicCoordinator.PermissionHost {
        @Override
        public boolean isMicGranted() {
            return permissionManager.isMicGranted();
        }

        @Override
        public void requestMic() {
            permissionManager.requestMic();
        }

        @Override
        public boolean shouldShowMicRationale() {
            return permissionManager.shouldShowMicRationale();
        }

        @Override
        public void showMicNotice(int state) {
            int msg;
            if (state == MicCoordinator.STATE_BLOCKED) {
                msg = R.string.mic_permission_blocked;
            } else if (state == MicCoordinator.STATE_DENIED) {
                msg = R.string.mic_permission_denied;
            } else {
                msg = R.string.mic_capture_failed;
            }
            Toast.makeText(VrActivity.this, msg, Toast.LENGTH_LONG).show();
        }
    }

    private void handlePermissionRequestResult(int requestCode) {
        if (requestCode == AppConstants.PERMISSIONS_REQUEST_CODE) {
            if (!permissionManager.isReadExternalStorageGranted()) {
                Toast.makeText(this, R.string.read_storage_permission, Toast.LENGTH_LONG).show();
                if (!permissionManager.shouldShowStorageRationale()) {
                    launchPermissionsSettings();
                }
                finish();
            } else {
                resumeSessionFlow();
            }
        } else if (requestCode == AppConstants.CAMERA_PERMISSIONS_REQUEST_CODE) {
            if (permissionManager.isCameraGranted()) {
                Log.i(TAG, "Camera permission granted, starting session");
                startSession();
            } else {
                cameraPermissionDenied = true;
                Log.i(TAG, "Camera permission denied; starting session without passthrough");
                Toast.makeText(
                                this,
                                "Camera permission denied: passthrough disabled",
                                Toast.LENGTH_LONG)
                        .show();
                startSession();
            }
        }
    }

    private void launchPermissionsSettings() {
        Intent intent = new Intent();
        intent.setAction(Settings.ACTION_APPLICATION_DETAILS_SETTINGS);
        intent.setData(android.net.Uri.fromParts("package", getPackageName(), null));
        startActivity(intent);
    }

    public GLSurfaceView getGlView() {
        return glView;
    }

    public VrRenderer getVrRenderer() {
        return vrRenderer;
    }

    public VideoManager getVideoManager() {
        return videoManager;
    }

    public AudioReceiver getAudioReceiver() {
        return audioReceiver;
    }

    public CameraController getCameraController() {
        return cameraController;
    }

    public CameraStreamer getCameraStreamer() {
        return cameraStreamer;
    }

    public TelemetrySender getTelemetrySender() {
        return telemetrySender;
    }

    public DiscoveryManager getDiscoveryManager() {
        return discoveryManager;
    }

    public PeerAddressResolver getPeerAddressResolver() {
        return peerResolver;
    }

    private native long nativeOnCreate(AssetManager assetManager);
    private native void nativeOnDestroy(long nativeApp);
    private native void nativeOnSurfaceCreated(long nativeApp);
    private native void nativeOnDrawFrame(long nativeApp);
    private native void nativeOnTriggerEvent(long nativeApp);
    private native void nativeOnPause(long nativeApp);
    private native void nativeOnResume(long nativeApp);
    private native void nativeSetScreenParams(long nativeApp, int width, int height);
    private native void nativeSwitchViewer(long nativeApp);
    private native void nativeOnCameraTextureInitialized(
            long nativeApp, int textureId, int width, int height);
    private native int nativeCreateCameraTexture(long nativeApp);
    private native int nativeCreateVideoTexture(long nativeApp);
    private native void nativeSetVideoDecoder(long nativeApp, Object decoder);
    private native void nativeOnVideoActive(long nativeApp);
    private native void nativeSetVideoVMax(long nativeApp, float vMax);
    private native void nativeResetCameraTexture(long nativeApp);
    private native void nativeStartVideoReceiver(long nativeApp, int port);
    private native void nativeStopVideoReceiver(long nativeApp);
    private native void nativeSetPassthroughEnabled(long nativeApp, boolean enabled);
    private native boolean nativeIsPassthroughEnabled(long nativeApp);
    private native void nativeMarkCameraFrameReady(long nativeApp, boolean ready);
    private native void nativeMarkVideoFrameReady(long nativeApp, boolean ready);
    private native void nativeSetCameraTransformMatrix(long nativeApp, float[] matrix);
    private native void nativeSetVideoTransformMatrix(long nativeApp, float[] matrix);
    private native void nativeRequestVideoKeyframe(long nativeApp);
    private native String nativeGetVideoSenderIp(long nativeApp);
    private native long[] nativeGetDiagnosticsCounters(long nativeApp);

    @Override
    public void onSurfaceCreated() {
        nativeOnSurfaceCreated(nativeApp);
    }

    @Override
    public void onDrawFrame() {
        nativeOnDrawFrame(nativeApp);
    }

    @Override
    public void onTriggerEvent() {
        nativeOnTriggerEvent(nativeApp);
    }

    @Override
    public void onNativePause() {
        nativeOnPause(nativeApp);
    }

    @Override
    public void onNativeResume() {
        nativeOnResume(nativeApp);
    }

    @Override
    public void setScreenParams(int width, int height) {
        nativeSetScreenParams(nativeApp, width, height);
    }

    @Override
    public void switchViewer() {
        nativeSwitchViewer(nativeApp);
    }

    @Override
    public void onCameraTextureInitialized(int textureId, int width, int height) {
        nativeOnCameraTextureInitialized(nativeApp, textureId, width, height);
    }

    @Override
    public int createCameraTexture() {
        return nativeCreateCameraTexture(nativeApp);
    }

    @Override
    public int createVideoTexture() {
        return nativeCreateVideoTexture(nativeApp);
    }

    @Override
    public void setVideoDecoder(Object decoder) {
        nativeSetVideoDecoder(nativeApp, decoder);
    }

    @Override
    public void onVideoActive() {
        nativeOnVideoActive(nativeApp);
    }

    @Override
    public void setVideoVMax(float vMax) {
        nativeSetVideoVMax(nativeApp, vMax);
    }

    @Override
    public void resetCameraTexture() {
        nativeResetCameraTexture(nativeApp);
    }

    @Override
    public void startVideoReceiver(int port) {
        nativeStartVideoReceiver(nativeApp, port);
    }

    @Override
    public void stopVideoReceiver() {
        nativeStopVideoReceiver(nativeApp);
    }

    @Override
    public void setPassthroughEnabled(boolean enabled) {
        nativeSetPassthroughEnabled(nativeApp, enabled);
    }

    @Override
    public boolean isPassthroughEnabled() {
        return nativeIsPassthroughEnabled(nativeApp);
    }

    @Override
    public void markCameraFrameReady(boolean ready) {
        nativeMarkCameraFrameReady(nativeApp, ready);
    }

    @Override
    public void markVideoFrameReady(boolean ready) {
        nativeMarkVideoFrameReady(nativeApp, ready);
    }

    @Override
    public void setCameraTransformMatrix(float[] matrix16) {
        nativeSetCameraTransformMatrix(nativeApp, matrix16);
    }

    @Override
    public void setVideoTransformMatrix(float[] matrix16) {
        nativeSetVideoTransformMatrix(nativeApp, matrix16);
    }

    @Override
    public void requestVideoKeyframe() {
        nativeRequestVideoKeyframe(nativeApp);
    }

    @Override
    public String getVideoSenderIp() {
        return nativeGetVideoSenderIp(nativeApp);
    }

    @Override
    public long[] getNativeDiagnosticsCounters() {
        return nativeGetDiagnosticsCounters(nativeApp);
    }
}
