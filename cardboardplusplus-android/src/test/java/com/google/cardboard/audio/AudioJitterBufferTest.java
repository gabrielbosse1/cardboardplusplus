package com.google.cardboard.audio;

import static org.junit.Assert.*;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import org.junit.Test;

/**
 * Deterministic unit and impairment tests for {@link AudioJitterBuffer}.
 */
public class AudioJitterBufferTest {

    private static byte[] buildCba1Packet(long streamId, int seq, byte[] payload) {
        ByteBuffer b = ByteBuffer.allocate(24 + payload.length).order(ByteOrder.BIG_ENDIAN);
        b.putInt(AudioJitterBuffer.MAGIC_CBA1);
        b.putLong(streamId);
        b.putInt(seq);
        b.putLong(Integer.toUnsignedLong(seq) * AudioJitterBuffer.SAMPLES_PER_FRAME);
        b.put(payload);
        return b.array();
    }

    @Test
    public void sequentialStreamPrebuffersAndDecodesWithZeroLoss() {
        AudioJitterBuffer jb = new AudioJitterBuffer();
        long t = 1000L;
        for (int seq = 0; seq < 10; seq++) {
            byte[] pkt = buildCba1Packet(101L, seq, new byte[] {(byte) seq, 0x42});
            assertEquals(
                    seq == 0
                            ? AudioJitterBuffer.IngestStatus.NEW_STREAM_BUFFERED
                            : AudioJitterBuffer.IngestStatus.BUFFERED,
                    jb.ingest(pkt, pkt.length, t));
            t += 20L;
        }
        assertTrue(jb.isReadyForPlayback());

        for (int seq = 0; seq < 10; seq++) {
            AudioJitterBuffer.PollResult res = jb.pollFrame(t);
            assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, res.kind);
            assertEquals((byte) seq, res.opusPayload[0]);
            t += 20L;
        }

        AudioJitterBuffer.StatsSnapshot s = jb.snapshot();
        assertEquals(10, s.validPacketsReceived);
        assertEquals(10, s.decodedFrames);
        assertEquals(0, s.lostPackets);
        assertEquals(0, s.concealedFrames);
        assertEquals(0, s.lateResets);
    }

    @Test
    public void outOfOrderWithinWindowCountsZeroLostPackets() {
        AudioJitterBuffer jb = new AudioJitterBuffer();
        int[] arrivalOrder = {0, 2, 1, 4, 3, 5};
        long t = 500L;
        for (int seq : arrivalOrder) {
            byte[] pkt = buildCba1Packet(202L, seq, new byte[] {(byte) (seq + 10)});
            jb.ingest(pkt, pkt.length, t);
            t += 15L;
        }

        for (int seq = 0; seq < 6; seq++) {
            AudioJitterBuffer.PollResult res = jb.pollFrame(t);
            assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, res.kind);
            assertEquals((byte) (seq + 10), res.opusPayload[0]);
            t += 20L;
        }
        assertEquals("Reordered packets arriving before playout must not inflate loss",
                0L, jb.snapshot().lostPackets);
    }

    @Test
    public void schedulerStallFollowedByLargeSequenceJumpRecoversWithoutOneSecondDeadlock() {
        AudioJitterBuffer jb = new AudioJitterBuffer();
        long t = 1000L;
        for (int seq = 0; seq < 4; seq++) {
            byte[] pkt = buildCba1Packet(303L, seq, new byte[] {(byte) seq});
            jb.ingest(pkt, pkt.length, t);
            t += 20L;
        }
        assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, jb.pollFrame(t).kind);

        // Simulate a 200ms OS scheduler stall followed by a jump of 12 packets (>= 8)
        // and then a jump of 30 packets (>= MAX_BUFFER_FRAMES). Both must recover
        // immediately on the next prebuffer (60ms), never deadlocking for 1000ms.
        jb.onSchedulerStall();
        t += 240L;
        for (int seq = 16; seq < 20; seq++) {
            byte[] pkt = buildCba1Packet(303L, seq, new byte[] {(byte) seq});
            assertEquals(AudioJitterBuffer.IngestStatus.BUFFERED, jb.ingest(pkt, pkt.length, t));
            t += 20L;
        }
        AudioJitterBuffer.PollResult midRecover = jb.pollFrame(t);
        assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, midRecover.kind);

        // Now jump by 40 sequence numbers (> MAX_BUFFER_FRAMES = 24).
        for (int seq = 60; seq < 64; seq++) {
            byte[] pkt = buildCba1Packet(303L, seq, new byte[] {(byte) seq});
            jb.ingest(pkt, pkt.length, t);
            t += 20L;
        }
        assertTrue("Buffer must re-arm immediately after large sequence jump", jb.isReadyForPlayback());
        AudioJitterBuffer.PollResult bigJumpRecover = jb.pollFrame(t);
        assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, bigJumpRecover.kind);
        assertEquals(60, bigJumpRecover.opusPayload[0]);
    }

    @Test
    public void burstDropConcealsBoundedPlcThenResynchronizesWithExactLossCount() {
        AudioJitterBuffer jb = new AudioJitterBuffer();
        long t = 2000L;
        for (int seq = 0; seq < 3; seq++) {
            byte[] pkt = buildCba1Packet(404L, seq, new byte[] {(byte) seq});
            jb.ingest(pkt, pkt.length, t);
            t += 20L;
        }
        for (int seq = 0; seq < 3; seq++) {
            assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, jb.pollFrame(t).kind);
            t += 20L;
        }

        // Drop 6 frames (seq 3..8), deliver seq 9..12.
        for (int seq = 9; seq <= 12; seq++) {
            byte[] pkt = buildCba1Packet(404L, seq, new byte[] {(byte) seq});
            jb.ingest(pkt, pkt.length, t);
            t += 20L;
        }

        int plcCount = 0;
        AudioJitterBuffer.PollResult recovered = null;
        for (int step = 0; step < 8; step++) {
            AudioJitterBuffer.PollResult r = jb.pollFrame(t);
            t += 20L;
            if (r.kind == AudioJitterBuffer.PollKind.CONCEAL_PLC) {
                plcCount++;
            } else if (r.kind == AudioJitterBuffer.PollKind.DECODE_FRAME) {
                recovered = r;
                break;
            }
        }
        assertNotNull("Must resynchronize onto seq 9", recovered);
        assertEquals(9, recovered.opusPayload[0]);
        assertTrue("PLC streak must stay bounded", plcCount <= AudioJitterBuffer.MAX_CONCEAL_STREAK);
        assertEquals("Exact 6 missing packets must be accounted once", 6L, jb.snapshot().lostPackets);
    }

    @Test
    public void unsigned32BitSequenceWraparoundMaintainsOrder() {
        AudioJitterBuffer jb = new AudioJitterBuffer();
        int startSeq = -2; // 0xFFFFFFFE
        long t = 5000L;
        for (int i = 0; i < 6; i++) {
            int wireSeq = startSeq + i;
            byte[] pkt = buildCba1Packet(505L, wireSeq, new byte[] {(byte) i});
            jb.ingest(pkt, pkt.length, t);
            t += 20L;
        }
        for (int i = 0; i < 6; i++) {
            AudioJitterBuffer.PollResult r = jb.pollFrame(t);
            assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, r.kind);
            assertEquals((byte) i, r.opusPayload[0]);
            t += 20L;
        }
        assertEquals(0L, jb.snapshot().lostPackets);
    }

    @Test
    public void malformedTruncatedOversizedAndStaleStreamPacketsAreCategorized() {
        AudioJitterBuffer jb = new AudioJitterBuffer();

        // Truncated (<= 24 header bytes).
        assertEquals(
                AudioJitterBuffer.IngestStatus.DROPPED_TRUNCATED,
                jb.ingest(new byte[24], 24, 100L));

        // Oversized (> 24 + 1275 bytes).
        byte[] huge = new byte[AudioJitterBuffer.MAX_DATAGRAM_BYTES + 1];
        assertEquals(
                AudioJitterBuffer.IngestStatus.DROPPED_OVERSIZED,
                jb.ingest(huge, huge.length, 100L));

        // Bad magic.
        ByteBuffer badMagic = ByteBuffer.allocate(30).order(ByteOrder.BIG_ENDIAN);
        badMagic.putInt(0x12345678).putLong(1L).putInt(0).putLong(0L);
        assertEquals(
                AudioJitterBuffer.IngestStatus.DROPPED_BAD_HEADER,
                jb.ingest(badMagic.array(), 30, 100L));

        // Mismatched timestamp (stamp != seq * 960).
        ByteBuffer badStamp = ByteBuffer.allocate(30).order(ByteOrder.BIG_ENDIAN);
        badStamp.putInt(AudioJitterBuffer.MAGIC_CBA1).putLong(1L).putInt(2).putLong(999L);
        assertEquals(
                AudioJitterBuffer.IngestStatus.DROPPED_BAD_HEADER,
                jb.ingest(badStamp.array(), 30, 100L));

        // Stream 1 -> Stream 2 -> stale packet from Stream 1.
        byte[] s1 = buildCba1Packet(10L, 0, new byte[] {1});
        byte[] s2 = buildCba1Packet(20L, 0, new byte[] {2});
        assertEquals(AudioJitterBuffer.IngestStatus.NEW_STREAM_BUFFERED, jb.ingest(s1, s1.length, 200L));
        assertEquals(AudioJitterBuffer.IngestStatus.NEW_STREAM_BUFFERED, jb.ingest(s2, s2.length, 220L));
        assertEquals(AudioJitterBuffer.IngestStatus.DROPPED_STALE_STREAM, jb.ingest(s1, s1.length, 240L));

        AudioJitterBuffer.StatsSnapshot snap = jb.snapshot();
        assertEquals(1L, snap.truncatedDrops);
        assertEquals(1L, snap.oversizedDrops);
        assertEquals(2L, snap.malformedHeaderDrops);
        assertEquals(1L, snap.staleStreamDrops);
    }

    @Test
    public void headroomGrowsWhenReserveIsConsumedAndShrinksWhenUnused() {
        AudioJitterBuffer jb = new AudioJitterBuffer();
        long t = 50_000L;
        int seq = 0;
        // Prime playout, then starve every third poll so the buffer runs down
        // into the spike reserve.
        for (int n = 0; n < 4; n++) {
            byte[] pkt = buildCba1Packet(909L, seq++, new byte[] {1});
            jb.ingest(pkt, pkt.length, t);
            t += 20L;
        }
        for (int n = 0; n < AudioJitterBuffer.HEADROOM_WINDOW_POLLS * 3; n++) {
            if (n % 3 != 2) {
                byte[] pkt = buildCba1Packet(909L, seq++, new byte[] {1});
                jb.ingest(pkt, pkt.length, t);
            }
            jb.pollFrame(t);
            t += 20L;
        }
        int grown = jb.snapshot().headroomFrames;
        assertTrue("consuming the reserve must grow the headroom", grown > AudioJitterBuffer.MIN_HEADROOM_FRAMES);

        // Now a sustained deep backlog that never touches the reserve: the
        // extra latency must be reclaimed.
        for (int n = 0; n < 18; n++) {
            byte[] pkt = buildCba1Packet(909L, seq++, new byte[] {1});
            jb.ingest(pkt, pkt.length, t);
        }
        for (int n = 0; n < AudioJitterBuffer.HEADROOM_WINDOW_POLLS * 4; n++) {
            byte[] pkt = buildCba1Packet(909L, seq++, new byte[] {1});
            jb.ingest(pkt, pkt.length, t);
            jb.pollFrame(t);
            t += 20L;
        }
        assertEquals("unused headroom must be reclaimed to the reserve floor",
                AudioJitterBuffer.MIN_HEADROOM_FRAMES, jb.snapshot().headroomFrames);
    }

    @Test
    public void highNetworkJitterAndUnderrunFeedbackAdaptTargetDepth() {
        AudioJitterBuffer jb = new AudioJitterBuffer();
        long baseMs = 10_000L;
        for (int seq = 0; seq < 20; seq++) {
            long jitterOffset = (seq % 2 == 0) ? 0L : 45L;
            byte[] pkt = buildCba1Packet(707L, seq, new byte[] {1, 2});
            jb.ingest(pkt, pkt.length, baseMs + seq * 20L + jitterOffset);
        }
        jb.noteAudioTrackUnderrun();
        AudioJitterBuffer.StatsSnapshot snap = jb.snapshot();
        assertTrue("Target depth must increase above baseline under jitter + underrun",
                snap.targetDepthFrames >= 4);
        assertTrue("Target depth must stay within ceiling",
                snap.targetDepthFrames <= AudioJitterBuffer.MAX_TARGET_FRAMES);
    }
}
