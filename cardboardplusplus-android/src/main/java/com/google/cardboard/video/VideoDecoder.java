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
import java.util.function.LongSupplier;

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

    /**
     * Package-private codec seam allowing deterministic unit tests to exercise
     * {@link VideoDecoder}'s dequeue timeout, backpressure accounting, and EOS
     * state machine without unmocked Android framework stubs.
     */
    interface CodecBackend {
        boolean isTargetReady(Surface currentSurface);

        void configureAndStart(
                byte[] sps, byte[] pps, int width, int height, Surface targetSurface)
                throws IOException;

        void setOutputSurface(Surface newSurface);

        int dequeueInputBuffer(long timeoutUs);

        ByteBuffer getInputBuffer(int index);

        void queueInputBuffer(
                int index, int offset, int size, long presentationTimeUs, int flags);

        /** Writes {@code sizeOutFlagsOut[0] = size} and {@code sizeOutFlagsOut[1] = flags}. */
        int dequeueOutputBuffer(long timeoutUs, int[] sizeOutFlagsOut);

        float computeOutputVMax(int fallbackHeight);

        void releaseOutputBuffer(int index, boolean render);

        void stopAndRelease();
    }

    private static final class AndroidMediaCodecBackend implements CodecBackend {
        private MediaCodec codec;
        private final MediaCodec.BufferInfo bufferInfo = new MediaCodec.BufferInfo();

        @Override
        public boolean isTargetReady(Surface currentSurface) {
            return currentSurface != null && currentSurface.isValid();
        }

        @Override
        public void configureAndStart(
                byte[] sps, byte[] pps, int width, int height, Surface targetSurface)
                throws IOException {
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
        }

        @Override
        public void setOutputSurface(Surface newSurface) {
            codec.setOutputSurface(newSurface);
        }

        @Override
        public int dequeueInputBuffer(long timeoutUs) {
            return codec.dequeueInputBuffer(timeoutUs);
        }

        @Override
        public ByteBuffer getInputBuffer(int index) {
            return codec.getInputBuffer(index);
        }

        @Override
        public void queueInputBuffer(
                int index, int offset, int size, long presentationTimeUs, int flags) {
            codec.queueInputBuffer(index, offset, size, presentationTimeUs, flags);
        }

        @Override
        public int dequeueOutputBuffer(long timeoutUs, int[] sizeOutFlagsOut) {
            int idx = codec.dequeueOutputBuffer(bufferInfo, timeoutUs);
            if (idx >= 0) {
                sizeOutFlagsOut[0] = bufferInfo.size;
                sizeOutFlagsOut[1] = bufferInfo.flags;
            }
            return idx;
        }

        @Override
        public float computeOutputVMax(int fallbackHeight) {
            MediaFormat fmt = codec.getOutputFormat();
            if (fmt == null) {
                return -1.0f;
            }
            int visibleHeight = fallbackHeight;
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
                return Math.min(1.0f, Math.max(0.1f, computed));
            }
            return -1.0f;
        }

        @Override
        public void releaseOutputBuffer(int index, boolean render) {
            codec.releaseOutputBuffer(index, render);
        }

        @Override
        public void stopAndRelease() {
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
    }

    private final ReentrantReadWriteLock stateLock = new ReentrantReadWriteLock();
    private final Runnable keyframeRequestCallback;
    private final CodecBackend backend;
    private final LongSupplier clockMs;

    private boolean codecActive = false;
    private volatile Surface outputSurface;
    private volatile SurfaceTexture surfaceTexture;
    private volatile OutputFormatListener formatListener;

    private volatile boolean configured = false;
    private volatile boolean released = false;
    private volatile boolean outputEosReached = false;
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

    // Shared 2-int scratch [size, flags] for the GL thread, which is the only
    // caller of updateVideoTexture and drainWithoutRender.
    private final int[] outMetaScratch = new int[2];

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
    private volatile long lastFpsTickMs;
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
        this(
                new AndroidMediaCodecBackend(),
                surface,
                surfaceTexture,
                keyframeRequestCallback,
                nonKeyDequeueTimeoutUs,
                SystemClock::elapsedRealtime);
    }

    VideoDecoder(
            CodecBackend customBackend,
            Runnable keyframeRequestCallback,
            long nonKeyDequeueTimeoutUs,
            LongSupplier clockMs) {
        this(
                customBackend,
                null,
                null,
                keyframeRequestCallback,
                nonKeyDequeueTimeoutUs,
                clockMs);
    }

    private VideoDecoder(
            CodecBackend backend,
            Surface surface,
            SurfaceTexture surfaceTexture,
            Runnable keyframeRequestCallback,
            long nonKeyDequeueTimeoutUs,
            LongSupplier clockMs) {
        this.backend = backend;
        this.keyframeRequestCallback = keyframeRequestCallback;
        this.nonKeyDequeueTimeoutUs = Math.max(0L, nonKeyDequeueTimeoutUs);
        this.clockMs = clockMs;
        this.lastFpsTickMs = clockMs.getAsLong();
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

            if (codecActive && configured && newSurface != null && newSurface.isValid()) {
                try {
                    backend.setOutputSurface(newSurface);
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
                    long now = clockMs.getAsLong();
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
            if (released || !configured || !codecActive) {
                return;
            }
            long timeoutUs = isKey ? KEYFRAME_DEQUEUE_TIMEOUT_US : nonKeyDequeueTimeoutUs;
            int inIdx = backend.dequeueInputBuffer(timeoutUs);
            if (inIdx < 0) {
                inputFramesDroppedNoBuffer.incrementAndGet();
                if (isKey) {
                    requestKeyframeIfCallback();
                }
                return;
            }

            ByteBuffer codecIn = backend.getInputBuffer(inIdx);
            if (codecIn == null || codecIn.capacity() < length) {
                backend.queueInputBuffer(inIdx, 0, 0, 0L, 0);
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
            backend.queueInputBuffer(inIdx, 0, length, pts, flags);
            lastFrameAtMs = clockMs.getAsLong();
            inputFramesQueued.incrementAndGet();
        } catch (IllegalStateException ex) {
            codecErrorCount.incrementAndGet();
            DBG.e("MediaCodec input error, scheduling recovery", ex);
            recoverFromCodecError();
        } finally {
            stateLock.readLock().unlock();
        }
    }

    /**
     * Enqueues a 0-byte {@link MediaCodec#BUFFER_FLAG_END_OF_STREAM} marker so
     * tests and bounded drain callers can await deterministic codec completion
     * instead of polling for idle output.
     *
     * @return {@code true} if the EOS input buffer was queued; {@code false} if
     *     no input slot became available within {@code timeoutUs} or the codec
     *     is not configured.
     */
    boolean signalEndOfStream(long timeoutUs) {
        stateLock.readLock().lock();
        try {
            if (released || !configured || !codecActive) {
                return false;
            }
            int inIdx = backend.dequeueInputBuffer(Math.max(0L, timeoutUs));
            if (inIdx < 0) {
                return false;
            }
            long pts = nextPtsUs;
            backend.queueInputBuffer(
                    inIdx, 0, 0, pts, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
            return true;
        } catch (IllegalStateException ex) {
            codecErrorCount.incrementAndGet();
            return false;
        } finally {
            stateLock.readLock().unlock();
        }
    }

    boolean isOutputEosReached() {
        return outputEosReached;
    }

    private boolean configureLocked(byte[] sps, byte[] pps, boolean isReconfigure) {
        Surface targetSurface = this.outputSurface;
        if (!backend.isTargetReady(targetSurface)) {
            return false;
        }

        int[] dims = H264NalParser.parseSpsDimensions(sps);
        int width = (dims != null && dims[0] >= 64 && dims[0] <= 7680)
                ? dims[0] : AppConstants.DEFAULT_VIDEO_WIDTH;
        int height = (dims != null && dims[1] >= 64 && dims[1] <= 7680)
                ? dims[1] : AppConstants.DEFAULT_VIDEO_HEIGHT;

        resetCodecLocked();

        try {
            backend.configureAndStart(sps, pps, width, height, targetSurface);
            this.codecActive = true;
            this.outputEosReached = false;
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
        outputEosReached = false;
        if (codecActive) {
            backend.stopAndRelease();
            codecActive = false;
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
            if (released || !configured || !codecActive || surfaceTexture == null) {
                return false;
            }

            int[] meta = outMetaScratch;
            int latestOutIdx = -1;
            while (true) {
                int outIdx = backend.dequeueOutputBuffer(0L, meta);
                if (outIdx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                    break;
                } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    refreshOutputFormat();
                } else if (outIdx >= 0) {
                    int size = meta[0];
                    int flags = meta[1];
                    boolean isEos = (flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                    if (isEos) {
                        outputEosReached = true;
                    }
                    if (size > 0 || !isEos) {
                        decodedFramesCount.incrementAndGet();
                    }
                    if (size > 0) {
                        if (latestOutIdx >= 0) {
                            backend.releaseOutputBuffer(latestOutIdx, false);
                            droppedLateOutputFrames.incrementAndGet();
                        }
                        latestOutIdx = outIdx;
                    } else {
                        backend.releaseOutputBuffer(outIdx, false);
                    }
                } else {
                    break;
                }
            }

            if (latestOutIdx >= 0) {
                backend.releaseOutputBuffer(latestOutIdx, true);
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
            if (released || !configured || !codecActive) {
                return;
            }
            int[] meta = outMetaScratch;
            while (true) {
                int outIdx = backend.dequeueOutputBuffer(0L, meta);
                if (outIdx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                    break;
                } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    refreshOutputFormat();
                } else if (outIdx >= 0) {
                    int size = meta[0];
                    int flags = meta[1];
                    boolean isEos = (flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                    if (isEos) {
                        outputEosReached = true;
                    }
                    if (size > 0 || !isEos) {
                        decodedFramesCount.incrementAndGet();
                        backgroundDrainedFrames.incrementAndGet();
                    }
                    backend.releaseOutputBuffer(outIdx, false);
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

    private void refreshOutputFormat() {
        float computed = backend.computeOutputVMax(currentHeight);
        if (computed > 0.0f) {
            texVMax = computed;
            OutputFormatListener listener = formatListener;
            if (listener != null) {
                listener.onOutputVMaxChanged(texVMax);
            }
        }
    }

    private void tickFps() {
        fpsCounter++;
        long now = clockMs.getAsLong();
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
