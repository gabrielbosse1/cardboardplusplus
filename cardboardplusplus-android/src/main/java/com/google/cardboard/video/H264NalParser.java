package com.google.cardboard.video;

import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * Annex-B NAL splitter, NAL-type classifier, and SPS visible-dimension reader
 * used by {@link VideoDecoder} and H.264 protocol tests.
 */
public final class H264NalParser {

    public static final int NAL_SLICE_NON_IDR = 1;
    public static final int NAL_IDR = 5;
    public static final int NAL_SEI = 6;
    public static final int NAL_SPS = 7;
    public static final int NAL_PPS = 8;

    private H264NalParser() {}

    /** Returns [startOffset, endOffset] spans (including start codes) for all NALs in an AU. */
    public static List<int[]> splitAccessUnit(byte[] data, int length) {
        List<int[]> spans = new ArrayList<>();
        if (data == null || length <= 0) {
            return spans;
        }
        int limit = Math.min(length, data.length);
        int i = 0;
        int currentStart = -1;
        while (i + 2 < limit) {
            int sc = startCodeLen(data, limit, i);
            if (sc > 0) {
                if (currentStart >= 0) {
                    spans.add(new int[] {currentStart, i});
                }
                currentStart = i;
                i += sc;
            } else {
                i++;
            }
        }
        if (currentStart >= 0 && currentStart < limit) {
            spans.add(new int[] {currentStart, limit});
        }
        return spans;
    }

    /** Returns the 5-bit H.264 NAL unit type for a span returned by {@link #splitAccessUnit}. */
    public static int getNalType(byte[] data, int[] span) {
        if (data == null || span == null || span.length < 2) {
            return 0;
        }
        int start = span[0];
        int end = Math.min(span[1], data.length);
        int sc = startCodeLen(data, end, start);
        if (sc == 0 || start + sc >= end) {
            return 0;
        }
        return data[start + sc] & 0x1F;
    }

    /** Returns true when the Annex-B access unit contains an SPS (7) or IDR slice (5). */
    public static boolean isKeyframe(byte[] data, int length) {
        if (data == null || length <= 0) {
            return false;
        }
        int limit = Math.min(length, data.length);
        int i = 0;
        while (i + 2 < limit) {
            int sc = startCodeLen(data, limit, i);
            if (sc > 0) {
                if (i + sc < limit) {
                    int nalType = data[i + sc] & 0x1F;
                    if (nalType == NAL_IDR || nalType == NAL_SPS) {
                        return true;
                    }
                }
                i += sc;
            } else {
                i++;
            }
        }
        return false;
    }

    /** Returns the first NAL of the given type including its start code, or null. */
    public static byte[] extractNal(byte[] data, int nalType) {
        if (data == null) {
            return null;
        }
        int n = data.length;
        int i = 0;
        while (i + 2 < n) {
            int sc = startCodeLen(data, n, i);
            if (sc == 0) {
                i++;
                continue;
            }
            if (i + sc >= n) {
                break;
            }
            int type = data[i + sc] & 0x1F;
            if (type == nalType) {
                int next = findNextStart(data, n, i + sc);
                int end = (next < 0) ? n : next;
                return Arrays.copyOfRange(data, i, end);
            }
            i += sc;
        }
        return null;
    }

    /**
     * Scans an Annex-B access unit in place inside a ByteBuffer without
     * copying it, writing the first NAL of the given type (including its start
     * code) into {@code scratch} and returning the NAL length, or -1 when the
     * AU holds no such NAL or the NAL exceeds {@code scratch.length}. Mirrors
     * the byte-array {@link #extractNal}: the first match ends at the next
     * start code or at {@code length}.
     */
    public static int extractNal(ByteBuffer buf, int length, int nalType, byte[] scratch) {
        if (buf == null || length <= 0 || scratch == null || scratch.length == 0) {
            return -1;
        }
        int limit = Math.min(length, buf.limit());
        int i = 0;
        while (i + 2 < limit) {
            int sc = startCodeLenAt(buf, limit, i);
            if (sc == 0) {
                i++;
                continue;
            }
            if (i + sc >= limit) {
                break;
            }
            int type = buf.get(i + sc) & 0x1F;
            if (type == nalType) {
                int next = findNextStartAt(buf, limit, i + sc);
                int end = (next < 0) ? limit : next;
                int nalLen = end - i;
                if (nalLen > scratch.length) {
                    return -1;
                }
                for (int k = 0; k < nalLen; k++) {
                    scratch[k] = buf.get(i + k);
                }
                return nalLen;
            }
            i += sc;
        }
        return -1;
    }

    private static int startCodeLen(byte[] d, int limit, int i) {
        if (i + 3 < limit && d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 0 && d[i + 3] == 1) {
            return 4;
        }
        if (i + 2 < limit && d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1) {
            return 3;
        }
        return 0;
    }

    private static int findNextStart(byte[] d, int limit, int from) {
        for (int i = Math.max(0, from); i + 2 < limit; i++) {
            if (startCodeLen(d, limit, i) != 0) {
                return i;
            }
        }
        return -1;
    }

    private static int startCodeLenAt(ByteBuffer d, int limit, int i) {
        if (i + 3 < limit && d.get(i) == 0 && d.get(i + 1) == 0 && d.get(i + 2) == 0
                && d.get(i + 3) == 1) {
            return 4;
        }
        if (i + 2 < limit && d.get(i) == 0 && d.get(i + 1) == 0 && d.get(i + 2) == 1) {
            return 3;
        }
        return 0;
    }

    private static int findNextStartAt(ByteBuffer d, int limit, int from) {
        for (int i = Math.max(0, from); i + 2 < limit; i++) {
            if (startCodeLenAt(d, limit, i) != 0) {
                return i;
            }
        }
        return -1;
    }

    /** Decodes visible width and height from SPS RBSP. */
    public static int[] parseSpsDimensions(byte[] sps) {
        try {
            int n = sps.length;
            int off = (n > 4 && sps[2] == 1) ? 3 : (n > 5 && sps[3] == 1 ? 4 : 0);
            byte[] rbsp = new byte[n];
            int rlen = 0;
            for (int i = off; i < n; i++) {
                if (i + 2 < n && sps[i] == 0 && sps[i + 1] == 0 && sps[i + 2] == 3) {
                    rbsp[rlen++] = sps[i];
                    rbsp[rlen++] = sps[i + 1];
                    i += 2;
                } else {
                    rbsp[rlen++] = sps[i];
                }
            }
            BitReader br = new BitReader(rbsp, rlen);
            br.skip(8);
            int profileIdc = br.read(8);
            br.skip(8);
            br.skip(8);
            br.readUe();
            int chromaFormatIdc = 1;
            if (profileIdc == 100 || profileIdc == 110 || profileIdc == 122
                    || profileIdc == 244 || profileIdc == 44 || profileIdc == 83
                    || profileIdc == 86 || profileIdc == 118 || profileIdc == 128
                    || profileIdc == 138 || profileIdc == 139 || profileIdc == 134
                    || profileIdc == 135) {
                chromaFormatIdc = br.readUe();
                br.readUe();
                br.readUe();
                br.skip(1);
                int seqScaling = br.read(1);
                if (seqScaling == 1) {
                    for (int i = 0; i < 8; i++) {
                        int size = (i < 6) ? 16 : 64;
                        int present = br.read(1);
                        if (present == 1) {
                            for (int j = 0; j < size; j++) {
                                br.readSe();
                            }
                        }
                    }
                }
            }
            br.readUe();
            int pocType = br.readUe();
            if (pocType == 0) {
                br.readUe();
            } else if (pocType == 1) {
                br.skip(1);
                br.readSe();
                br.readSe();
                int cycles = br.readUe();
                for (int i = 0; i < cycles; i++) {
                    br.readSe();
                }
            }
            br.readUe();
            br.skip(1);
            int wMbs = br.readUe() + 1;
            int hMbs = br.readUe() + 1;
            int frameMbsOnly = br.read(1);
            if (frameMbsOnly == 0) {
                br.skip(1);
            }
            br.skip(1);
            int codedW = wMbs * 16;
            int codedH = hMbs * 16;
            if (frameMbsOnly == 0) {
                codedH *= 2;
            }
            if (br.read(1) == 1) {
                int cropLeft = br.readUe();
                int cropRight = br.readUe();
                int cropTop = br.readUe();
                int cropBottom = br.readUe();
                int cropUnitX;
                int cropUnitY;
                if (chromaFormatIdc == 0) {
                    cropUnitX = 1;
                    cropUnitY = 2 - frameMbsOnly;
                } else if (chromaFormatIdc == 1) {
                    cropUnitX = 2;
                    cropUnitY = 2 * (2 - frameMbsOnly);
                } else if (chromaFormatIdc == 2) {
                    cropUnitX = 2;
                    cropUnitY = (2 - frameMbsOnly);
                } else {
                    cropUnitX = 1;
                    cropUnitY = (2 - frameMbsOnly);
                }
                int visibleW = codedW - (cropLeft + cropRight) * cropUnitX;
                int visibleH = codedH - (cropTop + cropBottom) * cropUnitY;
                if (visibleW > 0 && visibleH > 0) {
                    return new int[] {visibleW, visibleH};
                }
            }
            return new int[] {codedW, codedH};
        } catch (Exception e) {
            return null;
        }
    }

    private static final class BitReader {
        private final byte[] b;
        private final int len;
        private int pos;

        BitReader(byte[] b, int len) {
            this.b = b;
            this.len = len;
        }

        void skip(int n) {
            pos += n;
        }

        int read(int n) {
            int v = 0;
            for (int i = 0; i < n; i++) {
                int byteIdx = pos >> 3;
                if (byteIdx >= len) {
                    pos++;
                    continue;
                }
                int bit = (b[byteIdx] >> (7 - (pos & 7))) & 1;
                v = (v << 1) | bit;
                pos++;
            }
            return v;
        }

        int readUe() {
            int zeros = 0;
            while (read(1) == 0 && zeros < 31) {
                zeros++;
            }
            if (zeros == 0) {
                return 0;
            }
            if (zeros >= 31 && (pos >> 3) >= len) {
                return 0;
            }
            if (zeros >= 31) {
                return 0;
            }
            return (1 << zeros) - 1 + read(zeros);
        }

        int readSe() {
            int k = readUe();
            if (k % 2 == 0) {
                return -(k / 2);
            }
            return (k + 1) / 2;
        }
    }
}
