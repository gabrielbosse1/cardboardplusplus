package com.google.cardboard.video;

import android.os.SystemClock;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import java.util.function.Supplier;

/**
 * Monitors video decode progress and triggers discovery re-announcement or
 * codec reset when input or output stalls beyond threshold windows.
 */
final class VideoWatchdog {

    private static final DebugLog DBG = new DebugLog("VideoWatchdog");
    private static final long STALL_MS = 3000;
    private static final long POLL_MS = 500;
    private static final long OUTPUT_STALL_MS = 1500;
    private static final long RECONFIGURE_INTERVAL_MS = 2000;
    private static final long REANNOUNCE_INTERVAL_MS = 5000;

    private final Runnable reconnectAction;
    private final Runnable reconfigureAction;
    private final Supplier<VideoDecoder> decoderSupplier;
    private final Object lock = new Object();
    private Thread watchdogThread = null;
    private volatile boolean running = false;

    VideoWatchdog(
            String tag,
            Runnable reconnectAction,
            Runnable reconfigureAction,
            Supplier<VideoDecoder> decoderSupplier) {
        this.reconnectAction = reconnectAction;
        this.reconfigureAction = reconfigureAction;
        this.decoderSupplier = decoderSupplier;
    }

    void start() {
        synchronized (lock) {
            if (running || watchdogThread != null) {
                return;
            }
            running = true;
            watchdogThread = new Thread(this::pollLoop, "CbppVideoWatchdog");
            watchdogThread.setDaemon(true);
            watchdogThread.start();
        }
    }

    void stop() {
        Thread t;
        synchronized (lock) {
            running = false;
            t = watchdogThread;
            watchdogThread = null;
        }
        if (t != null) {
            t.interrupt();
            try {
                t.join(300);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private void pollLoop() {
        long lastAnnounceMs = 0;
        long lastFrameSeenAt = 0;
        long lastOutputAtMs = 0;
        long lastReconfigureMs = 0;
        long lastDecodedFrames = -1;
        boolean wasStalled = false;
        boolean wasMuted = false;

        while (running) {
            try {
                Thread.sleep(POLL_MS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                break;
            }
            VideoDecoder decoder = decoderSupplier.get();
            if (decoder == null) {
                continue;
            }
            long now = SystemClock.elapsedRealtime();
            long last = decoder.getLastFrameAtMs();
            if (last > lastFrameSeenAt) {
                lastFrameSeenAt = last;
            }

            long decoded = decoder.getCodecDecodedFrames();
            if (lastDecodedFrames < 0 || decoded != lastDecodedFrames) {
                lastDecodedFrames = decoded;
                lastOutputAtMs = now;
            }

            boolean stalled = lastFrameSeenAt > 0 && (now - lastFrameSeenAt) > STALL_MS;
            if (stalled) {
                if (!wasStalled || now - lastAnnounceMs > REANNOUNCE_INTERVAL_MS) {
                    DBG.w("No video frames for >" + STALL_MS + "ms; re-triggering discovery");
                    DiagnosticsCollector.getInstance().recordEvent(
                            "video", "watchdog_input_stall", "elapsedMs=" + (now - lastFrameSeenAt));
                    lastAnnounceMs = now;
                    if (reconnectAction != null) {
                        reconnectAction.run();
                    }
                }
            }
            wasStalled = stalled;

            boolean muted = decoder.isConfigured()
                    && lastFrameSeenAt > 0
                    && (now - lastFrameSeenAt) <= STALL_MS
                    && (now - lastOutputAtMs) > OUTPUT_STALL_MS;
            if (muted) {
                if (!wasMuted) {
                    DBG.w("Frames arriving but none decoded for >" + OUTPUT_STALL_MS + "ms");
                }
                if (reconfigureAction != null && now - lastReconfigureMs >= RECONFIGURE_INTERVAL_MS) {
                    lastReconfigureMs = now;
                    DiagnosticsCollector.getInstance().recordEvent(
                            "video", "watchdog_output_stall_reset",
                            "sinceOutputMs=" + (now - lastOutputAtMs));
                    reconfigureAction.run();
                }
            }
            wasMuted = muted;
        }
    }
}
