package com.google.cardboard;

import static org.junit.Assert.*;

import android.Manifest;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.ImageFormat;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import androidx.lifecycle.Lifecycle;
import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import androidx.test.rule.GrantPermissionRule;
import com.google.cardboard.camera.CameraController;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.settings.AppSettings;
import com.google.cardboard.streaming.CameraStreamer;
import com.google.cardboard.video.H264NalParser;
import com.google.cardboard.video.VideoRenderAndIsolationIntegrationTest;
import java.io.File;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Rule;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * End-to-end Android instrumentation tests covering VrActivity lifecycle
 * transitions, EGLContext recreation, rapid mode toggles, PII-redacted
 * diagnostics export, and CameraStreamer real YUV_420_888 -> 256x192 JPEG
 * loopback latency tracking.
 */
@RunWith(AndroidJUnit4.class)
public class LifecycleAndTrackingIntegrationTest {

    @Rule
    public final GrantPermissionRule cameraPermRule =
            GrantPermissionRule.grant(Manifest.permission.CAMERA);

    @Test
    public void pauseWaitsForGlThreadBeforeInvalidatingCameraAndVideo() throws Exception {
        try (ActivityScenario<VrActivity> scenario = ActivityScenario.launch(VrActivity.class)) {
            VrActivity activity = getActivity(scenario);
            awaitGlTextures(activity, 5000L);
            CountDownLatch glBlocked = new CountDownLatch(1);
            CountDownLatch releaseGl = new CountDownLatch(1);
            AtomicReference<Throwable> pauseFailure = new AtomicReference<>();
            Thread pauseThread = new Thread(() -> {
                try {
                    scenario.moveToState(Lifecycle.State.STARTED);
                } catch (Throwable t) {
                    pauseFailure.set(t);
                }
            }, "LifecyclePauseTest");
            activity.getGlView().queueEvent(() -> {
                glBlocked.countDown();
                try {
                    releaseGl.await();
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            });
            try {
                assertTrue("GL thread did not reach barrier", glBlocked.await(5, TimeUnit.SECONDS));
                pauseThread.start();
                // Hold GL work in flight until the main thread reaches the
                // synchronous GLSurfaceView pause barrier. The old ordering
                // invalidated/released all three resources before this point.
                boolean waitingForGl = false;
                long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
                while (!waitingForGl && System.nanoTime() < deadline) {
                    for (StackTraceElement frame : Looper.getMainLooper().getThread().getStackTrace()) {
                        if (frame.getClassName().equals("android.opengl.GLSurfaceView")
                                && frame.getMethodName().equals("onPause")) {
                            waitingForGl = true;
                            break;
                        }
                    }
                    if (!waitingForGl) {
                        Thread.sleep(10L);
                    }
                }
                assertTrue("Activity did not wait for the GL thread", waitingForGl);
                assertTrue("Renderer invalidated while GL work was in flight",
                        activity.getVrRenderer().isSurfaceReady());
                assertTrue("Camera released while GL work was in flight",
                        activity.getCameraController().isTexturePassed());
                assertTrue("Video released while GL work was in flight",
                        activity.getVideoManager().isSurfaceReady());
            } finally {
                releaseGl.countDown();
                pauseThread.join(10000L);
            }
            assertFalse("Activity pause did not finish", pauseThread.isAlive());
            if (pauseFailure.get() != null) {
                throw new AssertionError("Activity pause failed", pauseFailure.get());
            }
            assertFalse("Paused renderer must not recover resources",
                    activity.getVrRenderer().isSurfaceReady());
            assertFalse(activity.getCameraController().isTexturePassed());
            assertFalse(activity.getVideoManager().isSurfaceReady());
            scenario.moveToState(Lifecycle.State.RESUMED);
            awaitGlTextures(getActivity(scenario), 5000L);
        }
    }

    @Test
    public void vrActivitySurvivesPauseResumeRecreateModeTogglesAndExportsRedactedDiagnostics()
            throws Exception {
        Context targetCtx = InstrumentationRegistry.getInstrumentation().getTargetContext();
        DiagnosticsCollector.getInstance().setEnabled(true);

        try (ActivityScenario<VrActivity> scenario = ActivityScenario.launch(VrActivity.class)) {
            VrActivity initial = getActivity(scenario);
            awaitGlTextures(initial, 5000L);

            // Rapidly toggle SteamVR <-> Camera Passthrough 10 times on the GL thread.
            CountDownLatch togglesDone = new CountDownLatch(10);
            for (int i = 0; i < 10; i++) {
                initial.getGlView().queueEvent(() -> {
                    initial.onTriggerEvent();
                    togglesDone.countDown();
                });
            }
            assertTrue("GL mode toggles timed out", togglesDone.await(5, TimeUnit.SECONDS));

            long[] afterToggles = initial.getNativeDiagnosticsCounters();
            assertTrue("Expected >= 10 mode switches, got " + afterToggles[1],
                    afterToggles[1] >= 10);
            assertEquals("Zero GL errors allowed after rapid mode toggles", 0L, afterToggles[4]);

            // Exercise two pause/resume cycles (destroys and recreates GLSurfaceView EGLContext).
            for (int cycle = 0; cycle < 2; cycle++) {
                scenario.moveToState(Lifecycle.State.STARTED);
                Thread.sleep(150L);
                scenario.moveToState(Lifecycle.State.RESUMED);
                VrActivity resumed = getActivity(scenario);
                awaitGlTextures(resumed, 5000L);
                long[] c = resumed.getNativeDiagnosticsCounters();
                assertTrue("videoTextureId must remain > 0 after resume", c[5] > 0);
                assertTrue("cameraTextureId must remain > 0 after resume", c[6] > 0);
                assertNotEquals("OES textures must never collide after resume", c[5], c[6]);
                assertEquals("Zero GL errors after pause/resume", 0L, c[4]);
            }

            // Full Activity recreation (simulates configuration change / process recreate).
            scenario.recreate();
            VrActivity recreated = getActivity(scenario);
            awaitGlTextures(recreated, 5000L);
            long[] postRecreate = recreated.getNativeDiagnosticsCounters();
            assertEquals("Textures must be isolated after recreate", 1L, postRecreate[11]);
            assertEquals("Zero GL errors after recreate", 0L, postRecreate[4]);

            // Record an event containing a raw LAN IP and verify redacted export.
            DiagnosticsCollector.getInstance().recordEvent(
                    "network", "test_peer_check", "peer=192.168.88.19");
            File exportFile = new File(targetCtx.getCacheDir(), "cbpp-test-diagnostics.json");
            DiagnosticsCollector.getInstance().exportToFile(exportFile);
            String json = new String(Files.readAllBytes(exportFile.toPath()), StandardCharsets.UTF_8);

            assertTrue("Expected schemaVersion 1 in " + json,
                    json.contains("\"schemaVersion\": 1"));
            assertTrue("Expected native section", json.contains("\"native\": {"));
            assertTrue("Expected video section", json.contains("\"video\": {"));
            assertTrue("Expected audio section", json.contains("\"audio\": {"));
            assertTrue("Expected telemetry section", json.contains("\"telemetry\": {"));
            assertTrue("Expected cameraStreamer section", json.contains("\"cameraStreamer\": {"));
            assertFalse("Exported diagnostics JSON must never contain raw LAN IPv4",
                    json.contains("192.168.88.19"));
        }
    }

    @Test
    public void cameraStreamerDownscalesRealYuv420ImagesAndFramesValid256x192JpegDatagrams()
            throws Exception {
        Context ctx = InstrumentationRegistry.getInstrumentation().getTargetContext();
        AppSettings settings = new AppSettings(ctx);
        PeerAddressResolver resolver = new PeerAddressResolver(() -> "127.0.0.1", () -> false);

        int rxPort = 45072;
        CameraStreamer streamer = new CameraStreamer(settings);
        streamer.setPeerAddressResolver(resolver);
        streamer.setDestinationPort(rxPort);
        streamer.start();

        HandlerThread readerThread = new HandlerThread("CbppTestYuvReader");
        readerThread.start();
        Handler readerHandler = new Handler(readerThread.getLooper());
        ImageReader yuvReader = ImageReader.newInstance(320, 240, ImageFormat.YUV_420_888, 6);
        AtomicBoolean stoppingGate = new AtomicBoolean(false);
        AtomicInteger forwarded = new AtomicInteger();
        yuvReader.setOnImageAvailableListener(reader -> {
            if (stoppingGate.get()) {
                return;
            }
            Image img = null;
            boolean taken = false;
            try {
                img = CameraController.acquireLatestPreservingInFlight(reader);
                if (img != null && !stoppingGate.get()) {
                    taken = streamer.onFrame(img);
                    if (taken) {
                        forwarded.incrementAndGet();
                    }
                }
            } catch (RuntimeException ignored) {
            } finally {
                if (!taken && img != null) {
                    try {
                        img.close();
                    } catch (RuntimeException ignoredAgain) {
                    }
                }
            }
        }, readerHandler);

        MediaCodec yuvDecoder = null;
        try (DatagramSocket rx = new DatagramSocket(rxPort)) {
            rx.setSoTimeout(3000);
            long readyDeadline = System.currentTimeMillis() + 2000L;
            while (System.currentTimeMillis() < readyDeadline && !streamer.isStreaming()) {
                Thread.sleep(25L);
            }
            assertTrue("CameraStreamer socket must become ready", streamer.isStreaming());

            // Decode synthetic 320x240 H.264 frames into real YUV_420_888 Images.
            List<byte[]> h264 = VideoRenderAndIsolationIntegrationTest
                    .generateSyntheticSbsH264Stream(320, 240, 8);
            byte[] firstAu = h264.get(0);
            ByteBuffer csd0 = null;
            ByteBuffer csd1 = null;
            for (int[] span : H264NalParser.splitAccessUnit(firstAu, firstAu.length)) {
                int type = H264NalParser.getNalType(firstAu, span);
                if (type == H264NalParser.NAL_SPS) {
                    csd0 = ByteBuffer.wrap(firstAu, span[0], span[1] - span[0]);
                } else if (type == H264NalParser.NAL_PPS) {
                    csd1 = ByteBuffer.wrap(firstAu, span[0], span[1] - span[0]);
                }
            }
            MediaFormat fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, 320, 240);
            if (csd0 != null) {
                fmt.setByteBuffer("csd-0", csd0);
            }
            if (csd1 != null) {
                fmt.setByteBuffer("csd-1", csd1);
            }
            yuvDecoder = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
            yuvDecoder.configure(fmt, yuvReader.getSurface(), null, 0);
            yuvDecoder.start();

            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            long pts = 0L;
            for (byte[] au : h264) {
                int inIdx = yuvDecoder.dequeueInputBuffer(50_000L);
                if (inIdx >= 0) {
                    ByteBuffer ib = yuvDecoder.getInputBuffer(inIdx);
                    ib.clear();
                    ib.put(au);
                    yuvDecoder.queueInputBuffer(inIdx, 0, au.length, pts, 0);
                    pts += 33_333L;
                }
                while (true) {
                    int outIdx = yuvDecoder.dequeueOutputBuffer(info, 20_000L);
                    if (outIdx < 0) {
                        break;
                    }
                    yuvDecoder.releaseOutputBuffer(outIdx, true);
                }
                Thread.sleep(25L);
            }

            byte[] buf = new byte[AppConstants.CAMERA_MAX_DATAGRAM + 64];
            DatagramPacket pkt = new DatagramPacket(buf, buf.length);
            rx.receive(pkt);

            assertTrue("Packet must contain 2-byte seq + JPEG payload", pkt.getLength() > 16);
            assertTrue("Packet must respect CAMERA_MAX_DATAGRAM",
                    pkt.getLength() <= AppConstants.CAMERA_MAX_DATAGRAM);
            assertEquals("JPEG SOI 0xFF expected at byte 2", (byte) 0xFF, buf[2]);
            assertEquals("JPEG SOI 0xD8 expected at byte 3", (byte) 0xD8, buf[3]);

            Bitmap decoded = BitmapFactory.decodeByteArray(buf, 2, pkt.getLength() - 2);
            assertNotNull("Downscaled camera payload must decode as valid JPEG", decoded);
            assertEquals("Width must be downscaled to 256",
                    AppConstants.CAMERA_STREAM_WIDTH, decoded.getWidth());
            assertEquals("Height must be downscaled to 192",
                    AppConstants.CAMERA_STREAM_HEIGHT, decoded.getHeight());

            String diag = streamer.toDiagnosticsJson();
            assertTrue(diag.contains("\"framesSent\":"));
            assertTrue(diag.contains("\"yuvScaleUs\":"));
            assertTrue(diag.contains("\"jpegEncodeUs\":"));
            assertTrue("Forwarded YUV frames expected", forwarded.get() >= 1);
        } finally {
            // Quiesce callbacks, worker threads, and close all CPU-locked Images and
            // yuvReader BEFORE releasing yuvDecoder so Codec2 C2BlockPool GraphicBuffers
            // remain mapped throughout every Image.close() and ImageReader.close() call.
            boolean closed =
                    CameraController.shutdownImageReaderPipeline(
                            yuvReader, readerHandler, readerThread, streamer, stoppingGate);
            if (closed && yuvDecoder != null) {
                try {
                    yuvDecoder.stop();
                } catch (Exception ignored) {
                }
                try {
                    yuvDecoder.release();
                } catch (Exception ignored) {
                }
            }
            assertTrue("ImageReader teardown must complete without join/lock timeout", closed);
        }
    }

    @Test
    public void cameraStreamerConcurrentStartStopWithCallbacksAndDelayedFrames() throws Exception {
        Context ctx = InstrumentationRegistry.getInstrumentation().getTargetContext();
        AppSettings settings = new AppSettings(ctx);
        PeerAddressResolver resolver = new PeerAddressResolver(() -> "127.0.0.1", () -> false);

        int rxPort;
        try (DatagramSocket probe = new DatagramSocket(0)) {
            rxPort = probe.getLocalPort();
        }

        CameraStreamer streamer = new CameraStreamer(settings);
        streamer.setPeerAddressResolver(resolver);
        streamer.setDestinationPort(rxPort);

        List<byte[]> h264 = VideoRenderAndIsolationIntegrationTest
                .generateSyntheticSbsH264Stream(320, 240, 12);
        byte[] firstAu = h264.get(0);
        ByteBuffer csd0 = null;
        ByteBuffer csd1 = null;
        for (int[] span : H264NalParser.splitAccessUnit(firstAu, firstAu.length)) {
            int type = H264NalParser.getNalType(firstAu, span);
            if (type == H264NalParser.NAL_SPS) {
                csd0 = ByteBuffer.wrap(firstAu, span[0], span[1] - span[0]);
            } else if (type == H264NalParser.NAL_PPS) {
                csd1 = ByteBuffer.wrap(firstAu, span[0], span[1] - span[0]);
            }
        }

        AtomicReference<Throwable> callbackError = new AtomicReference<>();
        AtomicInteger totalForwarded = new AtomicInteger();
        AtomicInteger delayedRejected = new AtomicInteger();

        try (DatagramSocket rx = new DatagramSocket(rxPort)) {
            rx.setSoTimeout(3000);
            final int totalCycles = 8;
            for (int cycle = 0; cycle < totalCycles; cycle++) {
                streamer.start();
                long readyDeadline = System.currentTimeMillis() + 2000L;
                while (System.currentTimeMillis() < readyDeadline && !streamer.isStreaming()) {
                    Thread.sleep(20L);
                }
                assertTrue("Streamer must reach streaming state on cycle " + cycle,
                        streamer.isStreaming());

                AtomicBoolean stoppingGate = new AtomicBoolean(false);
                HandlerThread readerThread = new HandlerThread("CbppTortureYuv-" + cycle);
                readerThread.start();
                Handler readerHandler = new Handler(readerThread.getLooper());
                ImageReader yuvReader =
                        ImageReader.newInstance(320, 240, ImageFormat.YUV_420_888, 6);
                MediaCodec producerCodec = null;
                AtomicBoolean keepFeeding = new AtomicBoolean(true);
                Thread feeder = null;
                boolean clean = false;
                try {
                    yuvReader.setOnImageAvailableListener(
                            reader -> {
                                if (stoppingGate.get()) {
                                    return;
                                }
                                Image img = null;
                                boolean taken = false;
                                try {
                                    img = CameraController.acquireLatestPreservingInFlight(reader);
                                    if (img != null && !stoppingGate.get()) {
                                        taken = streamer.onFrame(img);
                                        if (taken) {
                                            totalForwarded.incrementAndGet();
                                        }
                                    }
                                } catch (Throwable t) {
                                    callbackError.compareAndSet(null, t);
                                } finally {
                                    if (!taken && img != null) {
                                        try {
                                            img.close();
                                        } catch (RuntimeException ignored) {
                                        }
                                    }
                                }
                            },
                            readerHandler);

                    MediaFormat fmt =
                            MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, 320, 240);
                    if (csd0 != null) {
                        fmt.setByteBuffer("csd-0", csd0.duplicate());
                    }
                    if (csd1 != null) {
                        fmt.setByteBuffer("csd-1", csd1.duplicate());
                    }
                    final MediaCodec codec =
                            MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
                    producerCodec = codec;
                    codec.configure(fmt, yuvReader.getSurface(), null, 0);
                    codec.start();

                    feeder =
                            new Thread(
                                    () -> {
                                        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                                        long pts = 0L;
                                        int idx = 0;
                                        while (keepFeeding.get()) {
                                            try {
                                                byte[] au = h264.get(idx % h264.size());
                                                idx++;
                                                int inIdx = codec.dequeueInputBuffer(10_000L);
                                                if (inIdx >= 0) {
                                                    ByteBuffer ib = codec.getInputBuffer(inIdx);
                                                    ib.clear();
                                                    ib.put(au);
                                                    codec.queueInputBuffer(
                                                            inIdx, 0, au.length, pts, 0);
                                                    pts += 16_667L;
                                                }
                                                while (keepFeeding.get()) {
                                                    int outIdx =
                                                            codec.dequeueOutputBuffer(info, 5_000L);
                                                    if (outIdx < 0) {
                                                        break;
                                                    }
                                                    codec.releaseOutputBuffer(outIdx, true);
                                                }
                                            } catch (RuntimeException ignored) {
                                                break;
                                            }
                                        }
                                    },
                                    "CbppYuvFeeder-" + cycle);
                    feeder.start();

                    // Let real YUV frames and callbacks race against teardown, and verify a
                    // valid framed JPEG arrives on the final cycle to prove clean recovery.
                    if (cycle == totalCycles - 1) {
                        byte[] buf = new byte[AppConstants.CAMERA_MAX_DATAGRAM + 64];
                        DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                        rx.receive(pkt);
                        assertTrue(pkt.getLength() > 16);
                        assertEquals((byte) 0xFF, buf[2]);
                        assertEquals((byte) 0xD8, buf[3]);
                    } else {
                        Thread.sleep(35L);
                    }

                    // Queue a delayed callback task onto readerHandler right before shutdown
                    // while frames are still arriving, then run the 7-step teardown.
                    readerHandler.post(
                            () -> {
                                if (stoppingGate.get() || !streamer.onFrame(null)) {
                                    delayedRejected.incrementAndGet();
                                }
                            });

                    // Stop feeding new frames, but keep producerCodec's C2BlockPool alive
                    // until all CPU-locked Images and yuvReader are closed.
                    keepFeeding.set(false);
                    feeder.join(3000L);
                    assertFalse("Producer feeder thread must exit", feeder.isAlive());

                    if (cycle == totalCycles - 1) {
                        // Verify delayed delivery of a real Image after Step 1-6 and before Step 7.
                        stoppingGate.set(true);
                        streamer.onCaptureStopping();
                        yuvReader.setOnImageAvailableListener(null, null);
                        readerHandler.removeCallbacksAndMessages(null);
                        readerThread.quitSafely();
                        readerThread.join(3000L);
                        assertFalse("Callback thread must exit before lingering Image probe",
                                readerThread.isAlive());
                        assertTrue(streamer.stopAndAwaitIdle());
                        Image lingering =
                                CameraController.acquireLatestPreservingInFlight(yuvReader);
                        if (lingering != null) {
                            try {
                                assertFalse("Stopped streamer must reject delayed real Image",
                                        streamer.onFrame(lingering));
                                delayedRejected.incrementAndGet();
                            } finally {
                                lingering.close();
                            }
                        }
                    }
                } finally {
                    keepFeeding.set(false);
                    if (feeder != null) {
                        feeder.join(3000L);
                    }
                    clean =
                            CameraController.shutdownImageReaderPipeline(
                                    yuvReader, readerHandler, readerThread, streamer, stoppingGate);
                    if (clean && producerCodec != null) {
                        try {
                            producerCodec.stop();
                        } catch (Exception ignored) {
                        }
                        try {
                            producerCodec.release();
                        } catch (Exception ignored) {
                        }
                    }
                }
                assertTrue("7-step ImageReader teardown must succeed on cycle " + cycle, clean);
                assertFalse("Streamer must not report streaming after stop",
                        streamer.isStreaming());

                // Second stop() and delayed onFrame() after reader close must be safe no-ops.
                streamer.stop();
                assertFalse(streamer.onFrame(null));
                delayedRejected.incrementAndGet();
            }
        }
        if (callbackError.get() != null) {
            throw new AssertionError("Callback threw during concurrent start/stop",
                    callbackError.get());
        }
        assertTrue("Expected frames forwarded across cycles", totalForwarded.get() >= 1);
        assertTrue("Expected post-stop delayed onFrame rejections", delayedRejected.get() >= 3);
    }

    private static VrActivity getActivity(ActivityScenario<VrActivity> scenario) {
        AtomicReference<VrActivity> ref = new AtomicReference<>();
        scenario.onActivity(ref::set);
        assertNotNull(ref.get());
        return ref.get();
    }

    private static void awaitGlTextures(VrActivity activity, long timeoutMs)
            throws InterruptedException {
        long deadline = System.currentTimeMillis() + timeoutMs;
        while (System.currentTimeMillis() < deadline) {
            long[] c = activity.getNativeDiagnosticsCounters();
            if (c != null && c[5] > 0 && c[6] > 0 && c[11] == 1L) {
                return;
            }
            Thread.sleep(40L);
        }
        long[] c = activity.getNativeDiagnosticsCounters();
        fail("Timed out waiting for isolated GL textures: videoTex="
                + c[5] + " camTex=" + c[6] + " isolated=" + c[11]);
    }
}
