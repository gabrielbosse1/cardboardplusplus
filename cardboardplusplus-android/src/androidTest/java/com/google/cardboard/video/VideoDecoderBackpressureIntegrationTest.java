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
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * A/B-measures the non-keyframe dequeue policy on the emulator: the same
 * synthetic H.264 burst is fed to two decoders, one with the 0 us wait that
 * drops a frame whenever the input pool is momentarily empty and one with the
 * production bounded wait that retries while the codec drains. Emulator
 * software-codec timings are CI evidence only; real-device behavior still
 * needs on-device confirmation.
 */
@RunWith(AndroidJUnit4.class)
public class VideoDecoderBackpressureIntegrationTest {

    private static final int TEST_W = 320;
    private static final int TEST_H = 180;
    private static final int FRAMES = 40;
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

    @Test
    public void boundedNonKeyDequeueWaitDoesNotQueueFewerFramesThanZeroWait() throws Exception {
        List<byte[]> stream =
                VideoRenderAndIsolationIntegrationTest.generateSyntheticSbsH264Stream(
                        TEST_W, TEST_H, FRAMES);
        assertTrue("synthetic stream must contain the burst frames", stream.size() >= FRAMES);

        AtomicReference<Throwable> failure = new AtomicReference<>();
        final long[] zeroWaitStats = new long[3];
        final long[] boundedWaitStats = new long[3];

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

                DecoderBench zero = runBurst(stream, 0L);
                DecoderBench bounded = runBurst(stream, 3000L);
                zeroWaitStats[0] = zero.drops;
                zeroWaitStats[1] = zero.queued;
                zeroWaitStats[2] = zero.decoded;
                boundedWaitStats[0] = bounded.drops;
                boundedWaitStats[1] = bounded.queued;
                boundedWaitStats[2] = bounded.decoded;
            } catch (Throwable t) {
                failure.set(t);
            } finally {
                if (pbuf != EGL14.EGL_NO_SURFACE) {
                    EGL14.eglDestroySurface(dpy, pbuf);
                }
                if (ctx != EGL14.EGL_NO_CONTEXT) {
                    EGL14.eglDestroyContext(dpy, ctx);
                }
                if (dpy != EGL14.EGL_NO_DISPLAY) {
                    EGL14.eglTerminate(dpy);
                }
            }
        });
        glThread.start();
        glThread.join(120_000L);
        if (failure.get() != null) {
            throw new AssertionError("backpressure A/B failed", failure.get());
        }

        System.out.printf(
                "dequeue A/B: zeroWait drops=%d queued=%d decoded=%d | "
                        + "boundedWait drops=%d queued=%d decoded=%d%n",
                zeroWaitStats[0], zeroWaitStats[1], zeroWaitStats[2],
                boundedWaitStats[0], boundedWaitStats[1], boundedWaitStats[2]);

        assertTrue("zero-wait decoder must decode frames", zeroWaitStats[2] > 0);
        assertTrue("bounded-wait decoder must decode frames", boundedWaitStats[2] > 0);
        assertTrue("bounded wait must not queue fewer frames than the 0 us wait (queued zero="
                        + zeroWaitStats[1] + " bounded=" + boundedWaitStats[1] + ")",
                boundedWaitStats[1] + A_B_DROP_SLACK >= zeroWaitStats[1]);
        assertTrue("bounded wait must not drop more frames than the 0 us wait (drops zero="
                        + zeroWaitStats[0] + " bounded=" + boundedWaitStats[0] + ")",
                boundedWaitStats[0] <= zeroWaitStats[0] + A_B_DROP_SLACK);
    }

    /**
     * Feeds the whole stream at a pace faster than the codec drains it,
     * releasing one output buffer per few feeds, then drains fully and
     * reports the drop/queue/decode counters.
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
                if (i % 3 == 2) {
                    decoder.drainWithoutRender();
                }
                Thread.sleep(2L);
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
        }
    }

    private static void drainFully(VideoDecoder decoder) throws Exception {
        long deadline = System.currentTimeMillis() + 5000L;
        long lastDecoded = -1;
        while (System.currentTimeMillis() < deadline) {
            decoder.drainWithoutRender();
            long now = decoder.getCodecDecodedFrames();
            if (now == lastDecoded) {
                Thread.sleep(20L);
                now = decoder.getCodecDecodedFrames();
                if (now == lastDecoded) {
                    return;
                }
            }
            lastDecoded = now;
        }
    }
}
