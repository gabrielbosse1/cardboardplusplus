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
import java.io.ByteArrayOutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Downscales Camera2 YUV_420_888 frames to 256x192 NV21, releases the Camera2
 * Image buffer immediately prior to JPEG compression, and transmits framed
 * [u16 BE seq][JPEG] datagrams on UDP 42072 with latest-frame-wins scheduling.
 */
public class CameraStreamer implements CameraController.FrameCallback {

    private static final String TAG = CameraStreamer.class.getSimpleName();
    private static final DebugLog DBG = new DebugLog(TAG);
    private static final int JPEG_QUALITY = AppConstants.CAMERA_JPEG_QUALITY;
    private static final int TARGET_W = AppConstants.CAMERA_STREAM_WIDTH;
    private static final int TARGET_H = AppConstants.CAMERA_STREAM_HEIGHT;
    private static final long RETARGET_POLL_MS = 250L;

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
    private volatile int destinationPort = AppConstants.CAMERA_PORT;

    private volatile boolean streaming = false;
    private volatile boolean shouldStream = false;
    private volatile DatagramSocket socket;
    private volatile InetAddress pcAddress;

    private HandlerThread senderThread;
    private Handler senderHandler;
    private Thread netLoopThread;

    private final AtomicReference<Image> pendingLatestImage = new AtomicReference<>(null);
    private final AtomicBoolean drainScheduled = new AtomicBoolean(false);
    private final Object inFlightImageLock = new Object();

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
    private final Rect jpegRect = new Rect(0, 0, 1, 1);
    private final FramedJpegBuffer framedBuffer = new FramedJpegBuffer(16384);
    private final DatagramPacket reusablePacket = new DatagramPacket(new byte[4], 4);
    private int seq = 0;

    private final AtomicLong framesCaptured = new AtomicLong();
    private final AtomicLong framesSent = new AtomicLong();
    private final AtomicLong staleFramesReplaced = new AtomicLong();
    private final AtomicLong oversizeDrops = new AtomicLong();
    private final AtomicLong sendErrors = new AtomicLong();

    private final RollingLatencyTracker acquireLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker yuvScaleLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker jpegEncodeLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker udpSendLatencyUs = new RollingLatencyTracker(128);
    private final RollingLatencyTracker totalPhonePipelineUs = new RollingLatencyTracker(128);

    public CameraStreamer(AppSettings appSettings) {
        this.appSettings = appSettings;
    }

    public void setPeerAddressResolver(PeerAddressResolver resolver) {
        this.peerResolver = resolver;
    }

    public void setDestinationPort(int port) {
        if (port > 0 && port <= 65535) {
            this.destinationPort = port;
        }
    }

    public synchronized void start() {
        if (shouldStream) {
            return;
        }
        shouldStream = true;

        senderThread = new HandlerThread("CameraSender");
        senderThread.start();
        senderHandler = new Handler(senderThread.getLooper());

        Thread t = new Thread(this::socketLoop, "CbppCameraNet");
        t.setDaemon(true);
        netLoopThread = t;
        t.start();
    }

    public synchronized void stop() {
        shouldStream = false;
        streaming = false;

        Image pending = pendingLatestImage.getAndSet(null);
        if (pending != null) {
            try {
                pending.close();
            } catch (RuntimeException ignored) {
            }
        }
        drainScheduled.set(false);

        DatagramSocket s = socket;
        socket = null;
        if (s != null && !s.isClosed()) {
            s.close();
        }
        Thread nt = netLoopThread;
        netLoopThread = null;
        if (nt != null) {
            nt.interrupt();
        }
        HandlerThread st = senderThread;
        senderThread = null;
        senderHandler = null;
        if (st != null) {
            st.quitSafely();
            try {
                st.join(3000);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
        // Synchronize with any in-flight YUV plane read so callers can safely
        // close ImageReader immediately after stop() returns without unmapping
        // an active GraphicBuffer.
        synchronized (inFlightImageLock) {
            Image leftover = pendingLatestImage.getAndSet(null);
            if (leftover != null) {
                try {
                    leftover.close();
                } catch (RuntimeException ignored) {
                }
            }
        }
        Log.i(TAG, "Camera streamer stopped, sent=" + framesSent.get()
                + " staleReplaced=" + staleFramesReplaced.get()
                + " oversize=" + oversizeDrops.get());
    }

    public boolean isStreaming() {
        return streaming;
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

    private void socketLoop() {
        while (shouldStream) {
            try {
                DatagramSocket s = new DatagramSocket();
                s.setBroadcast(true);
                try {
                    s.setSendBufferSize(256 * 1024);
                } catch (Exception ignored) {
                }
                InetAddress addr = resolveCurrentTarget();
                socket = s;
                pcAddress = addr;
                streaming = true;

                while (shouldStream && !s.isClosed()) {
                    Thread.sleep(RETARGET_POLL_MS);
                    try {
                        InetAddress fresh = resolveCurrentTarget();
                        if (fresh != null && !fresh.equals(pcAddress)) {
                            pcAddress = fresh;
                        }
                    } catch (Exception e) {
                        DBG.w("Camera streamer retarget failed: " + e.getClass().getSimpleName());
                    }
                }
            } catch (InterruptedException ie) {
                Thread.currentThread().interrupt();
                break;
            } catch (Exception e) {
                if (shouldStream) {
                    Log.w(TAG, "Camera socket setup failed: " + e.getMessage());
                }
            }
            streaming = false;
            if (!shouldStream) {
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
        Handler handler = senderHandler;
        if (!shouldStream || !streaming || socket == null || pcAddress == null
                || handler == null || image == null) {
            return false;
        }
        framesCaptured.incrementAndGet();

        // Replace any unencoded frame so the worker always encodes the newest pose.
        Image displaced = pendingLatestImage.getAndSet(image);
        if (displaced != null) {
            staleFramesReplaced.incrementAndGet();
            try {
                displaced.close();
            } catch (RuntimeException ignored) {
            }
        }

        if (drainScheduled.compareAndSet(false, true)) {
            if (!handler.post(this::drainLatestLoop)) {
                drainScheduled.set(false);
                Image orphaned = pendingLatestImage.getAndSet(null);
                if (orphaned != null) {
                    try {
                        orphaned.close();
                    } catch (RuntimeException ignored) {
                    }
                }
            }
        }
        return true;
    }

    private void drainLatestLoop() {
        try {
            while (shouldStream) {
                Image img = pendingLatestImage.getAndSet(null);
                if (img == null) {
                    break;
                }
                processAndSend(img);
            }
        } finally {
            drainScheduled.set(false);
            if (shouldStream && pendingLatestImage.get() != null
                    && drainScheduled.compareAndSet(false, true)) {
                Handler h = senderHandler;
                if (h == null || !h.post(this::drainLatestLoop)) {
                    drainScheduled.set(false);
                    Image rem = pendingLatestImage.getAndSet(null);
                    if (rem != null) {
                        try {
                            rem.close();
                        } catch (RuntimeException ignored) {
                        }
                    }
                }
            }
        }
    }

    private void processAndSend(Image image) {
        DatagramSocket sock = socket;
        InetAddress addr = pcAddress;
        long tStartNs = SystemClock.elapsedRealtimeNanos();
        long sensorTsNs = 0L;
        int outW = 0;
        int outH = 0;
        byte[] nv21 = null;

        // Extract and downscale to 256x192 immediately, then close the Camera2
        // Image before JPEG encoding and network I/O so ImageReader never starves.
        // Guarded by inFlightImageLock so stop() never returns while plane
        // DirectByteBuffers backed by ImageReader GraphicBuffers are being read.
        synchronized (inFlightImageLock) {
            try {
                if (!shouldStream || sock == null || sock.isClosed() || addr == null) {
                    return;
                }
                int srcW = image.getWidth();
                int srcH = image.getHeight();
                if (srcW <= 0 || srcH <= 0) {
                    return;
                }
                sensorTsNs = image.getTimestamp();
                if (sensorTsNs > 0L && tStartNs >= sensorTsNs) {
                    acquireLatencyUs.recordNs(tStartNs - sensorTsNs);
                }
                outW = (srcW > TARGET_W) ? TARGET_W : (srcW & ~1);
                outH = (srcH > TARGET_H) ? TARGET_H : (srcH & ~1);
                if (outW < 2 || outH < 2) {
                    return;
                }
                Image.Plane[] planes = image.getPlanes();
                nv21 = ensureNv21(outW * outH * 3 / 2);
                ensureScaleScratch(
                        srcW, outW, planes[0].getPixelStride(),
                        planes[1].getPixelStride(), planes[2].getPixelStride());
                scalePlanesToNv21(
                        planes[0].getBuffer(), planes[0].getRowStride(), planes[0].getPixelStride(),
                        planes[1].getBuffer(), planes[1].getRowStride(), planes[1].getPixelStride(),
                        planes[2].getBuffer(), planes[2].getRowStride(), planes[2].getPixelStride(),
                        srcW, srcH, outW, outH, nv21,
                        yRowScratch, uRowScratch, vRowScratch, xTableY, xTableU, xTableV);
            } catch (RuntimeException ex) {
                DBG.w("Camera YUV extraction failed: " + ex.getMessage());
                return;
            } finally {
                try {
                    image.close();
                } catch (RuntimeException ignored) {
                }
            }
        }

        long tAfterYuvNs = SystemClock.elapsedRealtimeNanos();
        yuvScaleLatencyUs.recordNs(tAfterYuvNs - tStartNs);

        try {
            int curSeq = seq & 0xFFFF;
            framedBuffer.resetForFrame(curSeq);
            // The encoder reads the scratch array contents at compress time, so
            // one instance is reused while the backing buffer and dimensions
            // are stable; only a scratch reallocation (size change) rebuilds it.
            if (reusableYuvImage == null || yuvImageBacking != nv21
                    || yuvImageWidth != outW || yuvImageHeight != outH) {
                reusableYuvImage = new YuvImage(nv21, ImageFormat.NV21, outW, outH, null);
                yuvImageBacking = nv21;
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
                        sent, outW, outH, totalLen, staleFramesReplaced.get(), oversizeDrops.get());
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
        return staleFramesReplaced.get();
    }

    public long getOversizeDrops() {
        return oversizeDrops.get();
    }

    public String toDiagnosticsJson() {
        return "{\"streaming\":" + streaming
                + ",\"targetClass\":\"" + DiagnosticsRedactor.classifyAddress(pcAddress) + "\""
                + ",\"framesCaptured\":" + framesCaptured.get()
                + ",\"framesSent\":" + framesSent.get()
                + ",\"staleFramesReplaced\":" + staleFramesReplaced.get()
                + ",\"oversizeDrops\":" + oversizeDrops.get()
                + ",\"sendErrors\":" + sendErrors.get()
                + ",\"acquireUs\":" + acquireLatencyUs.snapshot().toJson()
                + ",\"yuvScaleUs\":" + yuvScaleLatencyUs.snapshot().toJson()
                + ",\"jpegEncodeUs\":" + jpegEncodeLatencyUs.snapshot().toJson()
                + ",\"udpSendUs\":" + udpSendLatencyUs.snapshot().toJson()
                + ",\"totalPhonePipelineUs\":" + totalPhonePipelineUs.snapshot().toJson() + "}";
    }
}
