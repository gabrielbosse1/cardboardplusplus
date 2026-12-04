package com.google.cardboard.video;

import static org.junit.Assert.*;

import android.Manifest;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.SurfaceTexture;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.view.Surface;
import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.rule.GrantPermissionRule;
import com.google.cardboard.VrActivity;
import com.google.cardboard.core.AppConstants;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Rule;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * End-to-end Android emulator and device integration tests for the H.264 video
 * receive, Annex-B reassembly, MediaCodec decode, OpenGL ES OES rendering, and
 * SteamVR-vs-Camera mode isolation pipeline using deterministic synthetic frames.
 */
@RunWith(AndroidJUnit4.class)
public class VideoRenderAndIsolationIntegrationTest {

    @Rule
    public final GrantPermissionRule cameraPermRule =
            GrantPermissionRule.grant(Manifest.permission.CAMERA);

    private static final int TEST_W = 320;
    private static final int TEST_H = 180;
    private static final int MAX_UDP_PAYLOAD = 1400;

    private static final String OES_VS =
            "attribute vec2 a_Position;\n"
                    + "attribute vec2 a_TexCoord;\n"
                    + "uniform mat4 u_TexTransform;\n"
                    + "varying vec2 v_TexCoord;\n"
                    + "void main() {\n"
                    + "  gl_Position = vec4(a_Position, 0.0, 1.0);\n"
                    + "  v_TexCoord = (u_TexTransform * vec4(a_TexCoord, 0.0, 1.0)).xy;\n"
                    + "}\n";

    private static final String OES_FS =
            "#extension GL_OES_EGL_image_external : require\n"
                    + "precision mediump float;\n"
                    + "varying vec2 v_TexCoord;\n"
                    + "uniform samplerExternalOES u_Texture;\n"
                    + "void main() {\n"
                    + "  gl_FragColor = texture2D(u_Texture, v_TexCoord);\n"
                    + "}\n";

    /**
     * Generates a genuine Annex-B H.264 stream (SPS + PPS + IDR + P frames)
     * with left half bright Red and right half bright Green using Android's
     * built-in AVC encoder and zero external/private media assets.
     */
    public static List<byte[]> generateSyntheticSbsH264Stream(int width, int height, int frameCount)
            throws Exception {
        MediaCodec encoder = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
        List<byte[]> accessUnits = new ArrayList<>();
        Surface inputSurface = null;
        try {
            MediaFormat format =
                    MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height);
            format.setInteger(
                    MediaFormat.KEY_COLOR_FORMAT,
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
            format.setInteger(MediaFormat.KEY_BIT_RATE, 2_000_000);
            format.setInteger(MediaFormat.KEY_FRAME_RATE, 30);
            format.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1);
            encoder.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
            inputSurface = encoder.createInputSurface();
            encoder.start();

            Paint leftRed = new Paint();
            leftRed.setColor(Color.rgb(255, 0, 0));
            leftRed.setStyle(Paint.Style.FILL);
            Paint rightGreen = new Paint();
            rightGreen.setColor(Color.rgb(0, 255, 0));
            rightGreen.setStyle(Paint.Style.FILL);

            byte[] csd = null;
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();

            for (int i = 0; i < frameCount; i++) {
                Canvas canvas = inputSurface.lockCanvas(null);
                canvas.drawRect(0, 0, width / 2f, height, leftRed);
                canvas.drawRect(width / 2f, 0, width, height, rightGreen);
                inputSurface.unlockCanvasAndPost(canvas);
                Thread.sleep(20L);
                csd = drainEncoderAvailable(encoder, info, csd, accessUnits, false);
            }

            encoder.signalEndOfInputStream();
            drainEncoderAvailable(encoder, info, csd, accessUnits, true);
        } finally {
            if (inputSurface != null) {
                inputSurface.release();
            }
            try {
                encoder.stop();
            } catch (Exception ignored) {
            }
            encoder.release();
        }
        assertFalse("Synthetic H.264 encoder must emit access units", accessUnits.isEmpty());
        return accessUnits;
    }

    private static byte[] drainEncoderAvailable(
            MediaCodec encoder,
            MediaCodec.BufferInfo info,
            byte[] cachedCsd,
            List<byte[]> outUnits,
            boolean waitForEos) {
        long deadline = System.currentTimeMillis() + 3000L;
        while (System.currentTimeMillis() < deadline) {
            int outIdx = encoder.dequeueOutputBuffer(info, 15_000L);
            if (outIdx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                if (!waitForEos) {
                    break;
                }
                continue;
            }
            if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                MediaFormat ofmt = encoder.getOutputFormat();
                ByteBuffer csd0 = ofmt.getByteBuffer("csd-0");
                ByteBuffer csd1 = ofmt.getByteBuffer("csd-1");
                if (csd0 != null && csd1 != null) {
                    ByteBuffer c0 = csd0.duplicate();
                    ByteBuffer c1 = csd1.duplicate();
                    byte[] merged = new byte[c0.remaining() + c1.remaining()];
                    c0.get(merged, 0, c0.remaining());
                    c1.get(merged, merged.length - c1.remaining(), c1.remaining());
                    cachedCsd = merged;
                }
                continue;
            }
            if (outIdx >= 0) {
                ByteBuffer ob = encoder.getOutputBuffer(outIdx);
                if (ob != null && info.size > 0) {
                    ob.position(info.offset);
                    ob.limit(info.offset + info.size);
                    byte[] data = new byte[info.size];
                    ob.get(data);
                    if ((info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                        cachedCsd = data;
                    } else {
                        boolean isKey = (info.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0;
                        if (isKey && cachedCsd != null && !containsSps(data)) {
                            byte[] withCsd = new byte[cachedCsd.length + data.length];
                            System.arraycopy(cachedCsd, 0, withCsd, 0, cachedCsd.length);
                            System.arraycopy(data, 0, withCsd, cachedCsd.length, data.length);
                            outUnits.add(withCsd);
                        } else {
                            outUnits.add(data);
                        }
                    }
                }
                boolean eos = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                encoder.releaseOutputBuffer(outIdx, false);
                if (eos) {
                    break;
                }
            }
        }
        return cachedCsd;
    }

    private static boolean containsSps(byte[] au) {
        for (int[] span : H264NalParser.splitAccessUnit(au, au.length)) {
            if (H264NalParser.getNalType(au, span) == H264NalParser.NAL_SPS) {
                return true;
            }
        }
        return false;
    }

    private static void sendAccessUnitOverUdp(
            DatagramSocket sock,
            InetAddress dst,
            int port,
            byte[] au,
            boolean dropSecondChunk) throws Exception {
        byte[] framed = new byte[4 + au.length];
        framed[0] = (byte) ((au.length >>> 24) & 0xFF);
        framed[1] = (byte) ((au.length >>> 16) & 0xFF);
        framed[2] = (byte) ((au.length >>> 8) & 0xFF);
        framed[3] = (byte) (au.length & 0xFF);
        System.arraycopy(au, 0, framed, 4, au.length);

        int offset = 0;
        int chunkIdx = 0;
        while (offset < framed.length) {
            int len = Math.min(MAX_UDP_PAYLOAD, framed.length - offset);
            if (!(dropSecondChunk && chunkIdx == 1)) {
                sock.send(new DatagramPacket(framed, offset, len, dst, port));
            }
            offset += len;
            chunkIdx++;
        }
    }

    @Test
    public void syntheticH264DecodesToNonBlackSbsPixelsAndIsolatesCameraModeInGles()
            throws Exception {
        final List<byte[]> stream = generateSyntheticSbsH264Stream(TEST_W, TEST_H, 16);
        final AtomicReference<Throwable> failure = new AtomicReference<>();
        final CountDownLatch done = new CountDownLatch(1);

        Thread glThread = new Thread(() -> {
            EGLDisplay dpy = EGL14.EGL_NO_DISPLAY;
            EGLContext ctx = EGL14.EGL_NO_CONTEXT;
            EGLSurface pbuf = EGL14.EGL_NO_SURFACE;
            VideoDecoder decoder = null;
            Surface videoSurf = null;
            SurfaceTexture videoSt = null;
            Surface camSurf = null;
            SurfaceTexture camSt = null;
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
                int[] pbufAttrs = {EGL14.EGL_WIDTH, TEST_W, EGL14.EGL_HEIGHT, TEST_H, EGL14.EGL_NONE};
                pbuf = EGL14.eglCreatePbufferSurface(dpy, cfgs[0], pbufAttrs, 0);
                assertTrue(EGL14.eglMakeCurrent(dpy, pbuf, pbuf, ctx));

                int[] texIds = new int[2];
                GLES20.glGenTextures(2, texIds, 0);
                int videoTexId = texIds[0];
                int cameraTexId = texIds[1];
                assertTrue(videoTexId > 0 && cameraTexId > 0 && videoTexId != cameraTexId);
                for (int id : texIds) {
                    GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, id);
                    GLES20.glTexParameteri(
                            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
                            GLES20.GL_TEXTURE_MIN_FILTER,
                            GLES20.GL_LINEAR);
                    GLES20.glTexParameteri(
                            GLES11Ext.GL_TEXTURE_EXTERNAL_OES,
                            GLES20.GL_TEXTURE_MAG_FILTER,
                            GLES20.GL_LINEAR);
                }

                int prog = buildOesProgram();
                int posLoc = GLES20.glGetAttribLocation(prog, "a_Position");
                int uvLoc = GLES20.glGetAttribLocation(prog, "a_TexCoord");
                int mtxLoc = GLES20.glGetUniformLocation(prog, "u_TexTransform");
                int texLoc = GLES20.glGetUniformLocation(prog, "u_Texture");

                FloatBuffer quadPos = makeFloatBuffer(new float[] {
                    -1f, -1f, 1f, -1f, -1f, 1f, 1f, 1f
                });
                FloatBuffer quadUv = makeFloatBuffer(new float[] {
                    0f, 0f, 1f, 0f, 0f, 1f, 1f, 1f
                });

                videoSt = new SurfaceTexture(videoTexId);
                videoSt.setDefaultBufferSize(TEST_W, TEST_H);
                videoSurf = new Surface(videoSt);

                final AtomicInteger camAvailable = new AtomicInteger();
                camSt = new SurfaceTexture(cameraTexId);
                camSt.setDefaultBufferSize(TEST_W, TEST_H);
                camSt.setOnFrameAvailableListener(st -> camAvailable.incrementAndGet());
                camSurf = new Surface(camSt);

                // Paint deterministic Camera Passthrough Blue onto camera Surface.
                Canvas cc = camSurf.lockCanvas(new Rect(0, 0, TEST_W, TEST_H));
                cc.drawColor(Color.rgb(0, 0, 255));
                camSurf.unlockCanvasAndPost(cc);
                awaitFrames(camAvailable, 3000L);
                camSt.updateTexImage();
                float[] camMtx = new float[16];
                camSt.getTransformMatrix(camMtx);

                // Phase 1: SteamVR mode renders Red left eye and Green right eye (never black).
                decoder = new VideoDecoder(videoSurf, videoSt);
                for (int i = 0; i < 6; i++) {
                    long feedDeadline = System.currentTimeMillis() + 3000L;
                    while (true) {
                        long queuedBefore = decoder.getInputFramesQueued();
                        decoder.feedFrame(stream.get(i));
                        if (decoder.getInputFramesQueued() > queuedBefore
                                || System.currentTimeMillis() >= feedDeadline) {
                            break;
                        }
                        Thread.sleep(25L);
                    }
                    decoder.updateVideoTexture();
                }
                long decodeDeadline = System.currentTimeMillis() + 10000L;
                while (System.currentTimeMillis() < decodeDeadline && !decoder.hasLatchedOesFrame()) {
                    decoder.updateVideoTexture();
                    Thread.sleep(15L);
                }
                assertTrue("MediaCodec must latch decoded OES frame on video SurfaceTexture, decoder="
                                + decoder.toDiagnosticsJson(),
                        decoder.hasLatchedOesFrame());
                float[] videoMtx = decoder.getTransformMatrixSnapshot();

                drawOesTexture(prog, posLoc, uvLoc, mtxLoc, texLoc, quadPos, quadUv, videoTexId, videoMtx);
                int[] leftPx = readPixelRgba(TEST_W / 4, TEST_H / 2);
                int[] rightPx = readPixelRgba((TEST_W * 3) / 4, TEST_H / 2);

                assertTrue("Left eye in SteamVR mode must be bright Red, got R="
                                + leftPx[0] + " G=" + leftPx[1] + " B=" + leftPx[2],
                        leftPx[0] >= 150 && leftPx[1] <= 95 && leftPx[2] <= 95);
                assertTrue("Right eye in SteamVR mode must be bright Green, got R="
                                + rightPx[0] + " G=" + rightPx[1] + " B=" + rightPx[2],
                        rightPx[1] >= 140 && rightPx[0] <= 95 && rightPx[2] <= 95);

                // Phase 2: Switch to Camera Passthrough mode while SteamVR frames keep arriving.
                // Drain decoder without rendering and draw cameraTexId: zero Red/Green leak.
                for (int i = 6; i < Math.min(stream.size(), 12); i++) {
                    decoder.feedFrame(stream.get(i));
                    decoder.drainWithoutRender();
                    drawOesTexture(prog, posLoc, uvLoc, mtxLoc, texLoc, quadPos, quadUv, cameraTexId, camMtx);
                    int[] camLeft = readPixelRgba(TEST_W / 4, TEST_H / 2);
                    int[] camRight = readPixelRgba((TEST_W * 3) / 4, TEST_H / 2);
                    assertTrue("Camera mode must display pure Camera Blue with zero SteamVR leak, got L="
                                    + camLeft[0] + "," + camLeft[1] + "," + camLeft[2],
                            camLeft[2] >= 180 && camLeft[0] <= 50 && camLeft[1] <= 50);
                    assertTrue("Camera mode right half must remain Camera Blue, got R="
                                    + camRight[0] + "," + camRight[1] + "," + camRight[2],
                            camRight[2] >= 180 && camRight[0] <= 50 && camRight[1] <= 50);
                }

                // Phase 3: Return to SteamVR mode without recreating MediaCodec -> Red/Green returns.
                int framesBeforeResume = decoder.getTotalDecodedFrames();
                for (int i = 0; i < 4; i++) {
                    decoder.feedFrame(stream.get(i));
                    decoder.updateVideoTexture();
                }
                long resumeDeadline = System.currentTimeMillis() + 2000L;
                while (System.currentTimeMillis() < resumeDeadline
                        && decoder.getTotalDecodedFrames() <= framesBeforeResume) {
                    decoder.updateVideoTexture();
                    Thread.sleep(15L);
                }
                videoMtx = decoder.getTransformMatrixSnapshot();
                drawOesTexture(prog, posLoc, uvLoc, mtxLoc, texLoc, quadPos, quadUv, videoTexId, videoMtx);
                int[] resumeLeft = readPixelRgba(TEST_W / 4, TEST_H / 2);
                assertTrue("Returning to SteamVR mode must immediately render SteamVR Red, got R="
                                + resumeLeft[0] + " G=" + resumeLeft[1] + " B=" + resumeLeft[2],
                        resumeLeft[0] >= 150 && resumeLeft[1] <= 95);
                assertEquals("Zero GL errors expected across mode switches",
                        GLES20.GL_NO_ERROR, GLES20.glGetError());
            } catch (Throwable t) {
                failure.set(t);
            } finally {
                if (decoder != null) {
                    decoder.release();
                }
                if (videoSurf != null) {
                    videoSurf.release();
                }
                if (videoSt != null) {
                    videoSt.release();
                }
                if (camSurf != null) {
                    camSurf.release();
                }
                if (camSt != null) {
                    camSt.release();
                }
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
                done.countDown();
            }
        }, "CbppVideoGlesTest");
        glThread.start();
        assertTrue("GL integration test timed out", done.await(45, TimeUnit.SECONDS));
        if (failure.get() != null) {
            throw new AssertionError("Video GLES integration test failed", failure.get());
        }
    }

    @Test
    public void vrActivityNativeReceiverReassemblesValidFramesDropsTruncatedAndIsolatesModes()
            throws Exception {
        List<byte[]> stream = generateSyntheticSbsH264Stream(TEST_W, TEST_H, 12);
        InetAddress loopback = InetAddress.getByName("127.0.0.1");

        try (ActivityScenario<VrActivity> scenario = ActivityScenario.launch(VrActivity.class);
                DatagramSocket tx = new DatagramSocket()) {
            final AtomicReference<VrActivity> actRef = new AtomicReference<>();
            scenario.onActivity(actRef::set);
            VrActivity activity = actRef.get();
            assertNotNull(activity);

            // Wait for GLSurfaceView EGLContext to initialize isolated OES textures.
            long glDeadline = System.currentTimeMillis() + 5000L;
            long[] counters = activity.getNativeDiagnosticsCounters();
            while (System.currentTimeMillis() < glDeadline && (counters[5] == 0 || counters[6] == 0)) {
                Thread.sleep(50L);
                counters = activity.getNativeDiagnosticsCounters();
            }
            assertTrue("videoTextureId must be > 0", counters[5] > 0);
            assertTrue("cameraTextureId must be > 0", counters[6] > 0);
            assertNotEquals("video and camera OES textures must be distinct", counters[5], counters[6]);
            assertEquals("texturesIsolated flag must be 1", 1L, counters[11]);

            // Switch to SteamVR mode and stream fragmented H.264 over UDP 42069.
            activity.setPassthroughEnabled(false);
            assertFalse(activity.isPassthroughEnabled());

            for (int i = 0; i < 6; i++) {
                sendAccessUnitOverUdp(
                        tx, loopback, AppConstants.VIDEO_PORT, stream.get(i), false);
                Thread.sleep(25L);
            }

            // Inject a multi-chunk access unit (> 1400B) and drop its second UDP chunk,
            // followed by recovery keyframe stream[0].
            byte[] multiChunkAu = new byte[3200];
            System.arraycopy(stream.get(0), 0, multiChunkAu, 0,
                    Math.min(stream.get(0).length, multiChunkAu.length));
            sendAccessUnitOverUdp(tx, loopback, AppConstants.VIDEO_PORT, multiChunkAu, true);
            Thread.sleep(20L);
            for (int i = 0; i < 6; i++) {
                sendAccessUnitOverUdp(
                        tx, loopback, AppConstants.VIDEO_PORT, stream.get(i), false);
                Thread.sleep(25L);
            }

            long renderDeadline = System.currentTimeMillis() + 4000L;
            counters = activity.getNativeDiagnosticsCounters();
            while (System.currentTimeMillis() < renderDeadline && counters[2] < 2) {
                Thread.sleep(50L);
                counters = activity.getNativeDiagnosticsCounters();
            }

            assertTrue("Native UDP video receiver must complete H.264 access units, got "
                            + counters[13],
                    counters[13] >= 4);
            assertTrue("Incomplete multi-chunk H.264 frame must be dropped before MediaCodec",
                    counters[15] >= 1);
            assertTrue("SteamVR mode must execute videoEyeDraws, got " + counters[2],
                    counters[2] >= 2);
            assertEquals("Zero OpenGL errors allowed in VrActivity", 0L, counters[4]);

            // Switch to Camera Passthrough mode and verify SteamVR videoEyeDraws stay frozen.
            activity.setPassthroughEnabled(true);
            Thread.sleep(100L);
            long drawsAtSwitch = activity.getNativeDiagnosticsCounters()[2];
            for (int i = 0; i < 6; i++) {
                sendAccessUnitOverUdp(
                        tx, loopback, AppConstants.VIDEO_PORT, stream.get(i), false);
                Thread.sleep(25L);
            }
            long drawsDuringPassthrough = activity.getNativeDiagnosticsCounters()[2];
            assertEquals("SteamVR videoEyeDraws must never advance while Camera mode is active",
                    drawsAtSwitch, drawsDuringPassthrough);
        }
    }

    private static boolean awaitFrames(AtomicInteger counter, long timeoutMs)
            throws InterruptedException {
        long deadline = System.currentTimeMillis() + timeoutMs;
        while (System.currentTimeMillis() < deadline) {
            if (counter.get() > 0) {
                return true;
            }
            Thread.sleep(15L);
        }
        return counter.get() > 0;
    }

    private static int buildOesProgram() {
        int vs = GLES20.glCreateShader(GLES20.GL_VERTEX_SHADER);
        GLES20.glShaderSource(vs, OES_VS);
        GLES20.glCompileShader(vs);
        int fs = GLES20.glCreateShader(GLES20.GL_FRAGMENT_SHADER);
        GLES20.glShaderSource(fs, OES_FS);
        GLES20.glCompileShader(fs);
        int prog = GLES20.glCreateProgram();
        GLES20.glAttachShader(prog, vs);
        GLES20.glAttachShader(prog, fs);
        GLES20.glLinkProgram(prog);
        return prog;
    }

    private static void drawOesTexture(
            int prog,
            int posLoc,
            int uvLoc,
            int mtxLoc,
            int texLoc,
            FloatBuffer quadPos,
            FloatBuffer quadUv,
            int texId,
            float[] mtx) {
        GLES20.glViewport(0, 0, TEST_W, TEST_H);
        GLES20.glClearColor(0f, 0f, 0f, 1f);
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
        GLES20.glUseProgram(prog);
        GLES20.glActiveTexture(GLES20.GL_TEXTURE0);
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texId);
        GLES20.glUniform1i(texLoc, 0);
        GLES20.glUniformMatrix4fv(mtxLoc, 1, false, mtx, 0);
        quadPos.position(0);
        GLES20.glEnableVertexAttribArray(posLoc);
        GLES20.glVertexAttribPointer(posLoc, 2, GLES20.GL_FLOAT, false, 0, quadPos);
        quadUv.position(0);
        GLES20.glEnableVertexAttribArray(uvLoc);
        GLES20.glVertexAttribPointer(uvLoc, 2, GLES20.GL_FLOAT, false, 0, quadUv);
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4);
        GLES20.glFinish();
    }

    private static int[] readPixelRgba(int x, int y) {
        ByteBuffer px = ByteBuffer.allocateDirect(4).order(ByteOrder.nativeOrder());
        GLES20.glReadPixels(x, y, 1, 1, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, px);
        return new int[] {
            px.get(0) & 0xFF, px.get(1) & 0xFF, px.get(2) & 0xFF, px.get(3) & 0xFF
        };
    }

    private static FloatBuffer makeFloatBuffer(float[] values) {
        ByteBuffer bb = ByteBuffer.allocateDirect(values.length * 4)
                .order(ByteOrder.nativeOrder());
        FloatBuffer fb = bb.asFloatBuffer();
        fb.put(values);
        fb.position(0);
        return fb;
    }
}
