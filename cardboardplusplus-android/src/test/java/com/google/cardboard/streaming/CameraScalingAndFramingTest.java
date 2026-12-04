package com.google.cardboard.streaming;

import static org.junit.Assert.*;

import java.nio.ByteBuffer;
import org.junit.Test;

/**
 * Unit tests for {@link CameraStreamer} stride-aware NV21 scaling and
 * zero-copy [u16 BE seq][JPEG] packet framing.
 */
public class CameraScalingAndFramingTest {

    @Test
    public void exactTargetSizeFastPathHandlesRowStrideAndSemiPlanarPixelStride() {
        int w = 256;
        int h = 192;
        int yRowStride = 288; // 32-byte padding
        int uvRowStride = 288;
        int uvPixelStride = 2;

        ByteBuffer yBuf = ByteBuffer.allocate(yRowStride * h);
        for (int r = 0; r < h; r++) {
            for (int c = 0; c < w; c++) {
                yBuf.put(r * yRowStride + c, (byte) ((r + c) & 0xFF));
            }
        }
        ByteBuffer uBuf = ByteBuffer.allocate(uvRowStride * (h / 2));
        ByteBuffer vBuf = ByteBuffer.allocate(uvRowStride * (h / 2));
        for (int r = 0; r < h / 2; r++) {
            for (int c = 0; c < w / 2; c++) {
                uBuf.put(r * uvRowStride + c * uvPixelStride, (byte) (0x40 + (c & 0x3F)));
                vBuf.put(r * uvRowStride + c * uvPixelStride, (byte) (0x80 + (r & 0x3F)));
            }
        }

        byte[] nv21 = new byte[w * h * 3 / 2];
        CameraStreamer.scalePlanesToNv21(
                yBuf, yRowStride, 1,
                uBuf, uvRowStride, uvPixelStride,
                vBuf, uvRowStride, uvPixelStride,
                w, h, w, h, nv21);

        assertEquals((byte) 0, nv21[0]);
        assertEquals((byte) ((100 + 200) & 0xFF), nv21[100 * w + 200]);

        // NV21 interleaves V before U starting at offset w * h.
        int uvBase = w * h;
        assertEquals((byte) 0x80, nv21[uvBase]);
        assertEquals((byte) 0x40, nv21[uvBase + 1]);
    }

    @Test
    public void downscalingFrom640x480To256x192PreservesQuadrantColors() {
        int srcW = 640;
        int srcH = 480;
        int dstW = 256;
        int dstH = 192;

        ByteBuffer yBuf = ByteBuffer.allocate(srcW * srcH);
        for (int r = 0; r < srcH; r++) {
            for (int c = 0; c < srcW; c++) {
                byte luma = (c < srcW / 2) ? (byte) 40 : (byte) 210;
                yBuf.put(r * srcW + c, luma);
            }
        }
        ByteBuffer uBuf = ByteBuffer.allocate((srcW / 2) * (srcH / 2));
        ByteBuffer vBuf = ByteBuffer.allocate((srcW / 2) * (srcH / 2));
        for (int i = 0; i < uBuf.capacity(); i++) {
            uBuf.put(i, (byte) 90);
            vBuf.put(i, (byte) 170);
        }

        byte[] nv21 = new byte[dstW * dstH * 3 / 2];
        CameraStreamer.scalePlanesToNv21(
                yBuf, srcW, 1,
                uBuf, srcW / 2, 1,
                vBuf, srcW / 2, 1,
                srcW, srcH, dstW, dstH, nv21);

        assertEquals(40, nv21[10 * dstW + 20] & 0xFF);
        assertEquals(210, nv21[10 * dstW + (dstW - 20)] & 0xFF);

        int uvBase = dstW * dstH;
        assertEquals(170, nv21[uvBase] & 0xFF);
        assertEquals(90, nv21[uvBase + 1] & 0xFF);
    }

    @Test
    public void framedJpegBufferWritesBigEndianSeqHeaderInPlace() throws Exception {
        CameraStreamer.FramedJpegBuffer framed = new CameraStreamer.FramedJpegBuffer(64);
        framed.resetForFrame(0xABCD);
        byte[] fakeJpeg = {(byte) 0xFF, (byte) 0xD8, 0x01, 0x02, (byte) 0xFF, (byte) 0xD9};
        framed.write(fakeJpeg);

        assertEquals(8, framed.totalPacketLength());
        assertEquals(6, framed.jpegPayloadLength());
        byte[] raw = framed.rawBuffer();
        assertEquals((byte) 0xAB, raw[0]);
        assertEquals((byte) 0xCD, raw[1]);
        assertEquals((byte) 0xFF, raw[2]);
        assertEquals((byte) 0xD9, raw[7]);

        // Wraparound to 0x0000 reuses the same backing array without copying.
        framed.resetForFrame(0x0000);
        framed.write(0x55);
        assertSame(raw, framed.rawBuffer());
        assertEquals(3, framed.totalPacketLength());
        assertEquals(0, raw[0]);
        assertEquals(0, raw[1]);
        assertEquals(0x55, raw[2]);
    }
}
