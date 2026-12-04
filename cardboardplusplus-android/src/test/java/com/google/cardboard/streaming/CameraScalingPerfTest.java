package com.google.cardboard.streaming;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertTrue;

import java.nio.ByteBuffer;
import org.junit.Test;

/**
 * Parity and cost harness for the row-bulk NV21 downscale: the rewritten
 * production algorithm must stay bit-identical to per-pixel plane sampling
 * across strides, pixel strides and scaling factors, and must not be slower
 * than per-pixel direct-buffer access on the same JVM (the actual phone speed
 * still needs on-device confirmation; this asserts the access pattern, not
 * device fps).
 */
public class CameraScalingPerfTest {

    /**
     * Mirrors per-pixel absolute plane reads: destination pixel (dx, dy)
     * samples ((dx*srcW)/dstW, (dy*srcH)/dstH), chroma over half dimensions.
     */
    static void referenceScalePerPixel(
            ByteBuffer yBuf, int yRowStride, int yPixelStride,
            ByteBuffer uBuf, int uRowStride, int uPixelStride,
            ByteBuffer vBuf, int vRowStride, int vPixelStride,
            int srcW, int srcH,
            int dstW, int dstH,
            byte[] outNv21) {
        int dstYSize = dstW * dstH;
        if (srcW == dstW && srcH == dstH && yPixelStride == 1) {
            ByteBuffer yDup = yBuf.duplicate();
            int pos = 0;
            for (int r = 0; r < dstH; r++) {
                yDup.position(r * yRowStride);
                yDup.get(outNv21, pos, dstW);
                pos += dstW;
            }
            int uvH = dstH / 2;
            int uvW = dstW / 2;
            for (int r = 0; r < uvH; r++) {
                int vBase = r * vRowStride;
                int uBase = r * uRowStride;
                for (int c = 0; c < uvW; c++) {
                    outNv21[pos++] = vBuf.get(vBase + c * vPixelStride);
                    outNv21[pos++] = uBuf.get(uBase + c * uPixelStride);
                }
            }
            return;
        }

        int pos = 0;
        for (int dy = 0; dy < dstH; dy++) {
            int sy = (dy * srcH) / dstH;
            int yRowBase = sy * yRowStride;
            for (int dx = 0; dx < dstW; dx++) {
                int sx = (dx * srcW) / dstW;
                outNv21[pos++] = yBuf.get(yRowBase + sx * yPixelStride);
            }
        }

        int dstUvH = dstH / 2;
        int dstUvW = dstW / 2;
        int srcUvH = srcH / 2;
        int srcUvW = srcW / 2;
        pos = dstYSize;
        for (int dy = 0; dy < dstUvH; dy++) {
            int sy = (dy * srcUvH) / dstUvH;
            int vRowBase = sy * vRowStride;
            int uRowBase = sy * uRowStride;
            for (int dx = 0; dx < dstUvW; dx++) {
                int sx = (dx * srcUvW) / dstUvW;
                outNv21[pos++] = vBuf.get(vRowBase + sx * vPixelStride);
                outNv21[pos++] = uBuf.get(uRowBase + sx * uPixelStride);
            }
        }
    }

    private static ByteBuffer[] buildDirectPlanes(
            int srcW, int srcH, int yPad, int uvPad, int yPixelStride, int uvPixelStride) {
        int yRowStride = srcW * yPixelStride + yPad;
        int uvRowStride = (srcW / 2) * uvPixelStride + uvPad;
        ByteBuffer y = ByteBuffer.allocateDirect(yRowStride * srcH);
        ByteBuffer u = ByteBuffer.allocateDirect(uvRowStride * (srcH / 2));
        ByteBuffer v = ByteBuffer.allocateDirect(uvRowStride * (srcH / 2));
        for (int r = 0; r < srcH; r++) {
            for (int c = 0; c < srcW; c++) {
                y.put(r * yRowStride + c * yPixelStride,
                        (byte) ((r * 7 + c * 13 + ((r / 8) ^ (c / 8)) * 11) & 0xFF));
            }
        }
        for (int r = 0; r < srcH / 2; r++) {
            for (int c = 0; c < srcW / 2; c++) {
                u.put(r * uvRowStride + c * uvPixelStride,
                        (byte) (0x40 + (c * 3 + r) & 0x3F));
                v.put(r * uvRowStride + c * uvPixelStride,
                        (byte) (0x80 + (r * 5 + c) & 0x3F));
            }
        }
        return new ByteBuffer[] {y, u, v};
    }

    private static void checkParity(
            int srcW, int srcH, int dstW, int dstH,
            int pad, int yPixelStride, int uvPixelStride) {
        ByteBuffer[] p = buildDirectPlanes(srcW, srcH, pad, pad, yPixelStride, uvPixelStride);
        int yRowStride = srcW * yPixelStride + pad;
        int uvRowStride = (srcW / 2) * uvPixelStride + pad;
        byte[] ref = new byte[dstW * dstH * 3 / 2];
        byte[] neu = new byte[dstW * dstH * 3 / 2];
        referenceScalePerPixel(
                p[0], yRowStride, yPixelStride,
                p[1], uvRowStride, uvPixelStride,
                p[2], uvRowStride, uvPixelStride,
                srcW, srcH, dstW, dstH, ref);
        CameraStreamer.scalePlanesToNv21(
                p[0], yRowStride, yPixelStride,
                p[1], uvRowStride, uvPixelStride,
                p[2], uvRowStride, uvPixelStride,
                srcW, srcH, dstW, dstH, neu);
        assertArrayEquals(
                "src=" + srcW + "x" + srcH + " dst=" + dstW + "x" + dstH
                        + " pad=" + pad + " yPS=" + yPixelStride + " uvPS=" + uvPixelStride,
                ref, neu);
    }

    @Test
    public void rowBulkMatchesPerPixelReferenceAcrossStridesAndScales() {
        int[][] sizes = {
            {640, 480}, {320, 240}, {256, 192}, {800, 600},
            {176, 144}, {1280, 720}, {478, 478}, {639, 481},
        };
        int[][] dsts = {
            {256, 192}, {256, 192}, {256, 192}, {256, 192},
            {176, 144}, {256, 192}, {256, 192}, {256, 192},
        };
        int[] pads = {0, 8, 64, 16};
        int[] strides = {1, 2};
        for (int i = 0; i < sizes.length; i++) {
            for (int pad : pads) {
                for (int yPixelStride : strides) {
                    for (int uvPixelStride : strides) {
                        checkParity(sizes[i][0], sizes[i][1], dsts[i][0], dsts[i][1],
                                pad, yPixelStride, uvPixelStride);
                    }
                }
            }
        }
    }

    private static long benchNsPerFrame(
            boolean useRowBulk, ByteBuffer[] planes, int yRowStride, int yPixelStride,
            int uvRowStride, int uvPixelStride, int srcW, int srcH, int dstW, int dstH,
            int iters) {
        byte[] out = new byte[dstW * dstH * 3 / 2];
        byte[] yRowScratch = new byte[srcW * 4];
        byte[] uRowScratch = new byte[srcW * 4];
        byte[] vRowScratch = new byte[srcW * 4];
        int[] xTableY = new int[dstW];
        int[] xTableU = new int[dstW / 2];
        int[] xTableV = new int[dstW / 2];
        long acc = 0;
        long t0 = System.nanoTime();
        for (int i = 0; i < iters; i++) {
            if (useRowBulk) {
                CameraStreamer.scalePlanesToNv21(
                        planes[0], yRowStride, yPixelStride,
                        planes[1], uvRowStride, uvPixelStride,
                        planes[2], uvRowStride, uvPixelStride,
                        srcW, srcH, dstW, dstH, out,
                        yRowScratch, uRowScratch, vRowScratch, xTableY, xTableU, xTableV);
            } else {
                referenceScalePerPixel(
                        planes[0], yRowStride, yPixelStride,
                        planes[1], uvRowStride, uvPixelStride,
                        planes[2], uvRowStride, uvPixelStride,
                        srcW, srcH, dstW, dstH, out);
            }
            acc += out[(i * 13) & (out.length - 1)];
        }
        long t1 = System.nanoTime();
        if (acc == 42) {
            System.out.print("");
        }
        return (t1 - t0) / iters;
    }

    @Test
    public void rowBulkIsNotSlowerThanPerPixelDirectAccess() {
        int srcW = 640;
        int srcH = 480;
        int dstW = 256;
        int dstH = 192;
        int yPad = 32;
        int uvPad = 16;
        int uvPixelStride = 2;
        ByteBuffer[] planes = buildDirectPlanes(srcW, srcH, yPad, uvPad, 1, uvPixelStride);
        int yRowStride = srcW + yPad;
        int uvRowStride = (srcW / 2) * uvPixelStride + uvPad;

        for (int w = 0; w < 600; w++) {
            benchNsPerFrame(true, planes, yRowStride, 1, uvRowStride, uvPixelStride,
                    srcW, srcH, dstW, dstH, 10);
            benchNsPerFrame(false, planes, yRowStride, 1, uvRowStride, uvPixelStride,
                    srcW, srcH, dstW, dstH, 10);
        }
        long bestRowBulk = Long.MAX_VALUE;
        long bestPerPixel = Long.MAX_VALUE;
        for (int round = 0; round < 3; round++) {
            long rowBulk = benchNsPerFrame(true, planes, yRowStride, 1, uvRowStride,
                    uvPixelStride, srcW, srcH, dstW, dstH, 300);
            long perPixel = benchNsPerFrame(false, planes, yRowStride, 1, uvRowStride,
                    uvPixelStride, srcW, srcH, dstW, dstH, 300);
            bestRowBulk = Math.min(bestRowBulk, rowBulk);
            bestPerPixel = Math.min(bestPerPixel, perPixel);
            System.out.printf("scale bench round %d: perPixel=%dns/frame rowBulk=%dns/frame ratio=%.2fx%n",
                    round, perPixel, rowBulk, (double) perPixel / rowBulk);
        }
        System.out.printf("scale bench BEST: perPixel=%dns/frame rowBulk=%dns/frame speedup=%.2fx%n",
                bestPerPixel, bestRowBulk, (double) bestPerPixel / bestRowBulk);
        assertTrue("row-bulk scale must not be slower than per-pixel direct access (perPixel="
                        + bestPerPixel + "ns rowBulk=" + bestRowBulk + "ns)",
                bestRowBulk < bestPerPixel);
    }
}
