package com.google.cardboard.video;

import android.os.SystemClock;
import android.util.Log;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.network.NetworkUtils;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.settings.AppSettings;
import com.google.cardboard.telemetry.TelemetrySender;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.function.Supplier;

/**
 * Periodically emits tag 0x13 decode-health telemetry packets for Bridge
 * adaptive bitrate control.
 */
public class NetStatsReporter {

    private static final String TAG = NetStatsReporter.class.getSimpleName();
    static final byte NET_STATS_TAG = AppConstants.TELEMETRY_TAG_NETSTATS;
    static final int NET_STATS_LEN = 21;
    static final long REPORT_INTERVAL_MS = 2000;
    static final long STALL_MS = 3000;

    private final AppSettings appSettings;
    private final Supplier<VideoDecoder> decoderSupplier;
    private final TelemetrySender telemetrySender;
    private volatile PeerAddressResolver peerResolver;

    private Thread reportThread = null;
    private volatile boolean running = false;
    private long lastTotalFrames = 0;
    private int stalls = 0;
    private boolean wasStalled = false;
    private VideoDecoder lastDecoder;

    public NetStatsReporter(AppSettings appSettings, Supplier<VideoDecoder> decoderSupplier) {
        this(appSettings, decoderSupplier, null);
    }

    public NetStatsReporter(
            AppSettings appSettings,
            Supplier<VideoDecoder> decoderSupplier,
            TelemetrySender telemetrySender) {
        this.appSettings = appSettings;
        this.decoderSupplier = decoderSupplier;
        this.telemetrySender = telemetrySender;
    }

    public void setPeerAddressResolver(PeerAddressResolver resolver) {
        this.peerResolver = resolver;
    }

    public static byte[] buildPacket(long timestampMs, int framesDecoded, int stalls, float decodedFps) {
        ByteBuffer buf = ByteBuffer.allocate(NET_STATS_LEN).order(ByteOrder.LITTLE_ENDIAN);
        buf.put(NET_STATS_TAG);
        buf.putLong(timestampMs);
        buf.putInt(framesDecoded);
        buf.putInt(stalls);
        buf.putFloat(decodedFps);
        return buf.array();
    }

    public synchronized void start() {
        if (running || (reportThread != null && reportThread.isAlive())) {
            return;
        }
        running = true;
        reportThread = new Thread(this::reportLoop, "CbppNetStats");
        reportThread.setDaemon(true);
        reportThread.start();
    }

    public synchronized void stop() {
        running = false;
        Thread t = reportThread;
        reportThread = null;
        if (t != null) {
            t.interrupt();
        }
    }

    private void reportLoop() {
        while (running) {
            try {
                Thread.sleep(REPORT_INTERVAL_MS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                break;
            }
            if (!running) {
                break;
            }
            try {
                sendReport();
            } catch (Exception e) {
                Log.w(TAG, "Net stats report failed: " + e.getMessage());
            }
        }
    }

    private void sendReport() throws Exception {
        VideoDecoder decoder = decoderSupplier != null ? decoderSupplier.get() : null;
        int frames = 0;
        float fps = 0f;
        if (decoder != null) {
            if (decoder != lastDecoder) {
                lastDecoder = decoder;
                lastTotalFrames = 0;
                wasStalled = false;
            }
            long total = decoder.getCodecDecodedFrames();
            long delta = total - lastTotalFrames;
            if (delta < 0) {
                delta = total;
            }
            lastTotalFrames = total;
            frames = (int) Math.min(Integer.MAX_VALUE, delta);
            fps = frames * 1000f / REPORT_INTERVAL_MS;
            long last = decoder.getLastFrameAtMs();
            boolean stalled = last > 0 && (SystemClock.elapsedRealtime() - last) > STALL_MS;
            if (stalled && !wasStalled) {
                stalls++;
            }
            wasStalled = stalled;
        }

        byte[] data = buildPacket(SystemClock.elapsedRealtime(), frames, stalls, fps);
        if (telemetrySender != null && telemetrySender.sendDatagram(data)) {
            return;
        }
        PeerAddressResolver resolver = peerResolver;
        InetAddress addr = resolver != null ? resolver.resolveTargetOrBroadcast() : null;
        if (addr == null) {
            addr = NetworkUtils.getPcOrBroadcastAddress(appSettings.getPcIp());
        }
        try (DatagramSocket socket = new DatagramSocket()) {
            socket.setBroadcast(true);
            socket.send(new DatagramPacket(data, data.length, addr, AppConstants.TELEMETRY_PORT));
        }
    }
}
