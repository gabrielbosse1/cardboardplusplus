package com.google.cardboard.video;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import java.nio.ByteBuffer;
import org.junit.Test;

/**
 * Parity and cost harness for in-place SPS/PPS extraction: the ByteBuffer
 * {@link H264NalParser#extractNal} must return the same NAL bytes as the
 * byte-array variant for every position/start-code/size combination, and the
 * in-place scan must not be slower than copying the whole access unit first
 * (the real win scales with access-unit size: a 1440p IDR is tens of KB; the
 * phone speed needs on-device confirmation).
 */
public class H264NalParserPerfTest {

    private static final byte[] SC4 = {0x00, 0x00, 0x00, 0x01};
    private static final byte[] SC3 = {0x00, 0x00, 0x01};
    private static final byte[] SPS = {0x67, 0x42, (byte) 0xC0, 0x1F, (byte) 0xDA,
        0x01, (byte) 0xE0, 0x08, (byte) 0x9F, (byte) 0x96, 0x10};
    private static final byte[] PPS = {0x68, (byte) 0xCE, 0x3C, (byte) 0x80};
    private static final byte[] IDR = {0x65, (byte) 0x88, (byte) 0x84, 0x5A};
    private static final byte[] SEI = {0x06, 0x01, 0x02};

    private static byte[] au(byte[]... parts) {
        int n = 0;
        for (byte[] p : parts) {
            n += p.length;
        }
        byte[] out = new byte[n];
        int pos = 0;
        for (byte[] p : parts) {
            System.arraycopy(p, 0, out, pos, p.length);
            pos += p.length;
        }
        return out;
    }

    private static void checkParity(byte[] data, int nalType, int scratchLen) {
        byte[] ref = H264NalParser.extractNal(data, nalType);
        byte[] scratch = new byte[scratchLen];
        ByteBuffer wrapped = ByteBuffer.wrap(data);
        int len = H264NalParser.extractNal(wrapped, data.length, nalType, scratch);
        byte[] got = (len <= 0) ? null : java.util.Arrays.copyOf(scratch, len);
        if (ref != null && ref.length > scratchLen) {
            // Documented contract: a NAL larger than scratch reports absence.
            assertNull("oversize NAL must report absence", got);
            return;
        }
        assertArrayEquals("nalType=" + nalType + " scratch=" + scratchLen, ref, got);

        // JNI-style direct buffer whose limit exceeds the frame length must
        // scan exactly [0, length) and ignore trailing bytes.
        ByteBuffer padded = ByteBuffer.allocateDirect(data.length + 3);
        padded.put(data);
        padded.put((byte) 0xEE).put((byte) 0xEE).put((byte) 0xEE);
        padded.flip();
        int len2 = H264NalParser.extractNal(padded, data.length, nalType, scratch);
        byte[] got2 = (len2 <= 0) ? null : java.util.Arrays.copyOf(scratch, len2);
        if (ref != null && ref.length > scratchLen) {
            assertNull(got2);
            return;
        }
        assertArrayEquals("padded nalType=" + nalType, ref, got2);
    }

    @Test
    public void byteBufferExtractionMatchesByteArrayExtraction() {
        byte[][] cases = {
            au(SC4, SPS, SC4, PPS, SC4, IDR),
            au(SC3, SPS, SC3, PPS),
            au(SC4, IDR),
            au(SC4, SPS),
            au(SC4, SEI, SC4, SPS, SC4, PPS),
            au(SC4, IDR, SC4, SPS),
            au(SC4, SPS, SC4, IDR),
            au(SC4, SPS, SC3, new byte[] {0x67, (byte) 0x99}, SC4, PPS),
            au(SC4, PPS, SC4, SPS),
            au(SC3, SPS, SC3, PPS),
            au(SC4),
            {},
            au(SC4, SPS, SC4, PPS, SC4, IDR, SC3, SPS),
        };
        for (byte[] data : cases) {
            for (int nalType = 1; nalType <= 12; nalType++) {
                checkParity(data, nalType, 512);
                checkParity(data, nalType, 8);
            }
        }
    }

    private static long benchExtractNsPerKeyframe(
            boolean inPlace, byte[] au, byte[] scratch, int iters) {
        long acc = 0;
        long t0 = System.nanoTime();
        for (int i = 0; i < iters; i++) {
            if (inPlace) {
                ByteBuffer buf = frameBuffer.get();
                acc += H264NalParser.extractNal(buf, au.length, H264NalParser.NAL_SPS, scratch);
                acc += H264NalParser.extractNal(buf, au.length, H264NalParser.NAL_PPS, scratch);
            } else {
                // Mirrors the previous full access-unit heap copy per keyframe.
                byte[] copy = new byte[au.length];
                System.arraycopy(au, 0, copy, 0, au.length);
                byte[] sps = H264NalParser.extractNal(copy, H264NalParser.NAL_SPS);
                byte[] pps = H264NalParser.extractNal(copy, H264NalParser.NAL_PPS);
                acc += (sps != null ? sps.length : 0) + (pps != null ? pps.length : 0);
            }
        }
        long t1 = System.nanoTime();
        if (acc == 42) {
            System.out.print("");
        }
        return (t1 - t0) / iters;
    }

    private static final ThreadLocal<ByteBuffer> frameBuffer = new ThreadLocal<>();

    @Test
    public void inPlaceExtractionIsNotSlowerThanFullAccessUnitCopy() {
        // Synthetic 2880x1620-class IDR: parameter sets + a large slice filler.
        int sliceBytes = 64 * 1024;
        byte[] slice = new byte[sliceBytes];
        java.util.Arrays.fill(slice, (byte) 0x5A);
        byte[] au = au(SC4, SPS, SC4, PPS, SC4, IDR, slice);

        byte[] scratch = new byte[512];
        frameBuffer.set(ByteBuffer.allocateDirect(au.length));
        ByteBuffer frameBuf = frameBuffer.get();
        frameBuf.put(au);
        frameBuf.flip();
        frameBuf.position(0);
        // extractNal reads absolutely within [0, length); restore the position
        // the JNI caller hands to feedDirect (position 0, limit = length).
        frameBuf.limit(au.length);

        for (int w = 0; w < 400; w++) {
            benchExtractNsPerKeyframe(true, au, scratch, 10);
            benchExtractNsPerKeyframe(false, au, scratch, 10);
        }
        long bestInPlace = Long.MAX_VALUE;
        long bestFullCopy = Long.MAX_VALUE;
        for (int round = 0; round < 3; round++) {
            long inPlace = benchExtractNsPerKeyframe(true, au, scratch, 300);
            long fullCopy = benchExtractNsPerKeyframe(false, au, scratch, 300);
            bestInPlace = Math.min(bestInPlace, inPlace);
            bestFullCopy = Math.min(bestFullCopy, fullCopy);
            System.out.printf("sps/pps bench round %d: fullAuCopy=%dns/keyframe inPlace=%dns/keyframe ratio=%.2fx%n",
                    round, fullCopy, inPlace, (double) fullCopy / inPlace);
        }
        System.out.printf("sps/pps bench BEST: fullAuCopy=%dns/keyframe inPlace=%dns/keyframe speedup=%.2fx%n",
                bestFullCopy, bestInPlace, (double) bestFullCopy / bestInPlace);
        assertTrue("in-place extraction must not be slower than a full access-unit copy (fullAuCopy="
                        + bestFullCopy + "ns inPlace=" + bestInPlace + "ns)",
                bestInPlace < bestFullCopy);
    }
}
