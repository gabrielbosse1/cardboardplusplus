package com.google.cardboard.diagnostics;

import java.util.Arrays;

/**
 * Bounded circular latency window recording stage durations in microseconds.
 * Computes exact percentiles over the most recent samples on snapshot.
 */
public final class RollingLatencyTracker {

    public static final class Summary {
        public final long sampleCount;
        public final long lastUs;
        public final long p50Us;
        public final long p95Us;
        public final long maxUs;

        public Summary(long sampleCount, long lastUs, long p50Us, long p95Us, long maxUs) {
            this.sampleCount = sampleCount;
            this.lastUs = lastUs;
            this.p50Us = p50Us;
            this.p95Us = p95Us;
            this.maxUs = maxUs;
        }

        public String toJson() {
            return "{\"samples\":" + sampleCount
                    + ",\"lastUs\":" + lastUs
                    + ",\"p50Us\":" + p50Us
                    + ",\"p95Us\":" + p95Us
                    + ",\"maxUs\":" + maxUs + "}";
        }
    }

    private final long[] ring;
    private int writeIndex = 0;
    private int filled = 0;
    private long totalCount = 0;
    private long lastSampleUs = 0;
    private long lifetimeMaxUs = 0;

    public RollingLatencyTracker() {
        this(128);
    }

    public RollingLatencyTracker(int windowSize) {
        if (windowSize <= 0) {
            throw new IllegalArgumentException("windowSize must be positive");
        }
        this.ring = new long[windowSize];
    }

    public synchronized void recordUs(long durationUs) {
        long clamped = Math.max(0L, durationUs);
        ring[writeIndex] = clamped;
        writeIndex = (writeIndex + 1) % ring.length;
        if (filled < ring.length) {
            filled++;
        }
        totalCount++;
        lastSampleUs = clamped;
        if (clamped > lifetimeMaxUs) {
            lifetimeMaxUs = clamped;
        }
    }

    public void recordNs(long durationNs) {
        recordUs(Math.max(0L, durationNs) / 1000L);
    }

    public synchronized Summary snapshot() {
        if (filled == 0) {
            return new Summary(0L, 0L, 0L, 0L, 0L);
        }
        long[] copy = Arrays.copyOf(ring, filled);
        Arrays.sort(copy);
        int idx50 = (int) Math.min(filled - 1, Math.round((filled - 1) * 0.50));
        int idx95 = (int) Math.min(filled - 1, Math.round((filled - 1) * 0.95));
        long max = Math.max(lifetimeMaxUs, copy[filled - 1]);
        return new Summary(totalCount, lastSampleUs, copy[idx50], copy[idx95], max);
    }

    public synchronized void reset() {
        writeIndex = 0;
        filled = 0;
        totalCount = 0;
        lastSampleUs = 0;
        lifetimeMaxUs = 0;
    }
}
