package com.google.cardboard;

import static org.junit.Assert.*;

import com.google.cardboard.audio.AudioJitterBuffer;
import com.google.cardboard.audio.AudioReceiver;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.video.H264NalParser;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.List;
import org.junit.Test;

/**
 * Deterministic multi-channel protocol replay regression suite exercising
 * peer resolution, Annex-B SPS/PPS/IDR access-unit parsing, impaired CBA1
 * audio burst recovery, and tag 0x15 audio telemetry wire encoding.
 */
public class ProtocolReplayRegressionTest {

    private static byte[] buildCba1(long streamId, int seq, byte marker) {
        ByteBuffer b = ByteBuffer.allocate(28).order(ByteOrder.BIG_ENDIAN);
        b.putInt(AudioJitterBuffer.MAGIC_CBA1);
        b.putLong(streamId);
        b.putInt(seq);
        b.putLong(Integer.toUnsignedLong(seq) * AudioJitterBuffer.SAMPLES_PER_FRAME);
        b.put(marker).put((byte) 0xAA).put((byte) 0x55).put((byte) 0x01);
        return b.array();
    }

    @Test
    public void fullSessionReplayAcrossPeerLearningH264AndImpairedAudio() throws Exception {
        // 1. Session begins in auto-discovery; Bridge control packet arrives first.
        PeerAddressResolver resolver = new PeerAddressResolver(() -> "", () -> false, 15_000L);
        assertNull(resolver.resolveUnicastPeerAt(100L));
        InetAddress pc = InetAddress.getByName("192.168.50.10");
        resolver.notePeerObservedAt(pc, "bridge_ctrl", 200L);
        assertEquals(pc, resolver.resolveUnicastPeerAt(250L));
        assertTrue(resolver.authorizeInboundAudioPeerAt(pc, 260L));

        // 2. Driver emits combined Annex-B SPS(7) + PPS(8) + IDR(5) access unit.
        byte[] accessUnit = {
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E,
            0, 0, 0, 1, 0x68, (byte) 0xCE, 0x38, (byte) 0x80,
            0, 0, 0, 1, 0x65, (byte) 0x88, (byte) 0x84, 0x21
        };
        List<int[]> nals = H264NalParser.splitAccessUnit(accessUnit, accessUnit.length);
        assertEquals(3, nals.size());
        assertEquals(H264NalParser.NAL_SPS, H264NalParser.getNalType(accessUnit, nals.get(0)));
        assertEquals(H264NalParser.NAL_PPS, H264NalParser.getNalType(accessUnit, nals.get(1)));
        assertEquals(H264NalParser.NAL_IDR, H264NalParser.getNalType(accessUnit, nals.get(2)));

        // 3. Bridge streams CBA1 Opus packets with a realistic Wi-Fi impairment trace:
        //    - steady frames 0..9
        //    - reordered pair 11, 10
        //    - burst loss of frames 12..14
        //    - Wi-Fi roam stall + sequence jump to 32..36
        AudioJitterBuffer jb = new AudioJitterBuffer();
        long t = 1_000L;
        for (int seq = 0; seq <= 9; seq++) {
            byte[] p = buildCba1(0xCAFEBABEL, seq, (byte) seq);
            jb.ingest(p, p.length, t);
            t += 20L;
        }
        byte[] p11 = buildCba1(0xCAFEBABEL, 11, (byte) 11);
        byte[] p10 = buildCba1(0xCAFEBABEL, 10, (byte) 10);
        jb.ingest(p11, p11.length, t);
        jb.ingest(p10, p10.length, t + 5L);
        t += 20L;

        // Drain 0..11 cleanly with zero counted losses.
        for (int expected = 0; expected <= 11; expected++) {
            AudioJitterBuffer.PollResult r = jb.pollFrame(t);
            assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, r.kind);
            assertEquals((byte) expected, r.opusPayload[0]);
            t += 20L;
        }
        assertEquals(0L, jb.snapshot().lostPackets);

        // Burst drop 12..14, deliver 15..18.
        for (int seq = 15; seq <= 18; seq++) {
            byte[] p = buildCba1(0xCAFEBABEL, seq, (byte) seq);
            jb.ingest(p, p.length, t);
            t += 20L;
        }
        int decodedAfterDrop = 0;
        for (int i = 0; i < 10 && decodedAfterDrop < 4; i++) {
            AudioJitterBuffer.PollResult r = jb.pollFrame(t);
            t += 20L;
            if (r.kind == AudioJitterBuffer.PollKind.DECODE_FRAME) {
                decodedAfterDrop++;
            }
        }
        assertEquals(4, decodedAfterDrop);
        assertEquals(3L, jb.snapshot().lostPackets);

        // Simulate scheduler stall + sequence jump to 50..54 -> immediate recovery.
        jb.onSchedulerStall();
        for (int seq = 50; seq <= 54; seq++) {
            byte[] p = buildCba1(0xCAFEBABEL, seq, (byte) seq);
            jb.ingest(p, p.length, t);
            t += 20L;
        }
        AudioJitterBuffer.PollResult postRoam = jb.pollFrame(t);
        assertEquals(AudioJitterBuffer.PollKind.DECODE_FRAME, postRoam.kind);
        assertEquals((byte) 50, postRoam.opusPayload[0]);

        // 4. Verify tag 0x15 telemetry reflects exact counters.
        AudioJitterBuffer.StatsSnapshot snap = jb.snapshot();
        byte[] statsPkt = AudioReceiver.buildAudioStatsPacket(
                t, snap.decodedFrames, snap.lateResets, snap.lostPackets);
        ByteBuffer sb = ByteBuffer.wrap(statsPkt).order(ByteOrder.LITTLE_ENDIAN);
        assertEquals((byte) 0x15, sb.get(0));
        assertEquals((int) snap.decodedFrames, sb.getInt(9));
        assertEquals((int) snap.lostPackets, sb.getInt(17));
    }
}
