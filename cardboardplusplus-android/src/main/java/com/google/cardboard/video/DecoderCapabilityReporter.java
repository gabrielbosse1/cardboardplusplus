package com.google.cardboard.video;

import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.os.Build;
import android.util.Log;
import com.google.cardboard.core.AppConstants;
import java.util.Arrays;
import java.util.Locale;

/**
 * Queries the maximum supported AVC decode dimensions, preferring hardware
 * decoders with safe API-level checks and software fallback on emulators.
 */
final class DecoderCapabilityReporter {

    private DecoderCapabilityReporter() {}

    static int[] queryDecoderCapability() {
        int[] selected = querySelectedDecoderCap(true);
        if (selected != null) {
            Log.i("DecoderCap", "Selected HW decoder cap: " + selected[0] + "x" + selected[1]);
            return selected;
        }
        int[] hwFallback = queryMinAreaCap(true);
        if (hwFallback != null) {
            Log.i("DecoderCap", "HW decoder cap: " + hwFallback[0] + "x" + hwFallback[1]);
            return hwFallback;
        }
        int[] swSelected = querySelectedDecoderCap(false);
        if (swSelected != null) {
            Log.i("DecoderCap", "SW decoder cap: " + swSelected[0] + "x" + swSelected[1]);
            return swSelected;
        }
        int[] swFallback = queryMinAreaCap(false);
        if (swFallback != null) {
            return swFallback;
        }
        return new int[] {1920, 1080};
    }

    private static int[] querySelectedDecoderCap(boolean requireHardware) {
        try {
            MediaCodecList list = new MediaCodecList(MediaCodecList.ALL_CODECS);
            MediaFormat format = MediaFormat.createVideoFormat(
                    "video/avc", AppConstants.DEFAULT_VIDEO_WIDTH, AppConstants.DEFAULT_VIDEO_HEIGHT);
            String name = list.findDecoderForFormat(format);
            if (name == null) {
                return null;
            }
            for (MediaCodecInfo info : list.getCodecInfos()) {
                if (!info.getName().equals(name) || info.isEncoder()
                        || !Arrays.asList(info.getSupportedTypes()).contains("video/avc")) {
                    continue;
                }
                if (requireHardware && !isHardwareDecoder(info)) {
                    continue;
                }
                return capOf(info);
            }
            return null;
        } catch (Exception e) {
            Log.w("DecoderCap", "Selected-decoder lookup failed", e);
            return null;
        }
    }

    private static int[] queryMinAreaCap(boolean requireHardware) {
        int bestW = 0;
        int bestH = 0;
        long bestArea = Long.MAX_VALUE;
        boolean found = false;

        try {
            MediaCodecList list = new MediaCodecList(MediaCodecList.ALL_CODECS);
            for (MediaCodecInfo info : list.getCodecInfos()) {
                if (info.isEncoder() || !Arrays.asList(info.getSupportedTypes()).contains("video/avc")) {
                    continue;
                }
                if (requireHardware && !isHardwareDecoder(info)) {
                    continue;
                }
                try {
                    int[] cap = capOf(info);
                    if (cap == null || cap[0] <= 0 || cap[1] <= 0) {
                        continue;
                    }
                    long area = (long) cap[0] * cap[1];
                    if (!found || area < bestArea) {
                        bestW = cap[0];
                        bestH = cap[1];
                        bestArea = area;
                        found = true;
                    }
                } catch (Exception ignored) {
                }
            }
        } catch (Exception e) {
            Log.w("DecoderCap", "Decoder enumeration failed", e);
        }

        return found ? new int[] {bestW, bestH} : null;
    }

    private static boolean isHardwareDecoder(MediaCodecInfo info) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            return info.isHardwareAccelerated();
        }
        String lower = info.getName().toLowerCase(Locale.ROOT);
        return !(lower.startsWith("omx.google.")
                || lower.startsWith("c2.android.")
                || lower.contains(".sw."));
    }

    private static int[] capOf(MediaCodecInfo info) {
        MediaCodecInfo.CodecCapabilities caps = info.getCapabilitiesForType("video/avc");
        MediaCodecInfo.VideoCapabilities vc = caps.getVideoCapabilities();
        if (vc == null) {
            return null;
        }
        return new int[] {
            vc.getSupportedWidths().getUpper(),
            vc.getSupportedHeights().getUpper()
        };
    }
}
