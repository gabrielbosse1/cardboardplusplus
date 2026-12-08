package com.google.cardboard.audio;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.TreeMap;

/**
 * Adaptive, sequence-unwrapping jitter buffer for CBA1 Opus downlink frames
 * (48 kHz stereo, 20 ms / 960 samples per frame). Categorizes every dropped or
 * malformed packet and bounds latency without wiping buffered audio on transient
 * scheduling jitter or mid-stream sequence gaps.
 */
public final class AudioJitterBuffer {

    public static final int MAGIC_CBA1 = 0x43424131;
    public static final int HEADER_BYTES = 24;
    public static final int SAMPLES_PER_FRAME = 960;
    public static final int MAX_OPUS_BYTES = 1275;
    public static final int MAX_DATAGRAM_BYTES = HEADER_BYTES + MAX_OPUS_BYTES;

    public static final int MIN_TARGET_FRAMES = 2;
    public static final int INITIAL_TARGET_FRAMES = 3;
    public static final int MAX_TARGET_FRAMES = 6;
    public static final int MAX_BUFFER_FRAMES = 24;
    public static final int MAX_CONCEAL_STREAK = 4;

    /** Playout polls per headroom assessment window (60 x 20 ms = 1.2 s). */
    public static final int HEADROOM_WINDOW_POLLS = 60;
    /** Lowest free depth the target must keep below itself: the spike reserve. */
    public static final int MIN_HEADROOM_FRAMES = 1;
    /** Extra headroom grown each time playout consumed the whole band. */
    public static final int MAX_HEADROOM_FRAMES = 3;

    public static final long ACTIVE_PACKET_WINDOW_MS = 200L;
    public static final long IDLE_STREAM_TIMEOUT_MS = 1000L;

    public enum IngestStatus {
        BUFFERED,
        NEW_STREAM_BUFFERED,
        DROPPED_TRUNCATED,
        DROPPED_OVERSIZED,
        DROPPED_BAD_HEADER,
        DROPPED_STALE_STREAM,
        DROPPED_LATE,
        DROPPED_DUPLICATE
    }

    public enum PollKind {
        IDLE,
        PREBUFFERING,
        DECODE_FRAME,
        CONCEAL_PLC
    }

    public static final class PollResult {
        public final PollKind kind;
        public final byte[] opusPayload;
        public final long streamGeneration;

        private PollResult(PollKind kind, byte[] opusPayload, long streamGeneration) {
            this.kind = kind;
            this.opusPayload = opusPayload;
            this.streamGeneration = streamGeneration;
        }

        static PollResult of(PollKind kind, long gen) {
            return new PollResult(kind, null, gen);
        }

        static PollResult decode(byte[] payload, long gen) {
            return new PollResult(PollKind.DECODE_FRAME, payload, gen);
        }
    }

    public static final class StatsSnapshot {
        public final long validPacketsReceived;
        public final long decodedFrames;
        public final long concealedFrames;
        public final long lostPackets;
        public final long lateResets;
        public final long lateDrops;
        public final long duplicateDrops;
        public final long overflowDrops;
        public final long staleStreamDrops;
        public final long truncatedDrops;
        public final long oversizedDrops;
        public final long malformedHeaderDrops;
        public final double jitterMsEwma;
        public final int targetDepthFrames;
        public final int headroomFrames;
        public final int bufferedFrames;
        public final boolean started;

        StatsSnapshot(
                long validPacketsReceived,
                long decodedFrames,
                long concealedFrames,
                long lostPackets,
                long lateResets,
                long lateDrops,
                long duplicateDrops,
                long overflowDrops,
                long staleStreamDrops,
                long truncatedDrops,
                long oversizedDrops,
                long malformedHeaderDrops,
                double jitterMsEwma,
                int targetDepthFrames,
                int headroomFrames,
                int bufferedFrames,
                boolean started) {
            this.validPacketsReceived = validPacketsReceived;
            this.decodedFrames = decodedFrames;
            this.concealedFrames = concealedFrames;
            this.lostPackets = lostPackets;
            this.lateResets = lateResets;
            this.lateDrops = lateDrops;
            this.duplicateDrops = duplicateDrops;
            this.overflowDrops = overflowDrops;
            this.staleStreamDrops = staleStreamDrops;
            this.truncatedDrops = truncatedDrops;
            this.oversizedDrops = oversizedDrops;
            this.malformedHeaderDrops = malformedHeaderDrops;
            this.jitterMsEwma = jitterMsEwma;
            this.targetDepthFrames = targetDepthFrames;
            this.headroomFrames = headroomFrames;
            this.bufferedFrames = bufferedFrames;
            this.started = started;
        }
    }

    private final TreeMap<Long, byte[]> pending = new TreeMap<>();
    private final ArrayDeque<Long> retiredStreams = new ArrayDeque<>(16);

    private boolean haveStream = false;
    private boolean started = false;
    private long activeStreamId = 0L;
    private long streamGeneration = 0L;
    private long unwrapAnchor = 0L;
    private long nextUnwrappedSeq = 0L;
    private long lastPacketAtMs = 0L;
    private int plcStreak = 0;

    private boolean hasTransitEstimate = false;
    private long lastTransitMs = 0L;
    private long lastIngestedSeq = 0L;
    private double jitterMsEwma = 0.0;
    private int targetFrames = INITIAL_TARGET_FRAMES;
    private int underrunBoostFrames = 0;
    private int cleanFramesSinceUnderrun = 0;
    private int headroomFrames = MIN_HEADROOM_FRAMES;
    private int windowMinDepth = Integer.MAX_VALUE;
    private int windowPolls = 0;

    private long validPacketsReceived = 0L;
    private long decodedFrames = 0L;
    private long concealedFrames = 0L;
    private long lostPackets = 0L;
    private long lateResets = 0L;
    private long lateDrops = 0L;
    private long duplicateDrops = 0L;
    private long overflowDrops = 0L;
    private long staleStreamDrops = 0L;
    private long truncatedDrops = 0L;
    private long oversizedDrops = 0L;
    private long malformedHeaderDrops = 0L;

    public synchronized IngestStatus ingest(byte[] datagram, int length, long arrivalMs) {
        if (datagram == null || length <= HEADER_BYTES) {
            truncatedDrops++;
            return IngestStatus.DROPPED_TRUNCATED;
        }
        if (length > MAX_DATAGRAM_BYTES || length > datagram.length) {
            oversizedDrops++;
            return IngestStatus.DROPPED_OVERSIZED;
        }

        ByteBuffer b = ByteBuffer.wrap(datagram, 0, length).order(ByteOrder.BIG_ENDIAN);
        int magic = b.getInt();
        if (magic != MAGIC_CBA1) {
            malformedHeaderDrops++;
            return IngestStatus.DROPPED_BAD_HEADER;
        }
        long streamId = b.getLong();
        int wireSeq = b.getInt();
        long stamp = b.getLong();
        if (stamp != Integer.toUnsignedLong(wireSeq) * SAMPLES_PER_FRAME) {
            malformedHeaderDrops++;
            return IngestStatus.DROPPED_BAD_HEADER;
        }

        if (!haveStream || streamId != activeStreamId) {
            if (retiredStreams.contains(streamId)) {
                staleStreamDrops++;
                return IngestStatus.DROPPED_STALE_STREAM;
            }
            if (haveStream) {
                retiredStreams.addLast(activeStreamId);
                while (retiredStreams.size() > 16) {
                    retiredStreams.removeFirst();
                }
            }
            pending.clear();
            activeStreamId = streamId;
            haveStream = true;
            started = false;
            streamGeneration++;
            unwrapAnchor = Integer.toUnsignedLong(wireSeq);
            nextUnwrappedSeq = unwrapAnchor;
            plcStreak = 0;
            hasTransitEstimate = false;
            jitterMsEwma = 0.0;
            targetFrames = INITIAL_TARGET_FRAMES;
            headroomFrames = MIN_HEADROOM_FRAMES;
            windowMinDepth = Integer.MAX_VALUE;
            windowPolls = 0;

            byte[] payload = Arrays.copyOfRange(datagram, HEADER_BYTES, length);
            pending.put(unwrapAnchor, payload);
            lastPacketAtMs = arrivalMs;
            validPacketsReceived++;
            updateJitterEstimate(unwrapAnchor, arrivalMs, false);
            return IngestStatus.NEW_STREAM_BUFFERED;
        }

        long unwrapped = unwrapSequence(wireSeq);
        boolean contiguous = Math.abs(unwrapped - lastIngestedSeq) <= 4L;
        validPacketsReceived++;
        lastPacketAtMs = arrivalMs;
        updateJitterEstimate(unwrapped, arrivalMs, contiguous);

        if (!started) {
            if (pending.isEmpty()) {
                nextUnwrappedSeq = unwrapped;
            } else if (unwrapped - pending.firstKey() >= MAX_BUFFER_FRAMES) {
                long gap = unwrapped - pending.lastKey() - 1;
                if (gap > 0 && gap <= 5000) {
                    lostPackets += gap;
                }
                lateResets++;
                pending.clear();
                nextUnwrappedSeq = unwrapped;
            } else if (pending.containsKey(unwrapped)) {
                duplicateDrops++;
                return IngestStatus.DROPPED_DUPLICATE;
            } else if (unwrapped < nextUnwrappedSeq) {
                nextUnwrappedSeq = unwrapped;
            }

            byte[] payload = Arrays.copyOfRange(datagram, HEADER_BYTES, length);
            pending.put(unwrapped, payload);
            unwrapAnchor = unwrapped;
            maybePromotePrebuffer();
            return IngestStatus.BUFFERED;
        }

        long delta = unwrapped - nextUnwrappedSeq;
        if (delta < 0) {
            lateDrops++;
            return IngestStatus.DROPPED_LATE;
        }
        if (pending.containsKey(unwrapped)) {
            duplicateDrops++;
            return IngestStatus.DROPPED_DUPLICATE;
        }

        byte[] payload = Arrays.copyOfRange(datagram, HEADER_BYTES, length);
        unwrapAnchor = unwrapped;

        if (delta >= MAX_BUFFER_FRAMES) {
            // Large sequence discontinuity: resynchronize immediately to the incoming
            // sequence rather than ignoring packets until an idle timeout fires.
            long missing = delta - pending.size();
            if (missing > 0 && missing <= 5000) {
                lostPackets += missing;
            }
            lateResets++;
            pending.clear();
            nextUnwrappedSeq = unwrapped;
            pending.put(unwrapped, payload);
            started = false;
            plcStreak = 0;
            maybePromotePrebuffer();
            return IngestStatus.BUFFERED;
        }

        pending.put(unwrapped, payload);
        while (pending.size() > MAX_BUFFER_FRAMES) {
            pending.pollFirstEntry();
            overflowDrops++;
            if (!pending.isEmpty()) {
                nextUnwrappedSeq = pending.firstKey();
            }
        }
        return IngestStatus.BUFFERED;
    }

    public synchronized PollResult pollFrame(long nowMs) {
        PollResult result = pollFrameInner(nowMs);
        if (result.kind == PollKind.DECODE_FRAME || result.kind == PollKind.CONCEAL_PLC) {
            observeHeadroom(pending.size());
        }
        return result;
    }

    /**
     * Headroom feedback, one window at a time. The target keeps a free band
     * of depth below itself as spike reserve. If playout consumed the band
     * (depth reached the floor), the jitter estimate is too optimistic under
     * real spikes: grow the band. If the band was never touched for a whole
     * window, we are paying latency we do not need: shrink it one step.
     * Growth on actual underruns stays immediate (noteAudioTrackUnderrun).
     */
    private void observeHeadroom(int depth) {
        if (depth < windowMinDepth) {
            windowMinDepth = depth;
        }
        if (++windowPolls < HEADROOM_WINDOW_POLLS) {
            return;
        }
        if (windowMinDepth <= MIN_HEADROOM_FRAMES && headroomFrames < MAX_HEADROOM_FRAMES) {
            headroomFrames++;
            recomputeTargetDepth();
        } else if (windowMinDepth >= targetFrames && headroomFrames > MIN_HEADROOM_FRAMES) {
            headroomFrames--;
            recomputeTargetDepth();
        }
        windowMinDepth = Integer.MAX_VALUE;
        windowPolls = 0;
    }

    private PollResult pollFrameInner(long nowMs) {
        if (!haveStream) {
            return PollResult.of(PollKind.IDLE, streamGeneration);
        }

        if (pending.isEmpty() && (nowMs - lastPacketAtMs) > IDLE_STREAM_TIMEOUT_MS) {
            started = false;
            plcStreak = 0;
            return PollResult.of(PollKind.IDLE, streamGeneration);
        }

        if (!started) {
            maybePromotePrebuffer();
            if (!started) {
                return PollResult.of(PollKind.PREBUFFERING, streamGeneration);
            }
        }

        // Smooth backlog trim when sustained clock skew pushes buffer depth
        // well above the adaptive jitter target.
        int trimCeiling = Math.min(MAX_BUFFER_FRAMES, Math.max(16, targetFrames + 12));
        if (pending.size() > trimCeiling) {
            pending.pollFirstEntry();
            overflowDrops++;
            if (!pending.isEmpty() && nextUnwrappedSeq < pending.firstKey()) {
                nextUnwrappedSeq = pending.firstKey();
            }
        }

        byte[] exact = pending.remove(nextUnwrappedSeq);
        if (exact != null) {
            nextUnwrappedSeq++;
            plcStreak = 0;
            decodedFrames++;
            decayUnderrunBoost();
            return PollResult.decode(exact, streamGeneration);
        }

        // Missing nextUnwrappedSeq: conceal short losses with Opus PLC, or jump
        // cleanly to the earliest buffered packet once PLC limit is reached.
        if (!pending.isEmpty()) {
            long earliestBuffered = pending.firstKey();
            if (plcStreak >= MAX_CONCEAL_STREAK || pending.size() >= targetFrames + 2) {
                long skipped = earliestBuffered - nextUnwrappedSeq;
                if (skipped > 0) {
                    lostPackets += skipped;
                }
                nextUnwrappedSeq = earliestBuffered + 1;
                byte[] resynced = pending.remove(earliestBuffered);
                plcStreak = 0;
                decodedFrames++;
                return PollResult.decode(resynced, streamGeneration);
            }
        }

        if (plcStreak < MAX_CONCEAL_STREAK && (nowMs - lastPacketAtMs) <= ACTIVE_PACKET_WINDOW_MS) {
            nextUnwrappedSeq++;
            plcStreak++;
            lostPackets++;
            concealedFrames++;
            return PollResult.of(PollKind.CONCEAL_PLC, streamGeneration);
        }

        started = false;
        plcStreak = 0;
        return PollResult.of(PollKind.PREBUFFERING, streamGeneration);
    }

    /** Records a scheduler stall (>160ms) by re-anchoring playout without deadlock. */
    public synchronized void onSchedulerStall() {
        if (!pending.isEmpty()) {
            while (pending.size() > targetFrames) {
                pending.pollFirstEntry();
                overflowDrops++;
            }
            nextUnwrappedSeq = pending.firstKey();
        } else {
            started = false;
        }
        plcStreak = 0;
        lateResets++;
    }

    /** Records an AudioTrack hardware underrun to nudge target prebuffer depth up. */
    public synchronized void noteAudioTrackUnderrun() {
        if (underrunBoostFrames < 3) {
            underrunBoostFrames++;
        }
        cleanFramesSinceUnderrun = 0;
        recomputeTargetDepth();
    }

    public synchronized boolean isReadyForPlayback() {
        return haveStream && started;
    }

    public synchronized long getStreamGeneration() {
        return streamGeneration;
    }

    public synchronized StatsSnapshot snapshot() {
        return new StatsSnapshot(
                validPacketsReceived,
                decodedFrames,
                concealedFrames,
                lostPackets,
                lateResets,
                lateDrops,
                duplicateDrops,
                overflowDrops,
                staleStreamDrops,
                truncatedDrops,
                oversizedDrops,
                malformedHeaderDrops,
                jitterMsEwma,
                targetFrames,
                headroomFrames,
                pending.size(),
                started);
    }

    private void maybePromotePrebuffer() {
        if (pending.isEmpty()) {
            return;
        }
        long span = pending.lastKey() - pending.firstKey() + 1;
        if (pending.size() >= targetFrames || span >= targetFrames + 1) {
            started = true;
            nextUnwrappedSeq = pending.firstKey();
            plcStreak = 0;
        }
    }

    private long unwrapSequence(int wireSeq) {
        int anchorLow = (int) unwrapAnchor;
        int signedDiff = wireSeq - anchorLow;
        return unwrapAnchor + (long) signedDiff;
    }

    private void updateJitterEstimate(long unwrappedSeq, long arrivalMs, boolean contiguous) {
        long transit = arrivalMs - (unwrappedSeq * 20L);
        if (hasTransitEstimate && contiguous) {
            long d = Math.abs(transit - lastTransitMs);
            jitterMsEwma += (d - jitterMsEwma) / 16.0;
        } else {
            hasTransitEstimate = true;
        }
        lastTransitMs = transit;
        lastIngestedSeq = unwrappedSeq;
        recomputeTargetDepth();
    }

    private void decayUnderrunBoost() {
        if (underrunBoostFrames > 0) {
            cleanFramesSinceUnderrun++;
            if (cleanFramesSinceUnderrun >= 500) {
                underrunBoostFrames--;
                cleanFramesSinceUnderrun = 0;
                recomputeTargetDepth();
            }
        }
    }

    private void recomputeTargetDepth() {
        int jitterFrames = (int) Math.ceil(jitterMsEwma / 20.0);
        int desired = MIN_TARGET_FRAMES + jitterFrames + underrunBoostFrames + headroomFrames;
        targetFrames = Math.max(MIN_TARGET_FRAMES, Math.min(MAX_TARGET_FRAMES, desired));
    }
}
