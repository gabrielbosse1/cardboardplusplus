package com.google.cardboard.video;

import static org.junit.Assert.assertTrue;

import android.graphics.SurfaceTexture;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.view.Surface;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * A/B-measures the non-keyframe dequeue policy on the emulator: the same
 * synthetic H.264 burst is fed unpaced to two decoders, one with the 0 us wait
 * that drops a frame whenever the input pool is momentarily empty and one with
 * the production bounded wait that retries while the codec drains. Runs one
 * warmup pass plus three counterbalanced paired rounds and compares medians so
 * transient hypervisor vCPU preemptions on CI runners do not skew one arm.
 */
@RunWith(AndroidJUnit4.class)
public class VideoDecoderBackpressureIntegrationTest {

    private static final int TEST_W = 320;
    private static final int TEST_H = 180;
    private static final int FRAMES = 40;
    private static final int ROUNDS = 3;
    private static final long A_B_DROP_SLACK = 2;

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

    @Test
    public void boundedNonKeyDequeueWaitDoesNotQueueFewerFramesThanZeroWait() throws Exception {
        List<byte[]> stream =
                VideoRenderAndIsolationIntegrationTest.generateSyntheticSbsH264Stream(
                        TEST_W, TEST_H, FRAMES);
        assertTrue("synthetic stream must contain the burst frames", stream.size() >= FRAMES);

        AtomicReference<Throwable> failure = new AtomicReference<>();
        final long[] zeroDrops = new long[ROUNDS];
        final long[] zeroQueued = new long[ROUNDS];
        final long[] zeroDecoded = new long[ROUNDS];
        final long[] boundedDrops = new long[ROUNDS];
        final long[] boundedQueued = new long[ROUNDS];
        final long[] boundedDecoded = new long[ROUNDS];

        Thread glThread = new Thread(() -> {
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
                assertTrue(EGL14.eglChooseConfig(dpy, cfgAttrs, 0, cfgs, 0, 1, numCfg, 0));
                int[] ctxAttrs = {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE};
                ctx = EGL14.eglCreateContext(dpy, cfgs[0], EGL14.EGL_NO_CONTEXT, ctxAttrs, 0);
                int[] pbufAttrs = {
                    EGL14.EGL_WIDTH, TEST_W, EGL14.EGL_HEIGHT, TEST_H, EGL14.EGL_NONE
                };
                pbuf = EGL14.eglCreatePbufferSurface(dpy, cfgs[0], pbufAttrs, 0);
                assertTrue(EGL14.eglMakeCurrent(dpy, pbuf, pbuf, ctx));

                // Warm up Codec2 / media.swcodec and ART JIT before timed A/B rounds.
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
                }
            } catch (Throwable t) {
                failure.set(t);
            } finally {
                if (dpy != EGL14.EGL_NO_DISPLAY) {
                    EGL14.eglMakeCurrent(
                            dpy, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
                    if (pbuf != EGL14.EGL_NO_SURFACE) {
                        EGL14.eglDestroySurface(dpy, pbuf);
                    }
                    if (ctx != EGL14.EGL_NO_CONTEXT) {
                        EGL14.eglDestroyContext(dpy, ctx);
                    }
                    EGL14.eglTerminate(dpy);
                }
            }
        });
        glThread.start();
        glThread.join(120_000L);
        if (failure.get() != null) {
            throw new AssertionError("backpressure A/B failed", failure.get());
        }

        long medZeroDrops = median(zeroDrops);
        long medZeroQueued = median(zeroQueued);
        long medZeroDecoded = median(zeroDecoded);
        long medBoundedDrops = median(boundedDrops);
        long medBoundedQueued = median(boundedQueued);
        long medBoundedDecoded = median(boundedDecoded);

        System.out.printf(
                "dequeue A/B: zeroWait drops=%d queued=%d decoded=%d | "
                        + "boundedWait drops=%d queued=%d decoded=%d%n",
                medZeroDrops, medZeroQueued, medZeroDecoded,
                medBoundedDrops, medBoundedQueued, medBoundedDecoded);

        assertTrue("zero-wait decoder must decode frames", medZeroDecoded > 0);
        assertTrue("bounded-wait decoder must decode frames", medBoundedDecoded > 0);
        assertTrue("bounded wait must not queue fewer frames than the 0 us wait (queued zero="
                        + medZeroQueued + " bounded=" + medBoundedQueued + ")",
                medBoundedQueued + A_B_DROP_SLACK >= medZeroQueued);
        assertTrue("bounded wait must not drop more frames than the 0 us wait (drops zero="
                        + medZeroDrops + " bounded=" + medBoundedDrops + ")",
                medBoundedDrops <= medZeroDrops + A_B_DROP_SLACK);
    }

    /**
     * Feeds the whole stream back-to-back faster than the codec drains its
     * input pool while keeping output buffers drained, then drains remaining
     * decoded frames and reports drop/queue/decode counters.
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
        VideoDecoder decoder =
                new VideoDecoder(surface, st, null, nonKeyTimeoutUs);
        try {
            int fed = 0;
            for (int i = 0; i < FRAMES; i++) {
                decoder.feedFrame(stream.get(i));
                fed++;
                if ((i & 1) == 1) {
                    decoder.drainWithoutRender();
                }
            }
            drainFully(decoder);
            long dropped = decoder.getInputFramesDroppedNoBuffer();
            long queued = decoder.getInputFramesQueued();
            long decoded = decoder.getCodecDecodedFrames();
            assertTrue("every fed frame must be queued or counted as dropped (fed="
                            + fed + " queued=" + queued + " dropped=" + dropped + ")",
                    queued + dropped >= fed);
            return new DecoderBench(dropped, queued, decoded);
        } finally {
            decoder.release();
            surface.release();
            st.release();
            GLES20.glDeleteTextures(1, texIds, 0);
        }
    }

    private static void drainFully(VideoDecoder decoder) throws Exception {
        long queued = decoder.getInputFramesQueued();
        if (queued <= 0) {
            return;
        }
        long nowMs = System.currentTimeMillis();
        long firstFrameDeadline = nowMs + 2000L;
        long totalDeadline = nowMs + 5000L;
        long lastDecoded = -1;
        int idlePolls = 0;
        while (System.currentTimeMillis() < totalDeadline) {
            decoder.drainWithoutRender();
            long decoded = decoder.getCodecDecodedFrames();
            if (decoded >= queued) {
                return;
            }
            if (decoded == 0 && System.currentTimeMillis() < firstFrameDeadline) {
                Thread.sleep(10L);
                continue;
            }
            if (decoded == lastDecoded) {
                idlePolls++;
                if (idlePolls >= 3) {
                    return;
                }
                Thread.sleep(20L);
            } else {
                lastDecoded = decoded;
                idlePolls = 0;
                Thread.sleep(5L);
            }
        }
    }
}
