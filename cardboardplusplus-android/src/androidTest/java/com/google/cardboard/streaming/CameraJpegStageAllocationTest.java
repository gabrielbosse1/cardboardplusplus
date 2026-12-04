package com.google.cardboard.streaming;

import static org.junit.Assert.assertTrue;

import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.graphics.YuvImage;
import android.os.Debug;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * Measures the JPEG stage allocation rate on the emulator: constructing
 * YuvImage + Rect per frame against reusing one encoder bound to the stable
 * NV21 scratch. Emulator JVM numbers are CI evidence for the allocation
 * pattern; device GC impact still needs on-device confirmation.
 */
@RunWith(AndroidJUnit4.class)
public class CameraJpegStageAllocationTest {

    private static final int W = 256;
    private static final int H = 192;
    private static final int JPEG_QUALITY = 38;

    private static byte[] buildNv21Gradient() {
        byte[] nv21 = new byte[W * H * 3 / 2];
        for (int r = 0; r < H; r++) {
            for (int c = 0; c < W; c++) {
                nv21[r * W + c] = (byte) ((r * 5 + c * 7) & 0xFF);
            }
        }
        int uvBase = W * H;
        for (int i = 0; i < W * H / 4; i++) {
            nv21[uvBase + 2 * i] = (byte) (0x80 + (i & 0x1F));
            nv21[uvBase + 2 * i + 1] = (byte) (0x40 + (i & 0x1F));
        }
        return nv21;
    }

    private static long jpegBytesPerFrame(byte[] nv21) {
        CameraStreamer.FramedJpegBuffer out = new CameraStreamer.FramedJpegBuffer(16384);
        out.resetForFrame(0);
        YuvImage yuv = new YuvImage(nv21, ImageFormat.NV21, W, H, null);
        yuv.compressToJpeg(new Rect(0, 0, W, H), JPEG_QUALITY, out);
        int len = out.jpegPayloadLength();
        assertTrue("JPEG encoder must emit a plausible frame", len > 1000 && len < 60000);
        return len;
    }

    /**
     * Runs the JPEG stage with per-frame YuvImage/Rect construction or with
     * one reused encoder and returns bytes allocated on this thread per frame.
     */
    private static long runStage(byte[] nv21, boolean reuse, int frames) {
        YuvImage reused = null;
        Rect rect = new Rect(0, 0, W, H);
        CameraStreamer.FramedJpegBuffer out = new CameraStreamer.FramedJpegBuffer(16384);
        Debug.getThreadAllocatedBytes();
        long before = Debug.getThreadAllocatedBytes();
        for (int i = 0; i < frames; i++) {
            out.resetForFrame(i);
            if (reuse) {
                if (reused == null) {
                    reused = new YuvImage(nv21, ImageFormat.NV21, W, H, null);
                }
                reused.compressToJpeg(rect, JPEG_QUALITY, out);
            } else {
                YuvImage yuv = new YuvImage(nv21, ImageFormat.NV21, W, H, null);
                yuv.compressToJpeg(new Rect(0, 0, W, H), JPEG_QUALITY, out);
            }
        }
        long after = Debug.getThreadAllocatedBytes();
        assertTrue(after >= before);
        return (after - before) / frames;
    }

    @Test
    public void reusedEncoderStageAllocatesFewerBytesPerFrame() {
        byte[] nv21 = buildNv21Gradient();
        jpegBytesPerFrame(nv21);
        // Warm both patterns so lazy framework paths do not skew the window.
        runStage(nv21, true, 60);
        runStage(nv21, false, 60);
        long reusedBytesPerFrame = runStage(nv21, true, 300);
        long perFrameBytes = runStage(nv21, false, 300);
        System.out.printf("jpeg stage bench: perFrameConstruct=%dB/frame reused=%dB/frame saved=%dB/frame%n",
                perFrameBytes, reusedBytesPerFrame, perFrameBytes - reusedBytesPerFrame);
        assertTrue("reused encoder must allocate fewer bytes per frame (perFrame="
                        + perFrameBytes + "B reused=" + reusedBytesPerFrame + "B)",
                reusedBytesPerFrame < perFrameBytes);
    }
}
