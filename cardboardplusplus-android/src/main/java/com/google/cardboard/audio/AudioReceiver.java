package com.google.cardboard.audio;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.telemetry.TelemetrySender;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.SocketTimeoutException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.Supplier;

/**
 * Receives CBA1 48 kHz stereo Opus frames on UDP 42076 on a dedicated socket
 * thread and decodes them into AudioTrack on an urgent-audio playback thread
 * through {@link AudioJitterBuffer}.
 */
public final class AudioReceiver {

    private static final String TAG = "AudioReceiver";
    public static final int DEFAULT_PORT = AppConstants.AUDIO_PORT;
    private static final int SAMPLE_RATE = 48000;
    private static final int SAMPLES = AudioJitterBuffer.SAMPLES_PER_FRAME;
    private static final int CHANNELS = 2;
    private static final int SHORTS_PER_FRAME = SAMPLES * CHANNELS;
    private static final int BYTES_PER_FRAME = SHORTS_PER_FRAME * 2;
    private static final long FRAME_PERIOD_NS = 20_000_000L;
    private static final long SCHEDULER_STALL_NS = 160_000_000L;
    private static final long STATS_INTERVAL_MS = 2000L;

    private final AudioManager audioManager;
    private final int listenPort;
    private final Supplier<InetAddress> legacyPeerSupplier;
    private final PeerAddressResolver peerResolver;
    private final TelemetrySender telemetrySender;
    private final AudioJitterBuffer jitterBuffer = new AudioJitterBuffer();
    private final Object wakeMonitor = new Object();

    private volatile boolean running = false;
    private volatile boolean playbackAllowed = true;
    private volatile float focusGain = 1.0f;
    private volatile boolean gainDirty = false;
    private volatile DatagramSocket socket;
    private volatile InetAddress fallbackLockedPeer;

    private Thread rxThread;
    private Thread playThread;

    private final AtomicLong writtenSamples = new AtomicLong();
    private final AtomicLong nonzeroSamples = new AtomicLong();
    private final AtomicLong unauthorizedSenderDrops = new AtomicLong();
    private final AtomicLong partialWrites = new AtomicLong();
    private final AtomicLong zeroWrites = new AtomicLong();
    private final AtomicLong writeErrors = new AtomicLong();
    private final AtomicLong droppedOutputFrames = new AtomicLong();
    private final AtomicLong hardwareUnderruns = new AtomicLong();
    private final AtomicLong focusMutedFrames = new AtomicLong();

    private final AudioAttributes attributes = new AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build();

    private final AudioFocusRequest focusRequest = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attributes)
            .setWillPauseWhenDucked(false)
            .setOnAudioFocusChangeListener(this::handleAudioFocusChange)
            .build();

    private static native long nativeCreate();
    private static native int nativeDecode(long ptr, byte[] input, short[] output);
    private static native void nativeDestroy(long ptr);

    public AudioReceiver(Context context, Supplier<InetAddress> peer) {
        this(context, DEFAULT_PORT, peer, null, null);
    }

    public AudioReceiver(Context context, Supplier<InetAddress> peer, TelemetrySender telemetrySender) {
        this(context, DEFAULT_PORT, peer, null, telemetrySender);
    }

    public AudioReceiver(Context context, PeerAddressResolver peerResolver, TelemetrySender telemetrySender) {
        this(context, DEFAULT_PORT, null, peerResolver, telemetrySender);
    }

    public AudioReceiver(
            Context context,
            int port,
            Supplier<InetAddress> peer,
            PeerAddressResolver peerResolver,
            TelemetrySender telemetrySender) {
        this.audioManager = context != null
                ? (AudioManager) context.getSystemService(Context.AUDIO_SERVICE)
                : null;
        this.listenPort = port > 0 ? port : DEFAULT_PORT;
        this.legacyPeerSupplier = peer;
        this.peerResolver = peerResolver;
        this.telemetrySender = telemetrySender;
    }

    private void handleAudioFocusChange(int change) {
        switch (change) {
            case AudioManager.AUDIOFOCUS_GAIN:
                playbackAllowed = true;
                focusGain = 1.0f;
                gainDirty = true;
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK:
                playbackAllowed = true;
                focusGain = 0.25f;
                gainDirty = true;
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
            case AudioManager.AUDIOFOCUS_LOSS:
                // Only mute if a phone call or communication session owns audio mode.
                if (audioManager != null) {
                    int mode = audioManager.getMode();
                    if (mode == AudioManager.MODE_IN_CALL
                            || mode == AudioManager.MODE_IN_COMMUNICATION
                            || mode == AudioManager.MODE_RINGTONE) {
                        playbackAllowed = false;
                        break;
                    }
                }
                playbackAllowed = true;
                focusGain = 1.0f;
                gainDirty = true;
                break;
            default:
                break;
        }
    }

    public long getWrittenSamples() {
        return writtenSamples.get();
    }

    public long getNonzeroSamples() {
        return nonzeroSamples.get();
    }

    public long getDecodedFrames() {
        return jitterBuffer.snapshot().decodedFrames;
    }

    public long getLostPackets() {
        return jitterBuffer.snapshot().lostPackets;
    }

    public long getConcealedFrames() {
        return jitterBuffer.snapshot().concealedFrames;
    }

    public long getLateResets() {
        return jitterBuffer.snapshot().lateResets;
    }

    public AudioJitterBuffer.StatsSnapshot getJitterSnapshot() {
        return jitterBuffer.snapshot();
    }

    public long getHardwareUnderruns() {
        return hardwareUnderruns.get();
    }

    public long getPartialWrites() {
        return partialWrites.get();
    }

    public long getDroppedOutputFrames() {
        return droppedOutputFrames.get();
    }

    public synchronized void start() {
        if (running) {
            return;
        }
        running = true;
        fallbackLockedPeer = null;
        writtenSamples.set(0);
        nonzeroSamples.set(0);
        unauthorizedSenderDrops.set(0);
        partialWrites.set(0);
        zeroWrites.set(0);
        writeErrors.set(0);
        droppedOutputFrames.set(0);
        hardwareUnderruns.set(0);
        focusMutedFrames.set(0);

        rxThread = new Thread(this::receiveLoop, "CbppAudioNetRx");
        rxThread.setDaemon(true);
        playThread = new Thread(this::playbackLoop, "CbppAudioPlay");
        playThread.setDaemon(true);

        playThread.start();
        rxThread.start();
    }

    public synchronized void stop() {
        running = false;
        DatagramSocket s = socket;
        socket = null;
        if (s != null && !s.isClosed()) {
            s.close();
        }
        synchronized (wakeMonitor) {
            wakeMonitor.notifyAll();
        }
        Thread rx = rxThread;
        Thread play = playThread;
        rxThread = null;
        playThread = null;
        if (rx != null) {
            rx.interrupt();
            try {
                rx.join(1000);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
        if (play != null) {
            play.interrupt();
            try {
                play.join(1000);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private void receiveLoop() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO);
        byte[] recvBuf = new byte[2048];
        try (DatagramSocket sock = new DatagramSocket(null)) {
            sock.setReuseAddress(true);
            sock.bind(new InetSocketAddress(listenPort));
            try {
                sock.setReceiveBufferSize(256 * 1024);
            } catch (Exception ignored) {
            }
            sock.setSoTimeout(200);
            socket = sock;

            DatagramPacket pkt = new DatagramPacket(recvBuf, recvBuf.length);
            while (running && !sock.isClosed()) {
                try {
                    pkt.setLength(recvBuf.length);
                    sock.receive(pkt);
                } catch (SocketTimeoutException timeout) {
                    continue;
                }

                InetAddress sender = pkt.getAddress();
                long nowMs = SystemClock.elapsedRealtime();
                if (!isAuthorizedSender(sender, nowMs)) {
                    unauthorizedSenderDrops.incrementAndGet();
                    continue;
                }

                AudioJitterBuffer.IngestStatus status =
                        jitterBuffer.ingest(recvBuf, pkt.getLength(), nowMs);
                if (status == AudioJitterBuffer.IngestStatus.NEW_STREAM_BUFFERED
                        || jitterBuffer.isReadyForPlayback()) {
                    synchronized (wakeMonitor) {
                        wakeMonitor.notifyAll();
                    }
                }
            }
        } catch (Exception e) {
            if (running) {
                Log.e(TAG, "Audio UDP receive loop stopped", e);
            }
        } finally {
            socket = null;
        }
    }

    private boolean isAuthorizedSender(InetAddress sender, long nowMs) {
        if (sender == null || sender.isAnyLocalAddress() || sender.isMulticastAddress()) {
            return false;
        }
        if (peerResolver != null) {
            return peerResolver.authorizeInboundAudioPeerAt(sender, nowMs);
        }
        if (legacyPeerSupplier != null) {
            InetAddress expected = legacyPeerSupplier.get();
            if (expected != null) {
                return expected.equals(sender);
            }
        }
        if (sender.isLoopbackAddress()) {
            return true;
        }
        InetAddress locked = fallbackLockedPeer;
        if (locked == null) {
            fallbackLockedPeer = sender;
            return true;
        }
        return locked.equals(sender);
    }

    private AudioTrack buildAudioTrack() {
        int minBytes = AudioTrack.getMinBufferSize(
                SAMPLE_RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        if (minBytes <= 0) {
            throw new IllegalStateException("AudioTrack stereo 48 kHz PCM16 unavailable");
        }
        int targetBytes = Math.max(minBytes * 2, BYTES_PER_FRAME * 8);
        AudioTrack track = new AudioTrack.Builder()
                .setAudioAttributes(attributes)
                .setAudioFormat(new AudioFormat.Builder()
                        .setSampleRate(SAMPLE_RATE)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .build())
                .setBufferSizeInBytes(targetBytes)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .build();
        if (track.getState() != AudioTrack.STATE_INITIALIZED) {
            track.release();
            throw new IllegalStateException("AudioTrack failed to initialize");
        }
        return track;
    }

    private void playbackLoop() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
        AudioTrack track = null;
        long decoderPtr = 0L;
        long activeStreamGen = -1L;
        boolean trackPlaying = false;
        boolean focusRequested = false;
        int lastHwUnderrunCount = 0;

        short[] pcm = new short[SHORTS_PER_FRAME];
        long nextTickNs = 0L;
        long lastStatsMs = SystemClock.elapsedRealtime();

        try {
            track = buildAudioTrack();

            while (running) {
                long nowMs = SystemClock.elapsedRealtime();
                if (telemetrySender != null && (nowMs - lastStatsMs) >= STATS_INTERVAL_MS) {
                    lastStatsMs = nowMs;
                    sendAudioStats(nowMs);
                }

                if (!jitterBuffer.isReadyForPlayback()) {
                    synchronized (wakeMonitor) {
                        if (running && !jitterBuffer.isReadyForPlayback()) {
                            wakeMonitor.wait(20L);
                        }
                    }
                }
                if (!running) {
                    break;
                }

                long nowNs = SystemClock.elapsedRealtimeNanos();
                if (nextTickNs == 0L) {
                    nextTickNs = nowNs;
                } else if (nowNs < nextTickNs) {
                    long waitNs = nextTickNs - nowNs;
                    long waitMs = waitNs / 1_000_000L;
                    int subNs = (int) (waitNs % 1_000_000L);
                    if (waitMs > 0 || subNs > 100_000) {
                        Thread.sleep(waitMs, subNs);
                    }
                    nowNs = SystemClock.elapsedRealtimeNanos();
                } else if ((nowNs - nextTickNs) > SCHEDULER_STALL_NS) {
                    jitterBuffer.onSchedulerStall();
                    nextTickNs = nowNs;
                }

                int catchupBudget = 0;
                while (running && SystemClock.elapsedRealtimeNanos() >= nextTickNs && catchupBudget < 3) {
                    catchupBudget++;
                    AudioJitterBuffer.PollResult poll =
                            jitterBuffer.pollFrame(SystemClock.elapsedRealtime());

                    if (poll.kind == AudioJitterBuffer.PollKind.IDLE) {
                        if (trackPlaying) {
                            track.pause();
                            track.flush();
                            trackPlaying = false;
                        }
                        nextTickNs = 0L;
                        break;
                    }

                    if (poll.kind == AudioJitterBuffer.PollKind.PREBUFFERING) {
                        nextTickNs = SystemClock.elapsedRealtimeNanos() + (FRAME_PERIOD_NS / 2);
                        break;
                    }

                    if (poll.streamGeneration != activeStreamGen || decoderPtr == 0L) {
                        if (decoderPtr != 0L) {
                            nativeDestroy(decoderPtr);
                        }
                        decoderPtr = nativeCreate();
                        if (decoderPtr == 0L) {
                            throw new IllegalStateException("Native Opus decoder creation failed");
                        }
                        activeStreamGen = poll.streamGeneration;

                        if (audioManager != null && !focusRequested) {
                            int res = audioManager.requestAudioFocus(focusRequest);
                            focusRequested = true;
                            if (res == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
                                playbackAllowed = true;
                                focusGain = 1.0f;
                            }
                        }
                        if (trackPlaying) {
                            track.pause();
                            track.flush();
                            trackPlaying = false;
                        }
                        DiagnosticsCollector.getInstance().recordEvent(
                                "audio", "stream_decoder_ready", "gen=" + activeStreamGen);
                    }

                    byte[] opusPayload = (poll.kind == AudioJitterBuffer.PollKind.DECODE_FRAME)
                            ? poll.opusPayload
                            : null;
                    int decodedSamples = nativeDecode(decoderPtr, opusPayload, pcm);
                    if (decodedSamples > 0) {
                        if (!playbackAllowed) {
                            focusMutedFrames.incrementAndGet();
                        } else {
                            if (gainDirty) {
                                gainDirty = false;
                                track.setVolume(focusGain);
                            }
                            if (!trackPlaying) {
                                track.play();
                                trackPlaying = true;
                                lastHwUnderrunCount = track.getUnderrunCount();
                            }
                            track = writeCompleteFrame(track, pcm, decodedSamples * CHANNELS);
                            int currentUnderruns = track.getUnderrunCount();
                            if (currentUnderruns > lastHwUnderrunCount) {
                                int deltaU = currentUnderruns - lastHwUnderrunCount;
                                hardwareUnderruns.addAndGet(deltaU);
                                lastHwUnderrunCount = currentUnderruns;
                                jitterBuffer.noteAudioTrackUnderrun();
                            }
                        }
                    }

                    nextTickNs += FRAME_PERIOD_NS;
                }
            }
        } catch (InterruptedException ie) {
            Thread.currentThread().interrupt();
        } catch (Exception e) {
            if (running) {
                Log.e(TAG, "Audio playback loop error", e);
            }
        } finally {
            if (decoderPtr != 0L) {
                nativeDestroy(decoderPtr);
            }
            if (track != null) {
                try {
                    track.stop();
                } catch (IllegalStateException ignored) {
                }
                track.release();
            }
            if (audioManager != null && focusRequested) {
                audioManager.abandonAudioFocusRequest(focusRequest);
            }
        }
    }

    private AudioTrack writeCompleteFrame(AudioTrack track, short[] pcm, int totalShorts)
            throws InterruptedException {
        int offset = 0;
        int zeroSpin = 0;
        while (offset < totalShorts && running) {
            int written = track.write(
                    pcm, offset, totalShorts - offset, AudioTrack.WRITE_NON_BLOCKING);
            if (written > 0) {
                for (int i = offset; i < offset + written; i++) {
                    if (Math.abs((int) pcm[i]) > 100) {
                        nonzeroSamples.incrementAndGet();
                    }
                }
                writtenSamples.addAndGet(written);
                offset += written;
                if (offset < totalShorts) {
                    partialWrites.incrementAndGet();
                    Thread.sleep(2L);
                }
            } else if (written == 0) {
                zeroWrites.incrementAndGet();
                if (++zeroSpin > 3) {
                    droppedOutputFrames.incrementAndGet();
                    break;
                }
                Thread.sleep(2L);
            } else if (written == AudioTrack.ERROR_DEAD_OBJECT) {
                writeErrors.incrementAndGet();
                try {
                    track.release();
                } catch (RuntimeException ignored) {
                }
                AudioTrack replacement = buildAudioTrack();
                replacement.setVolume(focusGain);
                replacement.play();
                return replacement;
            } else {
                writeErrors.incrementAndGet();
                droppedOutputFrames.incrementAndGet();
                break;
            }
        }
        return track;
    }

    public static byte[] buildAudioStatsPacket(
            long timestampMs, long lost, long concealed, long lateResets) {
        ByteBuffer buf = ByteBuffer.allocate(21).order(ByteOrder.LITTLE_ENDIAN);
        buf.put(AppConstants.TELEMETRY_TAG_AUDIO_STATS);
        buf.putLong(timestampMs);
        buf.putInt((int) Math.min(Integer.MAX_VALUE, Math.max(0L, lost)));
        buf.putInt((int) Math.min(Integer.MAX_VALUE, Math.max(0L, concealed)));
        buf.putInt((int) Math.min(Integer.MAX_VALUE, Math.max(0L, lateResets)));
        return buf.array();
    }

    private void sendAudioStats(long nowMs) {
        try {
            AudioJitterBuffer.StatsSnapshot s = jitterBuffer.snapshot();
            byte[] data = buildAudioStatsPacket(
                    nowMs, s.lostPackets, s.concealedFrames, s.lateResets + hardwareUnderruns.get());
            telemetrySender.sendDatagram(data);
        } catch (Exception e) {
            Log.w(TAG, "Audio stats send failed: " + e.getMessage());
        }
    }

    public String toDiagnosticsJson() {
        AudioJitterBuffer.StatsSnapshot s = jitterBuffer.snapshot();
        return "{\"running\":" + running
                + ",\"packetsReceived\":" + s.validPacketsReceived
                + ",\"decodedFrames\":" + s.decodedFrames
                + ",\"concealedFrames\":" + s.concealedFrames
                + ",\"lostPackets\":" + s.lostPackets
                + ",\"lateResets\":" + s.lateResets
                + ",\"lateDrops\":" + s.lateDrops
                + ",\"duplicateDrops\":" + s.duplicateDrops
                + ",\"overflowDrops\":" + s.overflowDrops
                + ",\"staleStreamDrops\":" + s.staleStreamDrops
                + ",\"truncatedDrops\":" + s.truncatedDrops
                + ",\"oversizedDrops\":" + s.oversizedDrops
                + ",\"malformedHeaderDrops\":" + s.malformedHeaderDrops
                + ",\"unauthorizedSenderDrops\":" + unauthorizedSenderDrops.get()
                + ",\"jitterMs\":" + String.format(java.util.Locale.US, "%.2f", s.jitterMsEwma)
                + ",\"targetDepthFrames\":" + s.targetDepthFrames
                + ",\"bufferedFrames\":" + s.bufferedFrames
                + ",\"writtenSamples\":" + writtenSamples.get()
                + ",\"nonzeroSamples\":" + nonzeroSamples.get()
                + ",\"hardwareUnderruns\":" + hardwareUnderruns.get()
                + ",\"partialWrites\":" + partialWrites.get()
                + ",\"zeroWrites\":" + zeroWrites.get()
                + ",\"writeErrors\":" + writeErrors.get()
                + ",\"droppedOutputFrames\":" + droppedOutputFrames.get()
                + ",\"focusMutedFrames\":" + focusMutedFrames.get() + "}";
    }
}
