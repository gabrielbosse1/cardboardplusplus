package com.google.cardboard.streaming;

import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.graphics.YuvImage;
import android.media.Image;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.util.Log;
import com.google.cardboard.camera.CameraController;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsRedactor;
import com.google.cardboard.diagnostics.RollingLatencyTracker;
import com.google.cardboard.network.NetworkUtils;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.settings.AppSettings;
import com.google.cardboard.telemetry.TelemetrySender;
import java.nio.ByteOrder;
import java.io.ByteArrayOutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Downscales Camera2 YUV_420_888 frames to 256x192 NV21, releases the Camera2
 * Image buffer immediately prior to JPEG compression, and transmits framed
 * [u16 BE seq][JPEG] datagrams on UDP 42072 with latest-frame-wins scheduling.
 *
 * <p>Lock ordering (outer to inner, delegated to {@link ImageStreamLifecycle}):
 * {@code lifecycleLock -> inFlightImageLock -> stateLock}, with {@code transportLock}
 * as an independent leaf lock guarding socket/target publication.
 */
public class CameraStreamer implements CameraController.FrameCallback {

    private static final String TAG = CameraStreamer.class.getSimpleName();
    private static final DebugLog DBG = new DebugLog(TAG);
    private static final int JPEG_QUALITY = AppConstants.CAMERA_JPEG_QUALITY;
    private static final int TARGET_W = AppConstants.CAMERA_STREAM_WIDTH;
    private static final int TARGET_H = AppConstants.CAMERA_STREAM_HEIGHT;
    private static final long RETARGET_POLL_MS = 250L;
    private static final long WORKER_JOIN_TIMEOUT_MS = 3_000L;
    private static final long IN_FLIGHT_LOCK_TIMEOUT_MS = 3_000L;
    private static final long NET_JOIN_TIMEOUT_MS = 500L;

    /** Reusable output buffer with 2-byte big-endian sequence prefix reserved. */
    static final class FramedJpegBuffer extends ByteArrayOutputStream {
        FramedJpegBuffer(int initialCapacity) {
            super(initialCapacity);
            count = AppConstants.CAMERA_SEQ_HEADER_LEN;
        }

        void resetForFrame(int seq) {
            if (buf.length < AppConstants.CAMERA_SEQ_HEADER_LEN) {
                buf = new byte[8192];
            }
            buf[0] = (byte) ((seq >> 8) & 0xFF);
            buf[1] = (byte) (seq & 0xFF);
            count = AppConstants.CAMERA_SEQ_HEADER_LEN;
        }

        byte[] rawBuffer() {
            return buf;
        }

        int totalPacketLength() {
            return count;
        }

        int jpegPayloadLength() {
            return count - AppConstants.CAMERA_SEQ_HEADER_LEN;
        }
    }

    private final AppSettings appSettings;
    private volatile PeerAddressResolver peerResolver;
    private volatile TelemetrySender telemetrySender;
    private volatile float[] cameraIntrinsics; // width,height,fx,fy,cx,cy,skew in JPEG pixels
    private volatile long lastIntrinsicsSendMs;
    private volatile int destinationPort = AppConstants.CAMERA_PORT;

    private final Object transportLock = new Object();
    private volatile boolean streaming = false;
    private volatile DatagramSocket socket;
    private volatile InetAddress pcAddress;
    private long netGeneration = 0L;
    private boolean netActive = false;
    private Thread netLoopThread;

    private final ImageStreamLifecycle<Image> streamLifecycle;

    private byte[] nv21Scratch;
    private byte[] yRowScratch;
    private byte[] uRowScratch;
    private byte[] vRowScratch;
    private int[] xTableY;
    private int[] xTableU;
    private int[] xTableV;
    private YuvImage reusableYuvImage;
    private byte[] yuvImageBacking;
    private int yuvImageWidth = 0;
    private int yuvImageHeight = 0;
    private Rect jpegRect;
    private final FramedJpegBuffer framedBuffer = new FramedJpegBuffer(16384);
    private final DatagramPacket reusablePacket = new DatagramPacket(new byte[4], 4);
    private int seq = 0;

    // Worker-confined handoff fields populated inside extractUnderImageLock and
    // consumed immediately on the same worker thread in sendOutsideImageLock.
    private int extractedOutW = 0;
    private int extractedOutH = 0;
    private long extractedStartNs = 0L;
    private long extractedAfterYuvNs = 0L;
    private long extractedSensorTsNs = 0L;
    private DatagramSocket extractedSocket;
    private InetAddress extractedTarget;

    private final AtomicLong framesSent = new AtomicLong();
    private final AtomicLong oversizeDrops = new AtomicLong();
    private final AtomicLong sendErrors = new AtomicLong();

    private final RollingLatencyTracker acquireLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker yuvScaleLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker jpegEncodeLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker udpSendLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker totalPhonePipelineUs = new RollingLatencyTracker(128);

    private static final class HandlerThreadWorker implements ImageStreamLifecycle.WorkerHandle {
        private final HandlerThread thread;
        private final Handler handler;

        HandlerThreadWorker() {
            this.thread = new HandlerThread("CameraSender");
            this.thread.start();
            this.handler = new Handler(this.thread.getLooper());
        }

        @Override
        public boolean post(Runnable task) {
            return handler.post(task);
        }

        @Override
        public void cancelPendingTasks() {
            handler.removeCallbacksAndMessages(null);
        }

        @Override
        public void requestQuitSafely() {
            thread.quitSafely();
        }

        @Override
        public void requestQuitImmediate() {
            thread.quit();
        }

        @Override
        public boolean joinBounded(long timeoutMs) throws InterruptedException {
            if (Thread.currentThread() == thread) {
                return false;
            }
            thread.join(timeoutMs);
            return !thread.isAlive();
        }

        @Override
        public boolean isAlive() {
            return thread.isAlive();
        }
    }

    public CameraStreamer(AppSettings appSettings) {
        this.appSettings = appSettings;
        this.streamLifecycle =
                new ImageStreamLifecycle<>(
                        HandlerThreadWorker::new,
                        CameraStreamer::closeImageQuietly,
                        new ImageStreamLifecycle.FrameProcessor<Image>() {
                            @Override
                            public boolean extractUnderImageLock(Image image, long generation) {
                                return extractPlanesLocked(image);
                            }

                            @Override
                            public void sendOutsideImageLock(long generation) {
                                encodeAndSendExtracted();
                            }
                        });
    }

    private static void closeImageQuietly(Image image) {
        if (image == null) {
            return;
        }
        try {
            image.close();
        } catch (RuntimeException ignored) {
        }
    }

    public void setPeerAddressResolver(PeerAddressResolver resolver) {
        this.peerResolver = resolver;
    }

    public void setTelemetrySender(TelemetrySender sender) { this.telemetrySender = sender; }

    @Override
    public void onCameraIntrinsics(int width, int height, float fx, float fy, float cx, float cy, float skew) {
        if (width > 0 && height > 0 && Float.isFinite(fx) && Float.isFinite(fy)
                && fx > 1 && fy > 1 && Float.isFinite(cx) && Float.isFinite(cy) && Float.isFinite(skew)) {
            cameraIntrinsics = new float[] {width, height, fx, fy, cx, cy, skew};
            lastIntrinsicsSendMs = 0;
        } else {
            cameraIntrinsics = null;
        }
    }

    @Override
    public void onCameraIntrinsicsUnavailable() {
        cameraIntrinsics = null;
        lastIntrinsicsSendMs = 0;
    }

    private void maybeSendIntrinsics() {
        float[] k = cameraIntrinsics;
        TelemetrySender sender = telemetrySender;
        long now = SystemClock.elapsedRealtime();
        if (k == null || sender == null || now - lastIntrinsicsSendMs < 1000L) return;
        if (sender.sendDatagram(encodeIntrinsicsPacket(k))) lastIntrinsicsSendMs = now;
    }

    static byte[] encodeIntrinsicsPacket(float[] k) {
        if (k == null || k.length != 7) return new byte[0];
        ByteBuffer packet = ByteBuffer.allocate(29).order(ByteOrder.LITTLE_ENDIAN);
        packet.put(AppConstants.TELEMETRY_TAG_CAMERA_INTRINSICS);
        for (float v : k) packet.putFloat(v);
        return packet.array();
    }

    public void setDestinationPort(int port) {
        if (port > 0 && port <= 65535) {
            this.destinationPort = port;
        }
    }

    public void start() {
        long gen = streamLifecycle.start(WORKER_JOIN_TIMEOUT_MS, this::startTransportThread);
        if (gen < 0L && streamLifecycle.deferredWorkerCount() > 0) {
            Log.w(TAG, "Camera streamer start deferred: prior sender thread still winding down");
        }
    }

    private void startTransportThread() {
        final long myNetGen;
        final Thread netThread;
        synchronized (transportLock) {
            netGeneration++;
            myNetGen = netGeneration;
            netActive = true;
            netThread = new Thread(() -> socketLoop(myNetGen), "CbppCameraNet");
            netThread.setDaemon(true);
            netLoopThread = netThread;
        }
        netThread.start();
    }

    @Override
    public void onCaptureStopping() {
        streamLifecycle.markStoppingAndCancelTasks();
    }

    @Override
    public boolean stopAndAwaitIdle() {
        boolean idle =
                streamLifecycle.stopAndAwaitIdle(
                        WORKER_JOIN_TIMEOUT_MS, IN_FLIGHT_LOCK_TIMEOUT_MS, this::stopTransportThread);
        if (!idle) {
            Log.w(TAG, "Camera streamer stop timed out waiting for worker or in-flight buffer lock;"
                    + " upstream ImageReader must remain open until retry succeeds");
        } else {
            Log.i(TAG, "Camera streamer stopped, sent=" + framesSent.get()
                    + " staleReplaced=" + streamLifecycle.getStaleFramesReplaced()
                    + " oversize=" + oversizeDrops.get());
        }
        return idle;
    }

    public void stop() {
        stopAndAwaitIdle();
    }

    private void stopTransportThread() {
        DatagramSocket s;
        Thread nt;
        synchronized (transportLock) {
            netGeneration++;
            netActive = false;
            streaming = false;
            s = socket;
            socket = null;
            pcAddress = null;
            nt = netLoopThread;
            netLoopThread = null;
        }
        if (s != null && !s.isClosed()) {
            s.close();
        }
        if (nt != null) {
            nt.interrupt();
            if (Thread.currentThread() != nt) {
                try {
                    nt.join(NET_JOIN_TIMEOUT_MS);
                } catch (InterruptedException ie) {
                    Thread.currentThread().interrupt();
                }
            }
        }
    }

    public boolean isStreaming() {
        return streaming;
    }

    private boolean isNetGenerationActive(long expectedNetGen) {
        synchronized (transportLock) {
            return netActive && netGeneration == expectedNetGen;
        }
    }

    private InetAddress resolveCurrentTarget() throws Exception {
        PeerAddressResolver resolver = peerResolver;
        if (resolver != null) {
            InetAddress resolved = resolver.resolveTargetOrBroadcast();
            if (resolved != null) {
                return resolved;
            }
        }
        return NetworkUtils.getPcOrBroadcastAddress(appSettings.getPcIp());
    }

    private void socketLoop(long myNetGen) {
        while (isNetGenerationActive(myNetGen)) {
            DatagramSocket created = null;
            try {
                created = new DatagramSocket();
                created.setBroadcast(true);
                try {
                    created.setSendBufferSize(256 * 1024);
                } catch (Exception ignored) {
                }
                InetAddress addr = resolveCurrentTarget();
                synchronized (transportLock) {
                    if (!netActive || netGeneration != myNetGen) {
                        created.close();
                        return;
                    }
                    socket = created;
                    pcAddress = addr;
                    streaming = true;
                }

                while (isNetGenerationActive(myNetGen) && !created.isClosed()) {
                    Thread.sleep(RETARGET_POLL_MS);
                    try {
                        InetAddress fresh = resolveCurrentTarget();
                        if (fresh != null) {
                            synchronized (transportLock) {
                                if (netActive && netGeneration == myNetGen && !fresh.equals(pcAddress)) {
                                    pcAddress = fresh;
                                }
                            }
                        }
                    } catch (Exception e) {
                        DBG.w("Camera streamer retarget failed: " + e.getClass().getSimpleName());
                    }
                }
            } catch (InterruptedException ie) {
                if (created != null && !created.isClosed()) {
                    created.close();
                }
                Thread.currentThread().interrupt();
                break;
            } catch (Exception e) {
                if (created != null && !created.isClosed()) {
                    created.close();
                }
                if (isNetGenerationActive(myNetGen)) {
                    Log.w(TAG, "Camera socket setup failed: " + e.getMessage());
                }
            }
            synchronized (transportLock) {
                if (netGeneration == myNetGen) {
                    streaming = false;
                }
            }
            if (!isNetGenerationActive(myNetGen)) {
                break;
            }
            try {
                Thread.sleep(1000L);
            } catch (InterruptedException ie) {
                Thread.currentThread().interrupt();
                break;
            }
        }
    }

    @Override
    public boolean onFrame(Image image) {
        boolean gateOpen = streaming && socket != null && pcAddress != null;
        return streamLifecycle.offerFrame(image, gateOpen);
    }

    private boolean extractPlanesLocked(Image image) {
        DatagramSocket sock = socket;
        InetAddress addr = pcAddress;
        if (!streaming || sock == null || sock.isClosed() || addr == null) {
            return false;
        }
        long tStartNs = SystemClock.elapsedRealtimeNanos();
        try {
            int srcW = image.getWidth();
            int srcH = image.getHeight();
            if (srcW <= 0 || srcH <= 0) {
                return false;
            }
            long sensorTsNs = image.getTimestamp();
            if (sensorTsNs > 0L && tStartNs >= sensorTsNs) {
                acquireLatencyUs.recordNs(tStartNs - sensorTsNs);
            }
            int outW = (srcW > TARGET_W) ? TARGET_W : (srcW & ~1);
            int outH = (srcH > TARGET_H) ? TARGET_H : (srcH & ~1);
            if (outW < 2 || outH < 2) {
                return false;
            }
            Image.Plane[] planes = image.getPlanes();
            byte[] nv21 = ensureNv21(outW * outH * 3 / 2);
            ensureScaleScratch(
                    srcW, outW, planes[0].getPixelStride(),
                    planes[1].getPixelStride(), planes[2].getPixelStride());
            scalePlanesToNv21(
                    planes[0].getBuffer(), planes[0].getRowStride(), planes[0].getPixelStride(),
                    planes[1].getBuffer(), planes[1].getRowStride(), planes[1].getPixelStride(),
                    planes[2].getBuffer(), planes[2].getRowStride(), planes[2].getPixelStride(),
                    srcW, srcH, outW, outH, nv21,
                    yRowScratch, uRowScratch, vRowScratch, xTableY, xTableU, xTableV);
            extractedOutW = outW;
            extractedOutH = outH;
            extractedStartNs = tStartNs;
            extractedAfterYuvNs = SystemClock.elapsedRealtimeNanos();
            extractedSensorTsNs = sensorTsNs;
            extractedSocket = sock;
            extractedTarget = addr;
            return true;
        } catch (RuntimeException ex) {
            DBG.w("Camera YUV extraction failed: " + ex.getMessage());
            return false;
        }
    }

    private void encodeAndSendExtracted() {
        int outW = extractedOutW;
        int outH = extractedOutH;
        long tStartNs = extractedStartNs;
        long tAfterYuvNs = extractedAfterYuvNs;
        long sensorTsNs = extractedSensorTsNs;
        DatagramSocket sock = extractedSocket;
        InetAddress addr = extractedTarget;
        extractedSocket = null;
        extractedTarget = null;

        if (!streaming || sock == null || sock.isClosed() || addr == null || nv21Scratch == null) {
            return;
        }
        yuvScaleLatencyUs.recordNs(tAfterYuvNs - tStartNs);

        try {
            int curSeq = seq & 0xFFFF;
            framedBuffer.resetForFrame(curSeq);
            if (jpegRect == null) {
                jpegRect = new Rect(0, 0, outW, outH);
            }
            // The encoder reads the scratch array contents at compress time, so
            // one instance is reused while the backing buffer and dimensions
            // are stable; only a scratch reallocation (size change) rebuilds it.
            if (reusableYuvImage == null || yuvImageBacking != nv21Scratch
                    || yuvImageWidth != outW || yuvImageHeight != outH) {
                reusableYuvImage = new YuvImage(nv21Scratch, ImageFormat.NV21, outW, outH, null);
                yuvImageBacking = nv21Scratch;
                yuvImageWidth = outW;
                yuvImageHeight = outH;
                jpegRect.set(0, 0, outW, outH);
            }
            reusableYuvImage.compressToJpeg(jpegRect, JPEG_QUALITY, framedBuffer);

            long tAfterJpegNs = SystemClock.elapsedRealtimeNanos();
            jpegEncodeLatencyUs.recordNs(tAfterJpegNs - tAfterYuvNs);

            int totalLen = framedBuffer.totalPacketLength();
            if (totalLen > AppConstants.CAMERA_MAX_DATAGRAM || framedBuffer.jpegPayloadLength() <= 0) {
                oversizeDrops.incrementAndGet();
                return;
            }
            seq = (seq + 1) & 0xFFFF;

            reusablePacket.setData(framedBuffer.rawBuffer(), 0, totalLen);
            reusablePacket.setAddress(addr);
            reusablePacket.setPort(destinationPort);
            sock.send(reusablePacket);
            maybeSendIntrinsics();

            long tAfterSendNs = SystemClock.elapsedRealtimeNanos();
            udpSendLatencyUs.recordNs(tAfterSendNs - tAfterJpegNs);
            if (sensorTsNs > 0L && tAfterSendNs >= sensorTsNs) {
                totalPhonePipelineUs.recordNs(tAfterSendNs - sensorTsNs);
            } else {
                totalPhonePipelineUs.recordNs(tAfterSendNs - tStartNs);
            }

            long sent = framesSent.incrementAndGet();
            if (sent % 60 == 1) {
                DBG.i("Camera uplink sent=%d (%dx%d, %dB) stale=%d oversize=%d",
                        sent, outW, outH, totalLen,
                        streamLifecycle.getStaleFramesReplaced(), oversizeDrops.get());
            }
        } catch (Exception e) {
            sendErrors.incrementAndGet();
            DBG.w("Camera JPEG send failed: " + e.getMessage());
        }
    }

    /**
     * Converts and optionally downscales YUV_420_888 plane buffers into packed
     * NV21 (Y plane followed by interleaved V, U bytes), allocating the row
     * and column-map scratch it needs per call. Package-visible for
     * deterministic stride and scaling unit tests; production callers use the
     * scratch-reusing overload below.
     */
    static void scalePlanesToNv21(
            ByteBuffer yBuf, int yRowStride, int yPixelStride,
            ByteBuffer uBuf, int uRowStride, int uPixelStride,
            ByteBuffer vBuf, int vRowStride, int vPixelStride,
            int srcW, int srcH,
            int dstW, int dstH,
            byte[] outNv21) {
        int dstUvW = Math.max(1, dstW / 2);
        scalePlanesToNv21(
                yBuf, yRowStride, yPixelStride,
                uBuf, uRowStride, uPixelStride,
                vBuf, vRowStride, vPixelStride,
                srcW, srcH, dstW, dstH, outNv21,
                new byte[sampledRowSpan(srcW, dstW, yPixelStride)],
                new byte[sampledRowSpan(srcUvW(srcW), dstUvW(dstW), uPixelStride)],
                new byte[sampledRowSpan(srcUvW(srcW), dstUvW(dstW), vPixelStride)],
                new int[dstW], new int[dstUvW], new int[dstUvW]);
    }

    /**
     * Converts and optionally downscales YUV_420_888 plane buffers into packed
     * NV21 (Y plane followed by interleaved V, U bytes) using caller-owned
     * scratch, so steady-state frames allocate nothing. Output is identical to
     * sampling the planes pixel by pixel: destination pixel (dx, dy) reads
     * source pixel ((dx*srcW)/dstW, (dy*srcH)/dstH), and chroma uses the same
     * mapping over the half-resolution dimensions. Each source row is copied
     * once with a bulk buffer read into {@code yRowScratch}/{@code
     * uRowScratch}/{@code vRowScratch} and the per-pixel sampling runs on
     * plain arrays; {@code xTableY}/{@code xTableU}/{@code xTableV} hold the
     * stride-scaled column maps. Package-visible for deterministic stride and
     * scaling unit tests.
     */
    static void scalePlanesToNv21(
            ByteBuffer yBuf, int yRowStride, int yPixelStride,
            ByteBuffer uBuf, int uRowStride, int uPixelStride,
            ByteBuffer vBuf, int vRowStride, int vPixelStride,
            int srcW, int srcH,
            int dstW, int dstH,
            byte[] outNv21,
            byte[] yRowScratch, byte[] uRowScratch, byte[] vRowScratch,
            int[] xTableY, int[] xTableU, int[] xTableV) {
        if (xTableY.length < dstW || xTableU.length < dstW / 2 || xTableV.length < dstW / 2) {
            throw new IllegalArgumentException("column map scratch smaller than destination");
        }
        int dstUvW = dstW / 2;
        int dstUvH = dstH / 2;
        int srcUvH = srcH / 2;
        int srcUvW = srcW / 2;

        // Column maps are shared by every row: fill them once per frame
        // instead of multiplying and dividing per pixel.
        for (int dx = 0; dx < dstW; dx++) {
            xTableY[dx] = ((dx * srcW) / dstW) * yPixelStride;
        }
        for (int dx = 0; dx < dstUvW; dx++) {
            int srcX = ((dx * srcUvW) / dstUvW);
            xTableU[dx] = srcX * uPixelStride;
            xTableV[dx] = srcX * vPixelStride;
        }

        // Plane buffers are per-Image and released right after this call, so
        // the position is borrowed for the bulk row reads and restored after.
        final int ySavedPos = yBuf.position();
        final int uSavedPos = uBuf.position();
        final int vSavedPos = vBuf.position();
        try {
            int pos = 0;
            for (int dy = 0; dy < dstH; dy++) {
                int sy = (dy * srcH) / dstH;
                if (srcW == dstW && yPixelStride == 1) {
                    yBuf.position(sy * yRowStride);
                    yBuf.get(outNv21, pos, dstW);
                    pos += dstW;
                } else {
                    copyRowSpan(yBuf, sy * yRowStride, xTableY[dstW - 1] + 1, yRowScratch);
                    for (int dx = 0; dx < dstW; dx++) {
                        outNv21[pos++] = yRowScratch[xTableY[dx]];
                    }
                }
            }

            if (dstUvW > 0) {
                pos = dstW * dstH;
                for (int dy = 0; dy < dstUvH; dy++) {
                    int sy = (dy * srcUvH) / dstUvH;
                    copyRowSpan(uBuf, sy * uRowStride, xTableU[dstUvW - 1] + 1, uRowScratch);
                    copyRowSpan(vBuf, sy * vRowStride, xTableV[dstUvW - 1] + 1, vRowScratch);
                    for (int dx = 0; dx < dstUvW; dx++) {
                        outNv21[pos++] = vRowScratch[xTableV[dx]];
                        outNv21[pos++] = uRowScratch[xTableU[dx]];
                    }
                }
            }
        } finally {
            yBuf.position(ySavedPos);
            uBuf.position(uSavedPos);
            vBuf.position(vSavedPos);
        }
    }

    /** Bulk-copies the byte span a row's sampled pixels cover into scratch. */
    private static void copyRowSpan(ByteBuffer plane, int rowStart, int span, byte[] scratch) {
        if (span > scratch.length) {
            throw new IllegalArgumentException("row scratch smaller than sampled span");
        }
        int copy = span;
        if (rowStart + copy > plane.limit()) {
            copy = plane.limit() - rowStart;
        }
        if (copy <= 0 || copy < span) {
            // A per-pixel absolute read at a sampled index past the plane
            // limit would throw; fail the frame the same way instead of
            // emitting stale bytes from a previous row.
            throw new IndexOutOfBoundsException(
                    "plane row " + rowStart + " cannot supply sampled span " + span);
        }
        plane.position(rowStart);
        plane.get(scratch, 0, copy);
    }

    private static int srcUvW(int srcW) {
        return Math.max(1, srcW / 2);
    }

    private static int dstUvW(int dstW) {
        return Math.max(1, dstW / 2);
    }

    /** Byte span a destination row samples from one source plane row. */
    private static int sampledRowSpan(int srcW, int dstW, int pixelStride) {
        int maxX = ((dstW - 1) * srcW) / dstW;
        return maxX * pixelStride + 1;
    }

    private void ensureScaleScratch(
            int srcW, int dstW, int yPixelStride, int uPixelStride, int vPixelStride) {
        int uvW = dstUvW(dstW);
        int srcUvWidth = srcUvW(srcW);
        yRowScratch = ensureAtLeast(yRowScratch, sampledRowSpan(srcW, dstW, yPixelStride));
        uRowScratch = ensureAtLeast(uRowScratch, sampledRowSpan(srcUvWidth, uvW, uPixelStride));
        vRowScratch = ensureAtLeast(vRowScratch, sampledRowSpan(srcUvWidth, uvW, vPixelStride));
        xTableY = ensureIntAtLeast(xTableY, dstW);
        xTableU = ensureIntAtLeast(xTableU, uvW);
        xTableV = ensureIntAtLeast(xTableV, uvW);
    }

    private static byte[] ensureAtLeast(byte[] current, int need) {
        if (current == null || current.length < need) {
            return new byte[need];
        }
        return current;
    }

    private static int[] ensureIntAtLeast(int[] current, int need) {
        if (current == null || current.length < need) {
            return new int[need];
        }
        return current;
    }

    private byte[] ensureNv21(int need) {
        if (nv21Scratch == null || nv21Scratch.length < need) {
            nv21Scratch = new byte[need];
        }
        return nv21Scratch;
    }

    public long getFramesSent() {
        return framesSent.get();
    }

    public long getStaleFramesReplaced() {
        return streamLifecycle.getStaleFramesReplaced();
    }

    public long getOversizeDrops() {
        return oversizeDrops.get();
    }

    public String toDiagnosticsJson() {
        return "{\"streaming\":" + streaming
                + ",\"targetClass\":\"" + DiagnosticsRedactor.classifyAddress(pcAddress) + "\""
                + ",\"framesCaptured\":" + streamLifecycle.getFramesAccepted()
                + ",\"framesSent\":" + framesSent.get()
                + ",\"staleFramesReplaced\":" + streamLifecycle.getStaleFramesReplaced()
                + ",\"oversizeDrops\":" + oversizeDrops.get()
                + ",\"sendErrors\":" + sendErrors.get()
                + ",\"acquireUs\":" + acquireLatencyUs.snapshot().toJson()
                + ",\"yuvScaleUs\":" + yuvScaleLatencyUs.snapshot().toJson()
                + ",\"jpegEncodeUs\":" + jpegEncodeLatencyUs.snapshot().toJson()
                + ",\"udpSendUs\":" + udpSendLatencyUs.snapshot().toJson()
                + ",\"totalPhonePipelineUs\":" + totalPhonePipelineUs.snapshot().toJson() + "}";
    }
}
