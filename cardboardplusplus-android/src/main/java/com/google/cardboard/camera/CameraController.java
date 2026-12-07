package com.google.cardboard.camera;

import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.ImageFormat;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.util.Range;
import android.util.Size;
import android.view.Surface;
import com.google.cardboard.NativeBridge;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import java.util.ArrayList;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Manages the Camera2 preview OES SurfaceTexture and YUV_420_888 ImageReader
 * session, selecting a 30 fps target cadence for hand-tracking capture and
 * keeping preview OES texture state isolated from the SteamVR video pipeline.
 */
public class CameraController {

    private static final String TAG = CameraController.class.getSimpleName();
    private static final DebugLog DBG = new DebugLog(TAG);
    private static final int TARGET_TRACKING_FPS = 30;
    private static final int IMAGE_READER_MAX_IMAGES = 3;
    private static final long CALLBACK_JOIN_TIMEOUT_MS = 3_000L;

    public interface FrameCallback {
        boolean onFrame(Image image);

        /** Step 1 notification invoked before listener detach so new frames exit early. */
        default void onCaptureStopping() {}

        /** Camera2 intrinsics mapped to the exact downscaled JPEG geometry. */
        default void onCameraIntrinsics(int width, int height, float fx, float fy, float cx, float cy, float skew) {}
        default void onCameraIntrinsicsUnavailable() {}

        /**
         * Steps 3-6 hook: cancels queued work, joins consumer threads, finishes
         * in-flight {@code Plane}/DirectByteBuffer reads, and closes pending
         * {@code Image} objects.
         *
         * @return {@code true} only when all consumer threads and buffer reads are
         *     idle so {@link ImageReader#close()} may execute safely.
         */
        default boolean stopAndAwaitIdle() {
            return true;
        }
    }

    private final Context context;
    private final NativeBridge bridge;
    /**
     * Lock ordering (outer to inner): {@code lifecycleLock -> cameraLock}, and
     * {@code lifecycleLock -> FrameCallback (CameraStreamer)}. {@code cameraLock}
     * is a leaf lock never held across thread joins or close calls.
     */
    private final Object lifecycleLock = new Object();
    private final Object cameraLock = new Object();
    private final CameraTeardownCoordinator teardownCoordinator = new CameraTeardownCoordinator();
    private final AtomicBoolean stoppingCapture = new AtomicBoolean(false);

    private CameraManager cameraManager;
    private CameraDevice cameraDevice;
    private CameraCaptureSession captureSession;
    private volatile SurfaceTexture cameraSurfaceTexture;
    private volatile Surface cameraSurface;
    private ImageReader imageReader;
    private HandlerThread cameraThread;
    private Handler cameraHandler;

    private volatile boolean cameraInitialized = false;
    private volatile boolean cameraTexturePassed = false;
    private volatile int activeCameraTextureId = 0;
    private volatile FrameCallback frameCallback;

    private int cameraWidth = AppConstants.DEFAULT_CAMERA_WIDTH;
    private int cameraHeight = AppConstants.DEFAULT_CAMERA_HEIGHT;
    private int streamWidth = AppConstants.CAMERA_STREAM_WIDTH;
    private int streamHeight = AppConstants.CAMERA_STREAM_HEIGHT;

    private final AtomicInteger previewFramesAvailable = new AtomicInteger(0);
    private final float[] transformMatrix = new float[16];
    private final AtomicLong passthroughLatchedFrames = new AtomicLong();
    private final AtomicLong backgroundPreviewDrains = new AtomicLong();

    public CameraController(Context context, NativeBridge bridge) {
        this.context = context;
        this.bridge = bridge;
    }

    public boolean isTexturePassed() {
        return cameraTexturePassed;
    }

    public int getActiveCameraTextureId() {
        return activeCameraTextureId;
    }

    public void setFrameCallback(FrameCallback callback) {
        this.frameCallback = callback;
    }

    public void ensureCameraTexture(int textureId) {
        if (textureId <= 0) {
            Log.e(TAG, "Rejected invalid camera GL texture id=" + textureId);
            return;
        }
        if (cameraSurfaceTexture == null) {
            SurfaceTexture st = new SurfaceTexture(textureId);
            st.setDefaultBufferSize(cameraWidth, cameraHeight);
            st.setOnFrameAvailableListener(tex -> previewFramesAvailable.incrementAndGet());
            cameraSurfaceTexture = st;
            cameraSurface = new Surface(st);
            activeCameraTextureId = textureId;
            cameraTexturePassed = true;
            bridge.markCameraFrameReady(false);
            bridge.onCameraTextureInitialized(textureId, cameraWidth, cameraHeight);
            DiagnosticsCollector.getInstance().recordEvent(
                    "camera", "gl_texture_bound", "texId=" + textureId);
            DBG.i("Camera texture created: %d", textureId);
        }
    }

    /**
     * Updates the camera OES texture and transform matrix on the GL thread when
     * camera passthrough mode is active.
     */
    public void updateCameraTexture() {
        SurfaceTexture st = cameraSurfaceTexture;
        if (st == null || !cameraTexturePassed) {
            return;
        }
        try {
            if (previewFramesAvailable.getAndSet(0) > 0) {
                st.updateTexImage();
                st.getTransformMatrix(transformMatrix);
                bridge.setCameraTransformMatrix(transformMatrix);
                bridge.markCameraFrameReady(true);
                passthroughLatchedFrames.incrementAndGet();
            }
        } catch (RuntimeException e) {
            DBG.w("Camera updateTexImage failed: " + e.getMessage());
        }
    }

    /**
     * Drains queued Camera2 preview buffers on the GL thread while SteamVR mode
     * is active so the Camera2 session continues delivering ImageReader frames
     * for hand tracking without displaying camera pixels.
     */
    public void drainPreviewWithoutDisplay() {
        SurfaceTexture st = cameraSurfaceTexture;
        if (st == null || !cameraTexturePassed) {
            return;
        }
        try {
            if (previewFramesAvailable.getAndSet(0) > 0) {
                st.updateTexImage();
                backgroundPreviewDrains.incrementAndGet();
            }
        } catch (RuntimeException ignored) {
        }
    }

    static Range<Integer> chooseTargetFpsRange(Range<Integer>[] ranges) {
        if (ranges == null || ranges.length == 0) {
            return null;
        }
        Range<Integer> best30 = null;
        for (Range<Integer> r : ranges) {
            if (r.getUpper() == TARGET_TRACKING_FPS) {
                if (best30 == null || r.getLower() > best30.getLower()) {
                    best30 = r;
                }
            }
        }
        if (best30 != null) {
            return best30;
        }
        Range<Integer> lowestCovering30 = null;
        for (Range<Integer> r : ranges) {
            if (r.getUpper() >= TARGET_TRACKING_FPS) {
                if (lowestCovering30 == null
                        || r.getUpper() < lowestCovering30.getUpper()
                        || (r.getUpper().equals(lowestCovering30.getUpper())
                                && r.getLower() > lowestCovering30.getLower())) {
                    lowestCovering30 = r;
                }
            }
        }
        if (lowestCovering30 != null) {
            return lowestCovering30;
        }
        Range<Integer> fallback = ranges[0];
        for (Range<Integer> r : ranges) {
            if (r.getUpper() > fallback.getUpper()) {
                fallback = r;
            }
        }
        return fallback;
    }

    @SuppressLint("MissingPermission")
    public void openCamera() {
        synchronized (lifecycleLock) {
            teardownCoordinator.retryDeferred(CALLBACK_JOIN_TIMEOUT_MS);
            synchronized (cameraLock) {
                if (cameraInitialized || cameraThread != null) {
                    return;
                }
            }
            cameraManager = (CameraManager) context.getSystemService(Context.CAMERA_SERVICE);
            if (cameraManager == null) {
                Log.w(TAG, "CameraManager not available");
                return;
            }
            try {
                String backCameraId = CameraUtils.findBackCameraId(cameraManager);
                if (backCameraId == null) {
                    Log.w(TAG, "No back camera found");
                    return;
                }
                CameraCharacteristics characteristics =
                        cameraManager.getCameraCharacteristics(backCameraId);
                android.hardware.camera2.params.StreamConfigurationMap map =
                        characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
                Size chosen = CameraUtils.chooseOutputSize(
                        map, AppConstants.MIN_CAMERA_WIDTH, AppConstants.MIN_CAMERA_HEIGHT);
                cameraWidth = chosen.getWidth();
                cameraHeight = chosen.getHeight();
                Size yuvChosen = CameraUtils.chooseYuvOutputSize(
                        map, AppConstants.CAMERA_STREAM_WIDTH, AppConstants.CAMERA_STREAM_HEIGHT);
                streamWidth = yuvChosen.getWidth();
                streamHeight = yuvChosen.getHeight();
                FrameCallback frameCb = frameCallback;
                float[] k = CameraUtils.intrinsicsForStreamAndJpeg(characteristics,
                        streamWidth, streamHeight, AppConstants.CAMERA_STREAM_WIDTH,
                        AppConstants.CAMERA_STREAM_HEIGHT);
                if (frameCb != null && k != null) {
                    int outW = Math.min(streamWidth, AppConstants.CAMERA_STREAM_WIDTH) & ~1;
                    int outH = Math.min(streamHeight, AppConstants.CAMERA_STREAM_HEIGHT) & ~1;
                    frameCb.onCameraIntrinsics(outW, outH, k[0], k[1], k[2], k[3], k[4]);
                } else if (frameCb != null) {
                    frameCb.onCameraIntrinsicsUnavailable();
                }

                SurfaceTexture st = cameraSurfaceTexture;
                if (st != null) {
                    st.setDefaultBufferSize(cameraWidth, cameraHeight);
                }

                Handler handler;
                synchronized (cameraLock) {
                    if (cameraInitialized || cameraThread != null) {
                        return;
                    }
                    stoppingCapture.set(false);
                    cameraThread = new HandlerThread("CameraThread");
                    cameraThread.start();
                    cameraHandler = new Handler(cameraThread.getLooper());
                    handler = cameraHandler;
                }
                cameraManager.openCamera(backCameraId, new CameraDeviceCallback(), handler);
                Log.i(TAG, "Camera opening, preview=" + cameraWidth + "x" + cameraHeight
                        + " yuv=" + streamWidth + "x" + streamHeight);
            } catch (Exception e) {
                Log.w(TAG, "Could not open camera: " + e.getMessage());
                stopCameraThreadLocked();
            }
        }
    }

    /**
     * Acquires the newest queued image without closing images that earlier
     * acquisitions handed to an asynchronous consumer: acquireLatestImage
     * closes every open image except the one it returns, including images a
     * consumer is still reading.
     */
    public static Image acquireLatestPreservingInFlight(ImageReader reader) {
        Image newest;
        try {
            newest = reader.acquireNextImage();
        } catch (IllegalStateException ignored) {
            return null;
        }
        if (newest == null) {
            return null;
        }
        try {
            Image next;
            while ((next = reader.acquireNextImage()) != null) {
                newest.close();
                newest = next;
            }
        } catch (IllegalStateException ignored) {
            // Every reader slot is held; the newest image acquired so far wins.
        }
        return newest;
    }

    private void createCaptureSession() {
        Surface previewSurf = cameraSurface;
        if (cameraDevice == null || previewSurf == null || !previewSurf.isValid()) {
            return;
        }
        try {
            final ImageReader sessionReader = ImageReader.newInstance(
                    streamWidth, streamHeight, ImageFormat.YUV_420_888, IMAGE_READER_MAX_IMAGES);
            imageReader = sessionReader;
            sessionReader.setOnImageAvailableListener(
                    reader -> {
                        FrameCallback cb;
                        synchronized (cameraLock) {
                            if (stoppingCapture.get() || reader != imageReader) {
                                return;
                            }
                            cb = frameCallback;
                        }
                        Image image = null;
                        boolean taken = false;
                        try {
                            image = acquireLatestPreservingInFlight(reader);
                            if (image == null) {
                                return;
                            }
                            synchronized (cameraLock) {
                                if (stoppingCapture.get() || reader != imageReader) {
                                    return;
                                }
                            }
                            if (cb != null) {
                                taken = cb.onFrame(image);
                            }
                        } catch (RuntimeException ex) {
                            DBG.w("ImageReader acquire error: " + ex.getMessage());
                        } finally {
                            if (!taken && image != null) {
                                try {
                                    image.close();
                                } catch (RuntimeException ignored) {
                                }
                            }
                        }
                    },
                    cameraHandler);

            final CaptureRequest.Builder captureRequestBuilder =
                    cameraDevice.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            captureRequestBuilder.addTarget(previewSurf);
            captureRequestBuilder.addTarget(imageReader.getSurface());

            try {
                CameraCharacteristics chars =
                        cameraManager.getCameraCharacteristics(cameraDevice.getId());
                Range<Integer>[] ranges =
                        chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES);
                Range<Integer> best = chooseTargetFpsRange(ranges);
                if (best != null) {
                    captureRequestBuilder.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, best);
                    Log.i(TAG, "Camera AE target FPS range: " + best);
                }
            } catch (Exception e) {
                Log.w(TAG, "FPS range selection skipped: " + e.getMessage());
            }

            ArrayList<Surface> outputs = new ArrayList<>(2);
            outputs.add(previewSurf);
            outputs.add(imageReader.getSurface());
            cameraDevice.createCaptureSession(
                    outputs, new PreviewSessionCallback(captureRequestBuilder), cameraHandler);
        } catch (Exception e) {
            Log.w(TAG, "Failed to create capture session: " + e.getMessage());
        }
    }

    public void onPause() {
        bridge.resetCameraTexture();
        teardownInternal();
    }

    public void release() {
        teardownInternal();
    }

    /**
     * Executes the 7-step {@link ImageReader} shutdown protocol for callers that
     * manage an {@link ImageReader} and callback {@link HandlerThread} directly.
     *
     * @return {@code true} if all threads and in-flight buffer reads exited and
     *     {@code reader} was closed; {@code false} if a timeout deferred
     *     {@link ImageReader#close()}.
     */
    public static boolean shutdownImageReaderPipeline(
            ImageReader reader,
            Handler callbackHandler,
            HandlerThread callbackThread,
            FrameCallback consumer,
            AtomicBoolean stoppingGate) {
        CameraTeardownCoordinator oneShot = new CameraTeardownCoordinator();
        return runAndroidTeardown(
                oneShot, stoppingGate, null, null, reader, callbackHandler, callbackThread, consumer);
    }

    private static boolean runAndroidTeardown(
            CameraTeardownCoordinator coordinator,
            AtomicBoolean stoppingGate,
            CameraCaptureSession sessionToClose,
            CameraDevice deviceToClose,
            ImageReader readerToClose,
            Handler handlerToCancel,
            HandlerThread threadToJoin,
            FrameCallback consumer) {
        CameraTeardownCoordinator.ProducerHandle producer =
                (sessionToClose == null && deviceToClose == null)
                        ? null
                        : () -> {
                            if (sessionToClose != null) {
                                try {
                                    sessionToClose.close();
                                } catch (Exception ignored) {
                                }
                            }
                            if (deviceToClose != null) {
                                try {
                                    deviceToClose.close();
                                } catch (Exception ignored) {
                                }
                            }
                        };
        CameraTeardownCoordinator.ReaderHandle readerHandle =
                readerToClose == null
                        ? null
                        : new CameraTeardownCoordinator.ReaderHandle() {
                            @Override
                            public void detachListener() {
                                try {
                                    readerToClose.setOnImageAvailableListener(null, null);
                                } catch (Exception ignored) {
                                }
                            }

                            @Override
                            public void closeReader() {
                                try {
                                    readerToClose.close();
                                } catch (Exception ignored) {
                                }
                            }
                        };
        CameraTeardownCoordinator.CallbackThreadHandle threadHandle =
                threadToJoin == null
                        ? null
                        : new CameraTeardownCoordinator.CallbackThreadHandle() {
                            @Override
                            public void cancelPendingTasks() {
                                if (handlerToCancel != null) {
                                    handlerToCancel.removeCallbacksAndMessages(null);
                                }
                            }

                            @Override
                            public void requestQuitSafely() {
                                threadToJoin.quitSafely();
                            }

                            @Override
                            public void requestQuitImmediate() {
                                threadToJoin.quit();
                            }

                            @Override
                            public boolean joinBounded(long timeoutMs) throws InterruptedException {
                                threadToJoin.join(timeoutMs);
                                return !threadToJoin.isAlive();
                            }

                            @Override
                            public boolean isAlive() {
                                return threadToJoin.isAlive();
                            }

                            @Override
                            public boolean isCurrentThread() {
                                return Thread.currentThread() == threadToJoin;
                            }
                        };
        CameraTeardownCoordinator.ConsumerHandle consumerHandle =
                consumer == null
                        ? null
                        : new CameraTeardownCoordinator.ConsumerHandle() {
                            @Override
                            public void onCaptureStopping() {
                                consumer.onCaptureStopping();
                            }

                            @Override
                            public boolean stopAndAwaitIdle() {
                                return consumer.stopAndAwaitIdle();
                            }
                        };
        return coordinator.teardown(
                stoppingGate,
                producer,
                readerHandle,
                threadHandle,
                consumerHandle,
                CALLBACK_JOIN_TIMEOUT_MS);
    }

    private void teardownInternal() {
        synchronized (lifecycleLock) {
            final CameraCaptureSession sessionToClose;
            final CameraDevice deviceToClose;
            final ImageReader readerToClose;
            final HandlerThread threadToJoin;
            final Handler handlerToCancel;
            final FrameCallback cb;
            synchronized (cameraLock) {
                stoppingCapture.set(true);
                cameraInitialized = false;
                sessionToClose = captureSession;
                captureSession = null;
                deviceToClose = cameraDevice;
                cameraDevice = null;
                readerToClose = imageReader;
                imageReader = null;
                threadToJoin = cameraThread;
                cameraThread = null;
                handlerToCancel = cameraHandler;
                cameraHandler = null;
                cb = frameCallback;
            }

            boolean closedCleanly =
                    runAndroidTeardown(
                            teardownCoordinator,
                            stoppingCapture,
                            sessionToClose,
                            deviceToClose,
                            readerToClose,
                            handlerToCancel,
                            threadToJoin,
                            cb);
            if (!closedCleanly) {
                Log.w(TAG, "Camera teardown timed out waiting for callback/sender idle;"
                        + " ImageReader close deferred until retry");
            }

            Surface surf = cameraSurface;
            cameraSurface = null;
            if (surf != null) {
                try {
                    surf.release();
                } catch (Exception ignored) {
                }
            }
            SurfaceTexture st = cameraSurfaceTexture;
            cameraSurfaceTexture = null;
            if (st != null) {
                try {
                    st.setOnFrameAvailableListener(null);
                    st.release();
                } catch (Exception ignored) {
                }
            }
            previewFramesAvailable.set(0);
            activeCameraTextureId = 0;
            cameraTexturePassed = false;
        }
    }

    private void stopCameraThreadLocked() {
        final HandlerThread threadToStop;
        final Handler handlerToCancel;
        synchronized (cameraLock) {
            stoppingCapture.set(true);
            threadToStop = cameraThread;
            cameraThread = null;
            handlerToCancel = cameraHandler;
            cameraHandler = null;
            cameraInitialized = false;
        }
        if (handlerToCancel != null) {
            handlerToCancel.removeCallbacksAndMessages(null);
        }
        if (threadToStop != null) {
            threadToStop.quitSafely();
            if (Thread.currentThread() != threadToStop) {
                try {
                    threadToStop.join(CALLBACK_JOIN_TIMEOUT_MS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
        }
    }

    private final class CameraDeviceCallback extends CameraDevice.StateCallback {
        @Override
        public void onOpened(CameraDevice camera) {
            synchronized (cameraLock) {
                if (!stoppingCapture.get() && !cameraInitialized && cameraThread != null) {
                    cameraDevice = camera;
                    try {
                        createCaptureSession();
                        cameraInitialized = true;
                    } catch (Exception e) {
                        Log.w(TAG, "Session setup failed: " + e.getMessage());
                        camera.close();
                        cameraDevice = null;
                    }
                } else {
                    camera.close();
                }
            }
        }

        @Override
        public void onDisconnected(CameraDevice camera) {
            synchronized (cameraLock) {
                camera.close();
                if (cameraDevice == camera) {
                    cameraDevice = null;
                    cameraInitialized = false;
                }
            }
        }

        @Override
        public void onError(CameraDevice camera, int error) {
            synchronized (cameraLock) {
                camera.close();
                if (cameraDevice == camera) {
                    cameraDevice = null;
                    cameraInitialized = false;
                }
            }
        }
    }

    private final class PreviewSessionCallback extends CameraCaptureSession.StateCallback {
        private final CaptureRequest.Builder captureRequestBuilder;

        PreviewSessionCallback(CaptureRequest.Builder captureRequestBuilder) {
            this.captureRequestBuilder = captureRequestBuilder;
        }

        @Override
        public void onConfigured(CameraCaptureSession session) {
            Handler handler;
            synchronized (cameraLock) {
                if (!cameraInitialized || cameraDevice == null || cameraHandler == null) {
                    session.close();
                    return;
                }
                captureSession = session;
                handler = cameraHandler;
            }
            try {
                captureRequestBuilder.set(
                        CaptureRequest.CONTROL_AF_MODE,
                        CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                captureRequestBuilder.set(
                        CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON);
                session.setRepeatingRequest(captureRequestBuilder.build(), null, handler);
            } catch (Exception e) {
                Log.w(TAG, "Failed to start repeating camera request: " + e.getMessage());
            }
        }

        @Override
        public void onConfigureFailed(CameraCaptureSession session) {
            Log.w(TAG, "Camera capture session configuration failed");
        }
    }

    public String toDiagnosticsJson() {
        return "{\"initialized\":" + cameraInitialized
                + ",\"texturePassed\":" + cameraTexturePassed
                + ",\"cameraTextureId\":" + activeCameraTextureId
                + ",\"previewSize\":\"" + cameraWidth + "x" + cameraHeight + "\""
                + ",\"yuvSize\":\"" + streamWidth + "x" + streamHeight + "\""
                + ",\"passthroughLatchedFrames\":" + passthroughLatchedFrames.get()
                + ",\"backgroundPreviewDrains\":" + backgroundPreviewDrains.get() + "}";
    }
}
