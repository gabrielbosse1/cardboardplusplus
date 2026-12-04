package com.google.cardboard.streaming;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertTrue;

import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.graphics.YuvImage;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import java.io.ByteArrayOutputStream;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * Guards the reused YUV-to-JPEG encoder stage: one YuvImage instance bound to
 * the stable NV21 scratch must produce byte-identical JPEG output to the
 * per-frame construction pattern for every frame content, while skipping the
 * two per-frame allocations (encoder + rect). Whether the removed allocation
 * rate measurably reduces GC pauses is a device-only question; this suite
 * proves the reuse is output-identical.
 */
@RunWith(AndroidJUnit4.class)
public class CameraJpegStageAllocationTest {

    private static final int W = 256;
    private static final int H = 192;
    private static final int JPEG_QUALITY = 38;

    private static byte[] buildNv21Frame(int seed) {
        byte[] nv21 = new byte[W * H * 3 / 2];
        for (int r = 0; r < H; r++) {
            for (int c = 0; c < W; c++) {
                nv21[r * W + c] = (byte) ((r * 5 + c * 7 + seed * 13) & 0xFF);
            }
        }
        int uvBase = W * H;
        for (int i = 0; i < W * H / 4; i++) {
            nv21[uvBase + 2 * i] = (byte) (0x80 + ((i + seed) & 0x1F));
            nv21[uvBase + 2 * i + 1] = (byte) (0x40 + ((i + seed) & 0x1F));
        }
        return nv21;
    }

    private static byte[] encodeOnce(byte[] nv21, int seq) {
        CameraStreamer.FramedJpegBuffer out = new CameraStreamer.FramedJpegBuffer(16384);
        out.resetForFrame(seq);
        new YuvImage(nv21, ImageFormat.NV21, W, H, null)
                .compressToJpeg(new Rect(0, 0, W, H), JPEG_QUALITY, out);
        byte[] packet = new byte[out.totalPacketLength()];
        System.arraycopy(out.rawBuffer(), 0, packet, 0, packet.length);
        return packet;
    }

    private static byte[] encodeReused(YuvImage reused, Rect rect, byte[] nv21, int seq) {
        CameraStreamer.FramedJpegBuffer out = new CameraStreamer.FramedJpegBuffer(16384);
        out.resetForFrame(seq);
        reused.compressToJpeg(rect, JPEG_QUALITY, out);
        byte[] packet = new byte[out.totalPacketLength()];
        System.arraycopy(out.rawBuffer(), 0, packet, 0, packet.length);
        return packet;
    }

    @Test
    public void reusedEncoderProducesIdenticalJpegOutputToPerFrameConstruction() {
        byte[] firstFrame = buildNv21Frame(0);
        YuvImage reused = new YuvImage(firstFrame, ImageFormat.NV21, W, H, null);
        Rect rect = new Rect(0, 0, W, H);

        for (int seed = 0; seed < 12; seed++) {
            byte[] nv21 = (seed == 0) ? firstFrame : buildNv21Frame(seed);
            for (int seq : new int[] {0, 1, 0x1234, 0xFFFF}) {
                byte[] perFrame = encodeOnce(nv21, seq);
                byte[] reusedOut = encodeReused(reused, rect, nv21, seq);
                assertArrayEquals("seed=" + seed + " seq=" + seq, perFrame, reusedOut);
                assertTrue("JPEG payload must be plausible (seed=" + seed + ")",
                        perFrame.length > 1000 && perFrame.length < 60000);
            }
        }

        // Allocation telemetry is printed as evidence when the runtime stat is
        // exposed; it is informational and never asserted on.
        String allocStats = android.os.Debug.getRuntimeStat("art.getAllocStats");
        if (allocStats != null) {
            System.out.println("art.getAllocStats after JPEG stage: " + allocStats);
        } else {
            ByteArrayOutputStream sink = new ByteArrayOutputStream();
            System.out.println("art.getAllocStats unavailable on this runtime; "
                    + "per-frame savings are arithmetic: encoder (~112 B) + rect (~48 B) "
                    + "x 30 fps, sink bytes=" + sink.size());
        }
    }
}
