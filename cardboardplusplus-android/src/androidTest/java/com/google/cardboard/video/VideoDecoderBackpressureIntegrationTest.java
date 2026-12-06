package com.google.cardboard.video;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import android.graphics.SurfaceTexture;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.util.Log;
import android.view.Surface;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * End-to-end Android {@link android.media.MediaCodec} backpressure tests for
 * {@link VideoDecoder}:
 * <ul>
 *   <li>Single-pass deterministic verification of stalled input-pool accounting
 *       ({@code dropped + queued == fed}, zero inferred progress while stalled)
 *       and {@code BUFFER_FLAG_END_OF_STREAM} drain completion with an explicit
 *       deadline failure.
 *   <li>Emulator A/B comparison of {@code 0 us} vs {@code 3,000 us} non-keyframe
 *       dequeue waits where every individual burst enforces deterministic
 *       accounting and EOS completion, and raw per-round counters are logged
 *       alongside medians used strictly to absorb CI vCPU scheduling jitter.
 * </ul>
 */
@RunWith(AndroidJUnit4.class)
public class VideoDecoderBackpressureIntegrationTest {

    private static final String TAG = "VideoDecoderBackpressureTest";
    private static final int TEST_W = 320;
    private static final int TEST_H = 180;
    private static final int FRAMES = 40;
    private static final int ROUNDS = 3;
    private static final long A_B_DROP_SLACK = 2L;
    private static final long EOS_DRAIN_TIMEOUT_MS = 5_000L;

    private static final class DecoderBench {
        final long drops;
        final long queued;
        final long decoded;

        DecoderBench(long drops, long queued, long decoded) {
            this.drops = drops;
            this.queued = queued;
            this.decoded = decoded;
        }
    }

    private static long median(long[] samples) {
        long[] copy = samples.clone();
        Arrays.sort(copy);
        return copy[copy.length / 2];
    }

    private interface GlAction {
        void run() throws Exception;
    }

    private static void runOnDedicatedEglThread(GlAction action) throws Exception {
        AtomicReference<Throwable> failure = new AtomicReference<>();
        Thread glThread =
                new Thread(
                        () -> {
                            EGLDisplay dpy = EGL14.EGL_NO_DISPLAY;
                            EGLContext ctx = EGL14.EGL_NO_CONTEXT;
                            EGLSurface pbuf = EGL14.EGL_NO_SURFACE;
                            try {
                                dpy = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
                                int[] vers = new int[2];
                                assertTrue(EGL14.eglInitialize(dpy, vers, 0, vers, 1));
                                int[] cfgAttrs = {
                                    EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                                    EGL14.EGL_RED_SIZE, 8,
                                    EGL14.EGL_GREEN_SIZE, 8,
                                    EGL14.EGL_BLUE_SIZE, 8,
                                    EGL14.EGL_ALPHA_SIZE, 8,
                                    EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT,
                                    EGL14.EGL_NONE
                                };
                                EGLConfig[] cfgs = new EGLConfig[1];
                                int[] numCfg = new int[1];
                                assertTrue(
                                        EGL14.eglChooseConfig(
                                                dpy, cfgAttrs, 0, cfgs, 0, 1, numCfg, 0));
                                int[] ctxAttrs = {
                                    EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE
                                };
                                ctx =
                                        EGL14.eglCreateContext(
                                                dpy, cfgs[0], EGL14.EGL_NO_CONTEXT, ctxAttrs, 0);
                                int[] pbufAttrs = {
                                    EGL14.EGL_WIDTH,
                                    TEST_W,
                                    EGL14.EGL_HEIGHT,
                                    TEST_H,
                                    EGL14.EGL_NONE
                                };
                                pbuf = EGL14.eglCreatePbufferSurface(dpy, cfgs[0], pbufAttrs, 0);
                                assertTrue(EGL14.eglMakeCurrent(dpy, pbuf, pbuf, ctx));

                                action.run();
                            } catch (Throwable t) {
                                failure.set(t);
                            } finally {
                                if (dpy != EGL14.EGL_NO_DISPLAY) {
                                    EGL14.eglMakeCurrent(
                                            dpy,
                                            EGL14.EGL_NO_SURFACE,
                                            EGL14.EGL_NO_SURFACE,
                                            EGL14.EGL_NO_CONTEXT);
                                    if (pbuf != EGL14.EGL_NO_SURFACE) {
                                        EGL14.eglDestroySurface(dpy, pbuf);
                                    }
                                    if (ctx != EGL14.EGL_NO_CONTEXT) {
                                        EGL14.eglDestroyContext(dpy, ctx);
                                    }
                                    EGL14.eglTerminate(dpy);
                                }
                            }
                        },
                        "CbppDecoderBackpressureGl");
        glThread.start();
        glThread.join(120_000L);
        if (glThread.isAlive()) {
            fail("Timed out waiting for dedicated EGL decoder test thread to finish");
        }
        if (failure.get() != null) {
            throw new AssertionError("VideoDecoder backpressure test failed", failure.get());
        }
    }

    @Test
    public void stalledInputPoolAndEosDrainObeyDeterministicAccountingWithoutMedians()
            throws Exception {
        List<byte[]> stream =
                VideoRenderAndIsolationIntegrationTest.generateSyntheticSbsH264Stream(
                        TEST_W, TEST_H, 16);
        assertTrue("synthetic stream must contain keyframe + non-keyframe", stream.size() >= 2);
        byte[] keyframeSample = stream.get(0);
        byte[] nonKeySample = stream.get(1);
        assertTrue("first synthetic access unit must be a keyframe",
                H264NalParser.isKeyframe(keyframeSample, keyframeSample.length));
        assertFalse("second synthetic access unit must be a non-keyframe",
                H264NalParser.isKeyframe(nonKeySample, nonKeySample.length));

        runOnDedicatedEglThread(
                () -> {
                    int[] texIds = new int[1];
                    GLES20.glGenTextures(1, texIds, 0);
                    int texId = texIds[0];
                    assertTrue(texId > 0);
                    GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texId);
                    GLES20.glTexParameteri(
                            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
                            GLES20.GL_TEXTURE_MIN_FILTER,
                            GLES20.GL_LINEAR);
                    GLES20.glTexParameteri(
                            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
                            GLES20.GL_TEXTURE_MAG_FILTER,
                            GLES20.GL_LINEAR);
                    SurfaceTexture st = new SurfaceTexture(texId);
                    st.setDefaultBufferSize(TEST_W, TEST_H);
                    Surface surface = new Surface(st);
                    VideoDecoder decoder = new VideoDecoder(surface, st, null, 0L);
                    try {
                        int fed = 0;
                        decoder.feedFrame(keyframeSample);
                        fed++;
                        // Drive both MediaCodec's input slots and its internal output queue
                        // to full backpressure stall (undrained output) until 8 consecutive
                        // 5 ms-spaced feeds all drop with zero additional queued frames.
                        final int saturationCap = 256;
                        int consecutiveDrops = 0;
                        for (int i = 0; i < saturationCap && consecutiveDrops < 8; i++) {
                            long prevQueued = decoder.getInputFramesQueued();
                            decoder.feedFrame(nonKeySample);
                            fed++;
                            if (decoder.getInputFramesQueued() == prevQueued) {
                                consecutiveDrops++;
                                Thread.sleep(5L);
                            } else {
                                consecutiveDrops = 0;
                            }
                        }
                        long queuedAtStall = decoder.getInputFramesQueued();
                        long droppedAtStall = decoder.getInputFramesDroppedNoBuffer();
                        assertEquals(
                                "Pipeline must reach full backpressure stall within cap (queued="
                                        + queuedAtStall
                                        + " dropped="
                                        + droppedAtStall
                                        + ")",
                                8,
                                consecutiveDrops);
                        assertEquals(
                                "Exact accounting at saturation",
                                (long) fed,
                                queuedAtStall + droppedAtStall);

                        // While output remains undrained (stalled consumer), feeding non-keyframes
                        // must infer zero additional queued or decoded frames.
                        final int extraStalledFeeds = 4;
                        for (int k = 0; k < extraStalledFeeds; k++) {
                            decoder.feedFrame(nonKeySample);
                            fed++;
                        }
                        assertEquals(
                                "Stalled decoder must not queue additional frames",
                                queuedAtStall,
                                decoder.getInputFramesQueued());
                        assertEquals(
                                "Stalled decoder must count every rejected frame as dropped",
                                droppedAtStall + extraStalledFeeds,
                                decoder.getInputFramesDroppedNoBuffer());
                        assertEquals(
                                "dropped + queued must equal fed after stalled burst",
                                (long) fed,
                                decoder.getInputFramesQueued()
                                        + decoder.getInputFramesDroppedNoBuffer());
                        assertEquals(
                                "No decoded frames may be counted before output drain",
                                0L,
                                decoder.getCodecDecodedFrames());
                        assertFalse(decoder.isOutputEosReached());

                        // Deterministically drain all queued frames via BUFFER_FLAG_END_OF_STREAM.
                        drainUntilEndOfStream(decoder, fed, EOS_DRAIN_TIMEOUT_MS);
                        assertTrue(decoder.isOutputEosReached());
                        assertEquals(
                                "Contiguous queued prefix before stall must decode completely",
                                queuedAtStall,
                                decoder.getCodecDecodedFrames());
                    } finally {
                        decoder.release();
                        surface.release();
                        st.release();
                        GLES20.glDeleteTextures(1, texIds, 0);
                    }
                });
    }

    @Test
    public void boundedNonKeyDequeueWaitDoesNotQueueFewerFramesThanZeroWait() throws Exception {
        List<byte[]> stream =
                VideoRenderAndIsolationIntegrationTest.generateSyntheticSbsH264Stream(
                        TEST_W, TEST_H, FRAMES);
        assertTrue("synthetic stream must contain the burst frames", stream.size() >= FRAMES);

        final long[] zeroDrops = new long[ROUNDS];
        final long[] zeroQueued = new long[ROUNDS];
        final long[] zeroDecoded = new long[ROUNDS];
        final long[] boundedDrops = new long[ROUNDS];
        final long[] boundedQueued = new long[ROUNDS];
        final long[] boundedDecoded = new long[ROUNDS];

        runOnDedicatedEglThread(
                () -> {
                    // Warm up Codec2 / media.swcodec and ART JIT; warmup itself enforces
                    // exact accounting and deterministic EOS completion.
                    runBurst(stream, 3000L);

                    for (int r = 0; r < ROUNDS; r++) {
                        DecoderBench zero;
                        DecoderBench bounded;
                        if ((r & 1) == 0) {
                            zero = runBurst(stream, 0L);
                            bounded = runBurst(stream, 3000L);
                        } else {
                            bounded = runBurst(stream, 3000L);
                            zero = runBurst(stream, 0L);
                        }
                        zeroDrops[r] = zero.drops;
                        zeroQueued[r] = zero.queued;
                        zeroDecoded[r] = zero.decoded;
                        boundedDrops[r] = bounded.drops;
                        boundedQueued[r] = bounded.queued;
                        boundedDecoded[r] = bounded.decoded;

                        String roundMsg =
                                String.format(
                                        "dequeue raw round %d: zeroWait(drops=%d queued=%d"
                                                + " decoded=%d) boundedWait(drops=%d queued=%d"
                                                + " decoded=%d)",
                                        r,
                                        zero.drops,
                                        zero.queued,
                                        zero.decoded,
                                        bounded.drops,
                                        bounded.queued,
                                        bounded.decoded);
                        Log.i(TAG, roundMsg);
                        System.out.println(roundMsg);
                    }
                });

        long medZeroDrops = median(zeroDrops);
        long medZeroQueued = median(zeroQueued);
        long medZeroDecoded = median(zeroDecoded);
        long medBoundedDrops = median(boundedDrops);
        long medBoundedQueued = median(boundedQueued);
        long medBoundedDecoded = median(boundedDecoded);

        String summary =
                String.format(
                        "dequeue A/B: zeroWait drops=%d queued=%d decoded=%d |"
                                + " boundedWait drops=%d queued=%d decoded=%d |"
                                + " rawZeroDrops=%s rawBoundedDrops=%s"
                                + " rawZeroQueued=%s rawBoundedQueued=%s"
                                + " rawZeroDecoded=%s rawBoundedDecoded=%s",
                        medZeroDrops,
                        medZeroQueued,
                        medZeroDecoded,
                        medBoundedDrops,
                        medBoundedQueued,
                        medBoundedDecoded,
                        Arrays.toString(zeroDrops),
                        Arrays.toString(boundedDrops),
                        Arrays.toString(zeroQueued),
                        Arrays.toString(boundedQueued),
                        Arrays.toString(zeroDecoded),
                        Arrays.toString(boundedDecoded));
        Log.i(TAG, summary);
        System.out.println(summary);

        assertTrue("bounded wait must not queue fewer frames than the 0 us wait (queued zero="
                        + Arrays.toString(zeroQueued)
                        + " bounded="
                        + Arrays.toString(boundedQueued)
                        + ")",
                medBoundedQueued + A_B_DROP_SLACK >= medZeroQueued);
        assertTrue("bounded wait must not drop more frames than the 0 us wait (drops zero="
                        + Arrays.toString(zeroDrops)
                        + " bounded="
                        + Arrays.toString(boundedDrops)
                        + ")",
                medBoundedDrops <= medZeroDrops + A_B_DROP_SLACK);
    }

    /**
     * Feeds the synthetic burst back-to-back while draining every second frame,
     * signals {@code BUFFER_FLAG_END_OF_STREAM}, awaits deterministic output EOS,
     * and asserts exact per-burst invariants without relying on multi-round medians.
     */
    private static DecoderBench runBurst(List<byte[]> stream, long nonKeyTimeoutUs)
            throws Exception {
        int[] texIds = new int[1];
        GLES20.glGenTextures(1, texIds, 0);
        int texId = texIds[0];
        assertTrue(texId > 0);
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texId);
        GLES20.glTexParameteri(
                GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR);
        GLES20.glTexParameteri(
                GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR);
        SurfaceTexture st = new SurfaceTexture(texId);
        st.setDefaultBufferSize(TEST_W, TEST_H);
        Surface surface = new Surface(st);
        VideoDecoder decoder = new VideoDecoder(surface, st, null, nonKeyTimeoutUs);
        try {
            int fed = 0;
            for (int i = 0; i < FRAMES; i++) {
                decoder.feedFrame(stream.get(i));
                fed++;
                if ((i & 1) == 1) {
                    decoder.drainWithoutRender();
                }
            }
            long queued = decoder.getInputFramesQueued();
            long dropped = decoder.getInputFramesDroppedNoBuffer();
            assertEquals(
                    "dropped + queued must equal fed for synthetic stream starting with IDR"
                            + " (timeoutUs="
                            + nonKeyTimeoutUs
                            + " fed="
                            + fed
                            + " queued="
                            + queued
                            + " dropped="
                            + dropped
                            + ")",
                    (long) fed,
                    queued + dropped);
            assertTrue("Burst must queue at least the initial keyframe", queued > 0);

            drainUntilEndOfStream(decoder, fed, EOS_DRAIN_TIMEOUT_MS);

            long decoded = decoder.getCodecDecodedFrames();
            assertTrue("MediaCodec output EOS must be reached", decoder.isOutputEosReached());
            assertTrue(
                    "Decoded frame count must be positive and not exceed queued frames (decoded="
                            + decoded
                            + " queued="
                            + queued
                            + ")",
                    decoded > 0 && decoded <= queued);
            return new DecoderBench(dropped, queued, decoded);
        } finally {
            decoder.release();
            surface.release();
            st.release();
            GLES20.glDeleteTextures(1, texIds, 0);
        }
    }

    private static void drainUntilEndOfStream(
            VideoDecoder decoder, int fedFrames, long timeoutMs) throws InterruptedException {
        long deadlineMs = System.currentTimeMillis() + timeoutMs;
        boolean eosQueued = false;
        while (System.currentTimeMillis() < deadlineMs) {
            decoder.drainWithoutRender();
            if (decoder.signalEndOfStream(20_000L)) {
                eosQueued = true;
                break;
            }
            Thread.sleep(5L);
        }
        if (!eosQueued) {
            fail(
                    "Timed out queuing BUFFER_FLAG_END_OF_STREAM within "
                            + timeoutMs
                            + "ms: fed="
                            + fedFrames
                            + " queued="
                            + decoder.getInputFramesQueued()
                            + " dropped="
                            + decoder.getInputFramesDroppedNoBuffer()
                            + " decoded="
                            + decoder.getCodecDecodedFrames());
        }

        while (System.currentTimeMillis() < deadlineMs) {
            decoder.drainWithoutRender();
            if (decoder.isOutputEosReached()) {
                return;
            }
            Thread.sleep(5L);
        }
        fail(
                "Timed out waiting for MediaCodec BUFFER_FLAG_END_OF_STREAM within "
                        + timeoutMs
                        + "ms: fed="
                        + fedFrames
                        + " queued="
                        + decoder.getInputFramesQueued()
                        + " dropped="
                        + decoder.getInputFramesDroppedNoBuffer()
                        + " decoded="
                        + decoder.getCodecDecodedFrames()
                        + " eos="
                        + decoder.isOutputEosReached());
    }
}
