package com.google.cardboard.video;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import android.media.MediaCodec;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Deque;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;
import org.junit.Test;

/**
 * Deterministic host-JVM tests for {@link VideoDecoder}'s input dequeue
 * timeout contract, backpressure accounting, stalled-decoder invariants, and
 * {@link MediaCodec#BUFFER_FLAG_END_OF_STREAM} drain completion.
 */
public class VideoDecoderBackpressureContractTest {

    /** Minimal Annex-B keyframe: SPS (NAL 7) + PPS (NAL 8) + IDR slice (NAL 5). */
    private static final byte[] KEYFRAME_AU = {
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, (byte) 0xC0, 0x1E,
        (byte) 0xD9, 0x01, 0x41, (byte) 0xF0, 0x11, 0x00, 0x00, 0x03,
        0x00, 0x01, 0x00, 0x00, 0x03, 0x00, 0x3C, 0x0F,
        0x16, 0x2E, 0x48,
        0x00, 0x00, 0x00, 0x01, 0x68, (byte) 0xCE, 0x38, (byte) 0x80,
        0x00, 0x00, 0x00, 0x01, 0x65, (byte) 0x88, (byte) 0x84, 0x21
    };

    /** Minimal Annex-B non-IDR P-frame slice (NAL 1). */
    private static final byte[] P_FRAME_AU = {
        0x00, 0x00, 0x00, 0x01, 0x41, (byte) 0x9A, 0x24, 0x68, 0x11, 0x22
    };

    /**
     * Deterministic simulated codec with a fixed pool of {@code poolCapacity}
     * input buffers, a configurable latency {@code slotRefillLatencyUs} before a
     * busy slot completes into an output buffer, and an optional hard stall toggle.
     */
    private static final class DeterministicCodecBackend implements VideoDecoder.CodecBackend {
        private static final class OutputItem {
            final int slotIndex;
            final int size;
            final int flags;

            OutputItem(int slotIndex, int size, int flags) {
                this.slotIndex = slotIndex;
                this.size = size;
                this.flags = flags;
            }
        }

        private final ByteBuffer[] inputBuffers;
        private final Deque<Integer> freeInputSlots = new ArrayDeque<>();
        private final Deque<OutputItem> inFlightDecode = new ArrayDeque<>();
        private final Deque<OutputItem> readyOutputs = new ArrayDeque<>();
        final List<Long> observedDequeueTimeoutsUs = new ArrayList<>();

        private final long slotRefillLatencyUs;
        private boolean stalled = false;

        DeterministicCodecBackend(int poolCapacity, long slotRefillLatencyUs) {
            this.inputBuffers = new ByteBuffer[poolCapacity];
            this.slotRefillLatencyUs = slotRefillLatencyUs;
            for (int i = 0; i < poolCapacity; i++) {
                inputBuffers[i] = ByteBuffer.allocate(1024);
                freeInputSlots.addLast(i);
            }
        }

        void setStalled(boolean stalled) {
            this.stalled = stalled;
        }

        void completeNextInFlightFrameToOutput() {
            if (!stalled && !inFlightDecode.isEmpty()) {
                readyOutputs.addLast(inFlightDecode.removeFirst());
            }
        }

        @Override
        public boolean isTargetReady(Surface currentSurface) {
            return true;
        }

        @Override
        public void configureAndStart(
                byte[] sps, byte[] pps, int width, int height, Surface targetSurface) {}

        @Override
        public void setOutputSurface(Surface newSurface) {}

        @Override
        public int dequeueInputBuffer(long timeoutUs) {
            observedDequeueTimeoutsUs.add(timeoutUs);
            if (!freeInputSlots.isEmpty()) {
                return freeInputSlots.removeFirst();
            }
            // When not stalled and the caller allows waiting at least slotRefillLatencyUs,
            // one in-flight frame finishes decoding and recycles its input buffer slot.
            if (!stalled
                    && timeoutUs >= slotRefillLatencyUs
                    && !inFlightDecode.isEmpty()) {
                OutputItem finished = inFlightDecode.removeFirst();
                readyOutputs.addLast(new OutputItem(-1, finished.size, finished.flags));
                return finished.slotIndex;
            }
            return MediaCodec.INFO_TRY_AGAIN_LATER;
        }

        @Override
        public ByteBuffer getInputBuffer(int index) {
            return inputBuffers[index];
        }

        @Override
        public void queueInputBuffer(
                int index, int offset, int size, long presentationTimeUs, int flags) {
            if (size == 0 && (flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) == 0) {
                freeInputSlots.addFirst(index);
                return;
            }
            inFlightDecode.addLast(new OutputItem(index, size, flags));
        }

        @Override
        public int dequeueOutputBuffer(long timeoutUs, int[] sizeOutFlagsOut) {
            if (!stalled) {
                while (!inFlightDecode.isEmpty()) {
                    readyOutputs.addLast(inFlightDecode.removeFirst());
                }
            }
            if (readyOutputs.isEmpty()) {
                return MediaCodec.INFO_TRY_AGAIN_LATER;
            }
            OutputItem out = readyOutputs.removeFirst();
            sizeOutFlagsOut[0] = out.size;
            sizeOutFlagsOut[1] = out.flags;
            return out.slotIndex >= 0 ? out.slotIndex : 999;
        }

        @Override
        public float computeOutputVMax(int fallbackHeight) {
            return 1.0f;
        }

        @Override
        public void releaseOutputBuffer(int index, boolean render) {
            if (index >= 0 && index < inputBuffers.length) {
                freeInputSlots.addLast(index);
            }
        }

        @Override
        public void stopAndRelease() {
            freeInputSlots.clear();
            inFlightDecode.clear();
            readyOutputs.clear();
        }
    }

    @Test
    public void zeroVsBoundedWaitObeyExactDequeueTimeoutsAccountingAndDominance() {
        final int totalFrames = 24;
        AtomicLong fakeClockMs = new AtomicLong(1_000L);

        // Arm A: 0 us non-keyframe wait against a 4-slot pool with 1,500 us refill latency.
        DeterministicCodecBackend zeroBackend = new DeterministicCodecBackend(4, 1_500L);
        VideoDecoder zeroDecoder = new VideoDecoder(zeroBackend, null, 0L, fakeClockMs::get);

        // Arm B: 3,000 us bounded non-keyframe wait against the identical pool/latency.
        DeterministicCodecBackend boundedBackend = new DeterministicCodecBackend(4, 1_500L);
        VideoDecoder boundedDecoder =
                new VideoDecoder(boundedBackend, null, 3_000L, fakeClockMs::get);

        for (int i = 0; i < totalFrames; i++) {
            byte[] au = (i == 0) ? KEYFRAME_AU : P_FRAME_AU;
            zeroDecoder.feedFrame(au);
            boundedDecoder.feedFrame(au);
            if ((i % 6) == 5) {
                zeroDecoder.drainWithoutRender();
                boundedDecoder.drainWithoutRender();
            }
        }

        // Verify exact dequeue timeout arguments passed to MediaCodec.dequeueInputBuffer.
        assertEquals(Long.valueOf(5_000L), zeroBackend.observedDequeueTimeoutsUs.get(0));
        assertEquals(Long.valueOf(5_000L), boundedBackend.observedDequeueTimeoutsUs.get(0));
        for (int i = 1; i < totalFrames; i++) {
            assertEquals(Long.valueOf(0L), zeroBackend.observedDequeueTimeoutsUs.get(i));
            assertEquals(Long.valueOf(3_000L), boundedBackend.observedDequeueTimeoutsUs.get(i));
        }

        // Drain both decoders deterministically via BUFFER_FLAG_END_OF_STREAM.
        zeroDecoder.drainWithoutRender();
        assertTrue(zeroDecoder.signalEndOfStream(5_000L));
        zeroDecoder.drainWithoutRender();
        assertTrue(zeroDecoder.isOutputEosReached());

        boundedDecoder.drainWithoutRender();
        assertTrue(boundedDecoder.signalEndOfStream(5_000L));
        boundedDecoder.drainWithoutRender();
        assertTrue(boundedDecoder.isOutputEosReached());

        // Exact frame-accounting invariant: dropped + queued == fed on both arms,
        // and 0-byte EOS marker never inflates queued or decoded counts.
        assertEquals(
                totalFrames,
                zeroDecoder.getInputFramesQueued() + zeroDecoder.getInputFramesDroppedNoBuffer());
        assertEquals(
                totalFrames,
                boundedDecoder.getInputFramesQueued()
                        + boundedDecoder.getInputFramesDroppedNoBuffer());
        assertEquals(zeroDecoder.getInputFramesQueued(), zeroDecoder.getCodecDecodedFrames());
        assertEquals(
                boundedDecoder.getInputFramesQueued(), boundedDecoder.getCodecDecodedFrames());

        // Under 1,500 us refill latency, 0 us drops whenever the 4-slot pool fills
        // whereas 3,000 us bounded wait acquires the refilled slot every time.
        assertTrue("0 us wait must drop frames when 4-slot pool saturates",
                zeroDecoder.getInputFramesDroppedNoBuffer() > 0);
        assertEquals("3,000 us bounded wait must drop 0 frames under 1,500 us refill",
                0L, boundedDecoder.getInputFramesDroppedNoBuffer());
        assertEquals(totalFrames, boundedDecoder.getInputFramesQueued());
        assertTrue(boundedDecoder.getInputFramesQueued() > zeroDecoder.getInputFramesQueued());

        zeroDecoder.release();
        boundedDecoder.release();
    }

    @Test
    public void stalledDecoderInfersZeroAdditionalProgressAndRequestsKeyframeOnIdrDrop() {
        AtomicLong fakeClockMs = new AtomicLong(2_000L);
        AtomicInteger kfRequests = new AtomicInteger();
        DeterministicCodecBackend backend = new DeterministicCodecBackend(3, 1_500L);
        VideoDecoder decoder =
                new VideoDecoder(backend, kfRequests::incrementAndGet, 3_000L, fakeClockMs::get);

        // Fill all 3 input slots and then stall the codec completely.
        decoder.feedFrame(KEYFRAME_AU);
        decoder.feedFrame(P_FRAME_AU);
        decoder.feedFrame(P_FRAME_AU);
        assertEquals(3L, decoder.getInputFramesQueued());
        assertEquals(0L, decoder.getInputFramesDroppedNoBuffer());

        backend.setStalled(true);

        // Feed 5 P-frames and 1 keyframe while stalled: zero additional queued or decoded
        // frames may be inferred, every frame must be counted as dropped, and the dropped
        // keyframe must trigger keyframeRequestCallback.
        for (int i = 0; i < 5; i++) {
            decoder.feedFrame(P_FRAME_AU);
        }
        decoder.feedFrame(KEYFRAME_AU);
        decoder.drainWithoutRender();

        assertEquals("No additional frames may be queued while stalled",
                3L, decoder.getInputFramesQueued());
        assertEquals("Every frame fed during stall must increment dropped counter",
                6L, decoder.getInputFramesDroppedNoBuffer());
        assertEquals("dropped + queued must equal total fed frames (9)",
                9L, decoder.getInputFramesQueued() + decoder.getInputFramesDroppedNoBuffer());
        assertEquals("No decoded frames may be inferred while stalled",
                0L, decoder.getCodecDecodedFrames());
        assertFalse("Stalled decoder must not report EOS", decoder.isOutputEosReached());
        assertEquals("Dropped keyframe must request recovery keyframe", 1, kfRequests.get());

        // Unstall and verify deterministic EOS completion recovers all 3 queued frames.
        backend.setStalled(false);
        backend.completeNextInFlightFrameToOutput();
        decoder.drainWithoutRender();
        assertTrue(decoder.signalEndOfStream(5_000L));
        decoder.drainWithoutRender();
        assertTrue(decoder.isOutputEosReached());
        assertEquals(3L, decoder.getCodecDecodedFrames());

        decoder.release();
    }
}
