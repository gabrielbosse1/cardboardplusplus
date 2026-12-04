package com.google.cardboard.video;

import android.graphics.SurfaceTexture;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.SystemClock;
import android.view.Surface;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.locks.ReentrantReadWriteLock;

/**
 * Hardware H.264 MediaCodec wrapper backed by an external OES SurfaceTexture.
 * Separates input queuing from GL-thread output draining via a read-write lock,
 * supports seamless output-surface retargeting across EGL context recreation,
 * and provides non-rendering drain mode while camera passthrough is active.
 */
public class VideoDecoder {

    private static final DebugLog DBG = new DebugLog("VideoDecoder");
    private static final String MIME_AVC = "video/avc";
    private static final long KEYFRAME_DEQUEUE_TIMEOUT_US = 5_000L;
    private static final long NON_KEY_DEQUEUE_TIMEOUT_US = 3_000L;
    private static final long FRAME_INTERVAL_US = 16_667L;
    private static final long UNCONFIGURED_KF_REQ_GAP_MS = 250L;
    private static final int PARAM_SET_SCRATCH_LEN = 512;

    public interface OutputFormatListener {
        void onOutputVMaxChanged(float vMax);
    }

    private final ReentrantReadWriteLock stateLock = new ReentrantReadWriteLock();
    private final Runnable keyframeRequestCallback;

    private MediaCodec codec;
    private volatile Surface outputSurface;
    private volatile SurfaceTexture surfaceTexture;
    private volatile OutputFormatListener formatListener;

    private volatile boolean configured = false;
    private volatile boolean released = false;
    private byte[] lastSps;
    private byte[] lastPps;
    private int currentWidth = 0;
    private int currentHeight = 0;
    private volatile float texVMax = 1.0f;
    // Dequeue wait for non-keyframes; tests A/B this policy against a 0 us wait.
    private final long nonKeyDequeueTimeoutUs;

    private final AtomicInteger pendingSurfaceFrames = new AtomicInteger(0);
    private final float[] transformMatrix = new float[16];
    private volatile boolean firstOesFrameLatched = false;

    // SPS/PPS extraction scratch for feedDirect; accessed only from the single
    // native DecodeLoop thread that invokes feedDirect.
    private final byte[] spsScratch = new byte[PARAM_SET_SCRATCH_LEN];
    private final byte[] ppsScratch = new byte[PARAM_SET_SCRATCH_LEN];

    // Shared dequeue scratch for the GL thread, which is the only caller of
    // updateVideoTexture and drainWithoutRender.
    private final MediaCodec.BufferInfo bufferInfo = new MediaCodec.BufferInfo();

    private long nextPtsUs = 0L;
    private volatile long lastFrameAtMs = 0L;
    private volatile long lastUnconfiguredKfReqMs = 0L;

    private final AtomicLong inputFramesQueued = new AtomicLong();
    private final AtomicLong inputFramesDroppedNoBuffer = new AtomicLong();
    private final AtomicLong unconfiguredFramesSkipped = new AtomicLong();
    private final AtomicLong configureCount = new AtomicLong();
    private final AtomicLong reconfigureCount = new AtomicLong();
    private final AtomicLong codecErrorCount = new AtomicLong();
    private final AtomicLong decodedFramesCount = new AtomicLong();
    private final AtomicLong oesRenderedFrames = new AtomicLong();
    private final AtomicLong droppedLateOutputFrames = new AtomicLong();
    private final AtomicLong backgroundDrainedFrames = new AtomicLong();

    private volatile int fpsCounter = 0;
    private volatile long lastFpsTickMs = SystemClock.elapsedRealtime();
    private volatile int measuredFps = 0;

    public VideoDecoder(Surface surface, SurfaceTexture surfaceTexture) {
        this(surface, surfaceTexture, null, NON_KEY_DEQUEUE_TIMEOUT_US);
    }

    public VideoDecoder(
            Surface surface,
            SurfaceTexture surfaceTexture,
            Runnable keyframeRequestCallback) {
        this(surface, surfaceTexture, keyframeRequestCallback, NON_KEY_DEQUEUE_TIMEOUT_US);
    }

    public VideoDecoder(
            Surface surface,
            SurfaceTexture surfaceTexture,
            Runnable keyframeRequestCallback,
            long nonKeyDequeueTimeoutUs) {
        this.keyframeRequestCallback = keyframeRequestCallback;
        this.nonKeyDequeueTimeoutUs = Math.max(0L, nonKeyDequeueTimeoutUs);
        initDefaultMatrix();
        attachSurfaceInternal(surface, surfaceTexture);
    }

    private void initDefaultMatrix() {
        Arrays.fill(transformMatrix, 0.0f);
        transformMatrix[0] = 1.0f;
        transformMatrix[5] = -1.0f;
        transformMatrix[10] = 1.0f;
        transformMatrix[13] = 1.0f;
        transformMatrix[15] = 1.0f;
    }

    public void setOutputFormatListener(OutputFormatListener listener) {
        this.formatListener = listener;
    }

    /**
     * Attaches or replaces the target Surface and SurfaceTexture on EGL surface
     * creation, using MediaCodec.setOutputSurface when already configured.
     */
    public void attachSurface(Surface newSurface, SurfaceTexture newSurfaceTexture) {
        stateLock.writeLock().lock();
        try {
            if (released) {
                return;
            }
            attachSurfaceInternal(newSurface, newSurfaceTexture);
            firstOesFrameLatched = false;
            pendingSurfaceFrames.set(0);

            if (codec != null && configured && newSurface != null && newSurface.isValid()) {
                try {
                    codec.setOutputSurface(newSurface);
                    DiagnosticsCollector.getInstance().recordEvent(
                            "video", "surface_retargeted",
                            "w=" + currentWidth + " h=" + currentHeight);
                    requestKeyframeIfCallback();
                    return;
                } catch (RuntimeException ex) {
                    DBG.w("setOutputSurface failed, reconfiguring codec: " + ex.getMessage());
                    if (lastSps != null && lastPps != null) {
                        configureLocked(lastSps, lastPps, true);
                        requestKeyframeIfCallback();
                    } else {
                        resetCodecLocked();
                    }
                }
            }
        } finally {
            stateLock.writeLock().unlock();
        }
    }

    private void attachSurfaceInternal(Surface newSurface, SurfaceTexture newSurfaceTexture) {
        SurfaceTexture prevSt = this.surfaceTexture;
        if (prevSt != null && prevSt != newSurfaceTexture) {
            prevSt.setOnFrameAvailableListener(null);
        }
        this.outputSurface = newSurface;
        this.surfaceTexture = newSurfaceTexture;
        if (newSurfaceTexture != null) {
            newSurfaceTexture.setOnFrameAvailableListener(
                    st -> pendingSurfaceFrames.incrementAndGet());
        }
    }

    /** Convenience entry point for byte-array callers and tests. */
    public void feedFrame(byte[] data) {
        if (data == null || data.length == 0) {
            return;
        }
        boolean isKey = H264NalParser.isKeyframe(data, data.length);
        feedDirect(ByteBuffer.wrap(data), data.length, isKey);
    }

    /** Zero-copy entry point invoked by the native forwarding thread. */
    public void feedDirect(ByteBuffer buf, int length, boolean isKey) {
        if (buf == null || length <= 0 || released) {
            return;
        }

        byte[] candidateSps = null;
        byte[] candidatePps = null;
        boolean needConfigureOrReconfigure = false;

        if (!configured || isKey) {
            // Locate SPS/PPS in place: only the (small) parameter-set NALs are
            // copied into scratch, never the whole access unit.
            int spsLen = H264NalParser.extractNal(buf, length, H264NalParser.NAL_SPS, spsScratch);
            int ppsLen = H264NalParser.extractNal(buf, length, H264NalParser.NAL_PPS, ppsScratch);

            if (!configured) {
                if (spsLen <= 0 || ppsLen <= 0) {
                    unconfiguredFramesSkipped.incrementAndGet();
                    long now = SystemClock.elapsedRealtime();
                    if (now - lastUnconfiguredKfReqMs >= UNCONFIGURED_KF_REQ_GAP_MS) {
                        lastUnconfiguredKfReqMs = now;
                        requestKeyframeIfCallback();
                    }
                    return;
                }
                candidateSps = Arrays.copyOf(spsScratch, spsLen);
                candidatePps = Arrays.copyOf(ppsScratch, ppsLen);
                needConfigureOrReconfigure = true;
            } else if (spsLen > 0) {
                boolean spsChanged = !nalsEqual(spsScratch, spsLen, lastSps);
                boolean ppsChanged = ppsLen > 0 && !nalsEqual(ppsScratch, ppsLen, lastPps);
                if (spsChanged || ppsChanged) {
                    candidateSps = Arrays.copyOf(spsScratch, spsLen);
                    candidatePps = (ppsLen > 0) ? Arrays.copyOf(ppsScratch, ppsLen) : lastPps;
                    if (candidatePps != null) {
                        needConfigureOrReconfigure = true;
                    }
                }
            }
        }

        if (needConfigureOrReconfigure) {
            stateLock.writeLock().lock();
            try {
                if (released) {
                    return;
                }
                boolean isReconfig = configured;
                if (!configureLocked(candidateSps, candidatePps, isReconfig)) {
                    return;
                }
            } finally {
                stateLock.writeLock().unlock();
            }
        }

        stateLock.readLock().lock();
        try {
            if (released || !configured || codec == null) {
                return;
            }
            long timeoutUs = isKey ? KEYFRAME_DEQUEUE_TIMEOUT_US : nonKeyDequeueTimeoutUs;
            int inIdx = codec.dequeueInputBuffer(timeoutUs);
            if (inIdx < 0) {
                inputFramesDroppedNoBuffer.incrementAndGet();
                if (isKey) {
                    requestKeyframeIfCallback();
                }
                return;
            }

            ByteBuffer codecIn = codec.getInputBuffer(inIdx);
            if (codecIn == null || codecIn.capacity() < length) {
                codec.queueInputBuffer(inIdx, 0, 0, 0L, 0);
                inputFramesDroppedNoBuffer.incrementAndGet();
                return;
            }

            codecIn.clear();
            // All feedDirect callers hand a buffer at position 0 with limit
            // set to the frame length; normalize defensively without
            // allocating a duplicate, then leave the buffer's position at the
            // end of the frame per ByteBuffer.put semantics.
            if (buf.position() != 0 || buf.limit() != length) {
                buf.position(0);
                buf.limit(length);
            }
            codecIn.put(buf);

            long pts = nextPtsUs;
            nextPtsUs += FRAME_INTERVAL_US;
            int flags = isKey ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0;
            codec.queueInputBuffer(inIdx, 0, length, pts, flags);
            lastFrameAtMs = SystemClock.elapsedRealtime();
            inputFramesQueued.incrementAndGet();
        } catch (IllegalStateException ex) {
            codecErrorCount.incrementAndGet();
            DBG.e("MediaCodec input error, scheduling recovery", ex);
            recoverFromCodecError();
        } finally {
            stateLock.readLock().unlock();
        }
    }

    private boolean configureLocked(byte[] sps, byte[] pps, boolean isReconfigure) {
        Surface targetSurface = this.outputSurface;
        if (targetSurface == null || !targetSurface.isValid()) {
            return false;
        }

        int[] dims = H264NalParser.parseSpsDimensions(sps);
        int width = (dims != null && dims[0] >= 64 && dims[0] <= 7680)
                ? dims[0] : AppConstants.DEFAULT_VIDEO_WIDTH;
        int height = (dims != null && dims[1] >= 64 && dims[1] <= 7680)
                ? dims[1] : AppConstants.DEFAULT_VIDEO_HEIGHT;

        resetCodecLocked();

        try {
            MediaFormat format = MediaFormat.createVideoFormat(MIME_AVC, width, height);
            format.setByteBuffer("csd-0", ByteBuffer.wrap(sps));
            format.setByteBuffer("csd-1", ByteBuffer.wrap(pps));
            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.R) {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
            }
            format.setInteger(MediaFormat.KEY_PRIORITY, 0);

            MediaCodec created = MediaCodec.createDecoderByType(MIME_AVC);
            created.configure(format, targetSurface, null, 0);
            created.start();

            this.codec = created;
            this.lastSps = Arrays.copyOf(sps, sps.length);
            this.lastPps = Arrays.copyOf(pps, pps.length);
            this.currentWidth = width;
            this.currentHeight = height;
            this.configured = true;

            if (isReconfigure) {
                reconfigureCount.incrementAndGet();
            } else {
                configureCount.incrementAndGet();
            }

            DiagnosticsCollector.getInstance().recordEvent(
                    "video", isReconfigure ? "codec_reconfigured" : "codec_configured",
                    "w=" + width + " h=" + height);
            return true;
        } catch (IOException | RuntimeException ex) {
            codecErrorCount.incrementAndGet();
            DBG.e("Failed to configure AVC MediaCodec (" + width + "x" + height + ")", ex);
            resetCodecLocked();
            return false;
        }
    }

    private void recoverFromCodecError() {
        stateLock.writeLock().lock();
        try {
            if (released) {
                return;
            }
            resetCodecLocked();
            requestKeyframeIfCallback();
        } finally {
            stateLock.writeLock().unlock();
        }
    }

    private void resetCodecLocked() {
        configured = false;
        if (codec != null) {
            try {
                codec.stop();
            } catch (RuntimeException ignored) {
            }
            try {
                codec.release();
            } catch (RuntimeException ignored) {
            }
            codec = null;
        }
    }

    /**
     * Drains decoded output on the GL thread in SteamVR mode: drops superseded
     * queued outputs, renders the newest frame to the OES Surface, and latches
     * SurfaceTexture.updateTexImage() when a buffer is available.
     *
     * @return true when the OES texture holds a valid rendered SteamVR frame.
     */
    public boolean updateVideoTexture() {
        if (!stateLock.readLock().tryLock()) {
            return firstOesFrameLatched;
        }
        boolean renderedToSurface = false;
        try {
            if (released || !configured || codec == null || surfaceTexture == null) {
                return false;
            }

            MediaCodec.BufferInfo info = bufferInfo;
            int latestOutIdx = -1;
            while (true) {
                int outIdx = codec.dequeueOutputBuffer(info, 0L);
                if (outIdx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                    break;
                } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    handleOutputFormatChanged(codec.getOutputFormat());
                } else if (outIdx >= 0) {
                    decodedFramesCount.incrementAndGet();
                    if (info.size > 0) {
                        if (latestOutIdx >= 0) {
                            codec.releaseOutputBuffer(latestOutIdx, false);
                            droppedLateOutputFrames.incrementAndGet();
                        }
                        latestOutIdx = outIdx;
                    } else {
                        codec.releaseOutputBuffer(outIdx, false);
                    }
                } else {
                    break;
                }
            }

            if (latestOutIdx >= 0) {
                codec.releaseOutputBuffer(latestOutIdx, true);
                renderedToSurface = true;
            }

            int available = pendingSurfaceFrames.getAndSet(0);
            if (renderedToSurface || available > 0) {
                surfaceTexture.updateTexImage();
                surfaceTexture.getTransformMatrix(transformMatrix);
                firstOesFrameLatched = true;
                oesRenderedFrames.incrementAndGet();
                tickFps();
            }
            return firstOesFrameLatched;
        } catch (RuntimeException ex) {
            codecErrorCount.incrementAndGet();
            DBG.e("Error updating video OES texture", ex);
            return firstOesFrameLatched;
        } finally {
            stateLock.readLock().unlock();
        }
    }

    /**
     * Drains MediaCodec output buffers with render=false while camera passthrough
     * mode is active so the codec stays live without touching any GL surface.
     */
    public void drainWithoutRender() {
        if (!stateLock.readLock().tryLock()) {
            return;
        }
        try {
            if (released || !configured || codec == null) {
                return;
            }
            MediaCodec.BufferInfo info = bufferInfo;
            while (true) {
                int outIdx = codec.dequeueOutputBuffer(info, 0L);
                if (outIdx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                    break;
                } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    handleOutputFormatChanged(codec.getOutputFormat());
                } else if (outIdx >= 0) {
                    decodedFramesCount.incrementAndGet();
                    backgroundDrainedFrames.incrementAndGet();
                    codec.releaseOutputBuffer(outIdx, false);
                } else {
                    break;
                }
            }
        } catch (RuntimeException ex) {
            codecErrorCount.incrementAndGet();
            DBG.w("Error draining background video output: " + ex.getMessage());
        } finally {
            stateLock.readLock().unlock();
        }
    }

    private void handleOutputFormatChanged(MediaFormat fmt) {
        if (fmt == null) {
            return;
        }
        int visibleHeight = currentHeight;
        if (fmt.containsKey("crop-bottom") && fmt.containsKey("crop-top")) {
            visibleHeight = fmt.getInteger("crop-bottom") - fmt.getInteger("crop-top") + 1;
        } else if (fmt.containsKey(MediaFormat.KEY_HEIGHT)) {
            visibleHeight = fmt.getInteger(MediaFormat.KEY_HEIGHT);
        }
        int sliceHeight = fmt.containsKey(MediaFormat.KEY_SLICE_HEIGHT)
                ? fmt.getInteger(MediaFormat.KEY_SLICE_HEIGHT)
                : visibleHeight;
        if (sliceHeight < visibleHeight) {
            sliceHeight = visibleHeight;
        }
        if (visibleHeight > 0 && sliceHeight > 0) {
            float computed = (float) visibleHeight / (float) sliceHeight;
            texVMax = Math.min(1.0f, Math.max(0.1f, computed));
            OutputFormatListener listener = formatListener;
            if (listener != null) {
                listener.onOutputVMaxChanged(texVMax);
            }
        }
    }

    private void tickFps() {
        fpsCounter++;
        long now = SystemClock.elapsedRealtime();
        long elapsed = now - lastFpsTickMs;
        if (elapsed >= 1000L) {
            measuredFps = (int) ((fpsCounter * 1000L) / elapsed);
            fpsCounter = 0;
            lastFpsTickMs = now;
        }
    }

    private void requestKeyframeIfCallback() {
        if (keyframeRequestCallback != null) {
            try {
                keyframeRequestCallback.run();
            } catch (RuntimeException ignored) {
            }
        }
    }

    /** Compares a scratch NAL against the stored parameter set without allocating. */
    private static boolean nalsEqual(byte[] scratch, int len, byte[] stored) {
        if (stored == null || stored.length != len) {
            return false;
        }
        for (int i = 0; i < len; i++) {
            if (scratch[i] != stored[i]) {
                return false;
            }
        }
        return true;
    }

    public float[] getTransformMatrixSnapshot() {
        return Arrays.copyOf(transformMatrix, 16);
    }

    /**
     * Copies the 16-entry OES transform into {@code dst16} without allocating;
     * called from the GL thread that renders decoder output, the same thread
     * that last wrote the matrix.
     */
    public void copyTransformMatrixInto(float[] dst16) {
        System.arraycopy(transformMatrix, 0, dst16, 0, 16);
    }

    public float getTexVMax() {
        return texVMax;
    }

    public boolean isConfigured() {
        return configured;
    }

    public boolean hasLatchedOesFrame() {
        return firstOesFrameLatched;
    }

    public int getTotalDecodedFrames() {
        long val = oesRenderedFrames.get();
        return (int) Math.min(Integer.MAX_VALUE, val);
    }

    public long getInputFramesQueued() {
        return inputFramesQueued.get();
    }

    public long getInputFramesDroppedNoBuffer() {
        return inputFramesDroppedNoBuffer.get();
    }

    public long getCodecDecodedFrames() {
        return decodedFramesCount.get();
    }

    public void reconfigure() {
        resetDecoder();
    }

    public long getLastFrameAtMs() {
        return lastFrameAtMs;
    }

    public int getFps() {
        return measuredFps;
    }

    public void resetDecoder() {
        stateLock.writeLock().lock();
        try {
            if (released) {
                return;
            }
            resetCodecLocked();
            lastSps = null;
            lastPps = null;
            firstOesFrameLatched = false;
            pendingSurfaceFrames.set(0);
            requestKeyframeIfCallback();
        } finally {
            stateLock.writeLock().unlock();
        }
    }

    public void release() {
        stateLock.writeLock().lock();
        try {
            released = true;
            SurfaceTexture st = surfaceTexture;
            if (st != null) {
                st.setOnFrameAvailableListener(null);
            }
            surfaceTexture = null;
            outputSurface = null;
            resetCodecLocked();
        } finally {
            stateLock.writeLock().unlock();
        }
    }

    public String toDiagnosticsJson() {
        return "{\"configured\":" + configured
                + ",\"firstOesFrameLatched\":" + firstOesFrameLatched
                + ",\"width\":" + currentWidth
                + ",\"height\":" + currentHeight
                + ",\"fps\":" + measuredFps
                + ",\"configureCount\":" + configureCount.get()
                + ",\"reconfigureCount\":" + reconfigureCount.get()
                + ",\"inputQueued\":" + inputFramesQueued.get()
                + ",\"inputDroppedNoBuffer\":" + inputFramesDroppedNoBuffer.get()
                + ",\"unconfiguredSkipped\":" + unconfiguredFramesSkipped.get()
                + ",\"codecDecoded\":" + decodedFramesCount.get()
                + ",\"oesRendered\":" + oesRenderedFrames.get()
                + ",\"droppedLateOutput\":" + droppedLateOutputFrames.get()
                + ",\"backgroundDrained\":" + backgroundDrainedFrames.get()
                + ",\"codecErrors\":" + codecErrorCount.get() + "}";
    }
}
