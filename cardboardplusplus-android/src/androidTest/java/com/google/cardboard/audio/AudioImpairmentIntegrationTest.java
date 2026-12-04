package com.google.cardboard.audio;

import static org.junit.Assert.*;

import android.content.Context;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import com.google.cardboard.network.PeerAddressResolver;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * End-to-end Android instrumentation tests exercising {@link AudioReceiver},
 * {@link AudioJitterBuffer}, bundled JNI libopus decoding, and real
 * {@code AudioTrack} playback under synthetic Wi-Fi packet loss, reordering,
 * arrival jitter, sequence jumps, stream rollover, and standalone Bridge mode.
 */
@RunWith(AndroidJUnit4.class)
public class AudioImpairmentIntegrationTest {

    // Valid 20 ms 48 kHz stereo CELT-only Opus frame (synthetic tone, zero user media).
    private static final byte[] SYNTHETIC_OPUS_FRAME = {
        (byte) 0xfc, (byte) 0xff, (byte) 0xfe
    };

    private static byte[] buildCba1(long streamId, int seq) {
        ByteBuffer b = ByteBuffer.allocate(24 + SYNTHETIC_OPUS_FRAME.length)
                .order(ByteOrder.BIG_ENDIAN);
        b.putInt(AudioJitterBuffer.MAGIC_CBA1);
        b.putLong(streamId);
        b.putInt(seq);
        b.putLong(Integer.toUnsignedLong(seq) * AudioJitterBuffer.SAMPLES_PER_FRAME);
        b.put(SYNTHETIC_OPUS_FRAME);
        return b.array();
    }

    private static void sendCba1(
            DatagramSocket tx, InetAddress dst, int port, long streamId, int seq) throws Exception {
        byte[] wire = buildCba1(streamId, seq);
        tx.send(new DatagramPacket(wire, wire.length, dst, port));
    }

    @Test
    public void impairedLoopbackStreamRecoversWithoutCutoffOrPartialFrameLoss() throws Exception {
        Context ctx = InstrumentationRegistry.getInstrumentation().getTargetContext();
        InetAddress loopback = InetAddress.getByName("127.0.0.1");
        int testPort = 45076;

        AudioReceiver receiver = new AudioReceiver(ctx, testPort, () -> loopback, null, null);
        receiver.start();
        try (DatagramSocket tx = new DatagramSocket()) {
            Thread.sleep(120L);

            // Phase 1: steady 25 frames on stream 1.
            for (int seq = 0; seq < 25; seq++) {
                sendCba1(tx, loopback, testPort, 1001L, seq);
                Thread.sleep(15L);
            }

            // Phase 2: out-of-order pair (26 before 25) + jitter spike.
            sendCba1(tx, loopback, testPort, 1001L, 26);
            Thread.sleep(35L);
            sendCba1(tx, loopback, testPort, 1001L, 25);
            Thread.sleep(10L);

            // Phase 3: burst loss of 4 frames (27..30 dropped), resume 31..40.
            for (int seq = 31; seq <= 40; seq++) {
                sendCba1(tx, loopback, testPort, 1001L, seq);
                Thread.sleep(15L);
            }

            // Phase 4: 220ms sender stall + large sequence jump (41 -> 80, delta >= 24).
            // Previously this deadlocked AudioReceiver for 1000ms before full teardown.
            Thread.sleep(220L);
            for (int seq = 80; seq < 105; seq++) {
                sendCba1(tx, loopback, testPort, 1001L, seq);
                Thread.sleep(15L);
            }

            // Phase 5: stream rollover to 1002L + stale packet from retired 1001L.
            for (int seq = 0; seq < 15; seq++) {
                sendCba1(tx, loopback, testPort, 1002L, seq);
                if (seq == 3) {
                    sendCba1(tx, loopback, testPort, 1001L, 106);
                }
                Thread.sleep(15L);
            }

            long deadline = System.currentTimeMillis() + 3000L;
            while (System.currentTimeMillis() < deadline && receiver.getDecodedFrames() < 65) {
                Thread.sleep(50L);
            }

            AudioJitterBuffer.StatsSnapshot snap = receiver.snapshotJitterStats();
            assertTrue("Expected >= 65 decoded Opus frames, got " + receiver.getDecodedFrames(),
                    receiver.getDecodedFrames() >= 65);
            assertTrue("AudioTrack playhead must advance continuously, got "
                            + receiver.getPlayHeadFrames(),
                    receiver.getPlayHeadFrames() >= 45L * 960L);
            assertTrue("Retired stream packet must be categorized as staleStreamDrops",
                    snap.staleStreamDrops >= 1L);
            String diag = receiver.toDiagnosticsJson();
            assertTrue(diag.contains("\"decodedFrames\":"));
            assertTrue(diag.contains("\"trackUnderruns\":"));
        } finally {
            receiver.stop();
        }
    }

    @Test
    public void standaloneBridgeModePlaysWithoutDriverDiscoveryAck() throws Exception {
        Context ctx = InstrumentationRegistry.getInstrumentation().getTargetContext();
        InetAddress loopback = InetAddress.getByName("127.0.0.1");
        int testPort = 45077;

        // Blank configured IP and zero driver ACKs: simulates Bridge-only mode.
        PeerAddressResolver resolver = new PeerAddressResolver(() -> "", () -> false);
        AudioReceiver receiver = new AudioReceiver(ctx, testPort, null, resolver, null);
        receiver.start();
        try (DatagramSocket tx = new DatagramSocket()) {
            Thread.sleep(120L);
            for (int seq = 0; seq < 40; seq++) {
                sendCba1(tx, loopback, testPort, 0xABCD1234L, seq);
                Thread.sleep(15L);
            }

            long deadline = System.currentTimeMillis() + 3000L;
            while (System.currentTimeMillis() < deadline
                    && receiver.getPlayHeadFrames() < 20L * 960L) {
                Thread.sleep(50L);
            }

            assertTrue("Standalone Bridge audio must decode without driver ACK, decoded="
                            + receiver.getDecodedFrames(),
                    receiver.getDecodedFrames() >= 25);
            assertTrue("AudioTrack playhead must advance in standalone Bridge mode, head="
                            + receiver.getPlayHeadFrames(),
                    receiver.getPlayHeadFrames() >= 20L * 960L);
        } finally {
            receiver.stop();
        }
    }
}
