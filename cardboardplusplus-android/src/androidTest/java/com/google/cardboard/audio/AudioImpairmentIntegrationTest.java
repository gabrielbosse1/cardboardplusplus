package com.google.cardboard.audio;

import static org.junit.Assert.*;

import android.content.Context;
import android.util.Base64;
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

    static {
        System.loadLibrary("cardboard_jni");
    }

    // Synthetic 20 ms 48 kHz stereo sine wave frame (zero user media).
    private static final String SYNTHETIC_SINE_B64 =
            "/LTrb/wwOgNm7SlSLs6OgD8P71+sVgAuZ8+gIaH89qSoipaFPAdJ84mvc1C/HMCpk3prReNxSuBhcVV374665HmmOYa6943txghTP0cTEJeUaZw4Kvsuctel+DPghWfQg3Z+Gyik88Mh2Y26VwsBz0xljSZVozjLgAAAAAH54HhgfzffhIMzO0Q59IlrxUQ59FCT+T//VeqRKviv9F2lzkdSpPCZxqo47uj1QMFt/za8NkAg1NsuOGRgNeaLs3wVEKrDv4xd/w4o0nzOuyabpGdYLp01VoPLKySljqJBxV7IWpBXHyVUibaTj1BmCf/EfpE2pbfX1S19B+tt";

    private static final byte[] SYNTHETIC_OPUS_FRAME =
            Base64.decode(SYNTHETIC_SINE_B64, Base64.DEFAULT);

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
            Thread.sleep(220L);
            for (int seq = 80; seq < 105; seq++) {
                sendCba1(tx, loopback, testPort, 1001L, seq);
                Thread.sleep(15L);
            }
            Thread.sleep(180L);

            // Phase 5: stream rollover to 1002L + stale packet from retired 1001L.
            for (int seq = 0; seq < 20; seq++) {
                sendCba1(tx, loopback, testPort, 1002L, seq);
                if (seq == 3) {
                    sendCba1(tx, loopback, testPort, 1001L, 106);
                }
                Thread.sleep(15L);
            }

            long deadline = System.currentTimeMillis() + 3000L;
            while (System.currentTimeMillis() < deadline && receiver.getDecodedFrames() < 60) {
                Thread.sleep(50L);
            }

            AudioJitterBuffer.StatsSnapshot snap = receiver.getJitterSnapshot();
            assertTrue("Expected >= 60 decoded Opus frames, got " + receiver.getDecodedFrames(),
                    receiver.getDecodedFrames() >= 60);
            assertTrue("AudioTrack must receive continuous stereo samples, got "
                            + receiver.getWrittenSamples(),
                    receiver.getWrittenSamples() >= 50L * 1920L);
            assertTrue("Decoded stereo PCM must contain nonzero audio",
                    receiver.getNonzeroSamples() > 1000L);
            assertTrue("Retired stream packet must be categorized as staleStreamDrops",
                    snap.staleStreamDrops >= 1L);
            String diag = receiver.toDiagnosticsJson();
            assertTrue(diag.contains("\"decodedFrames\":"));
            assertTrue(diag.contains("\"hardwareUnderruns\":"));
        } finally {
            receiver.stop();
        }
    }

    @Test
    public void standaloneBridgeModePlaysWithoutDriverDiscoveryAck() throws Exception {
        Context ctx = InstrumentationRegistry.getInstrumentation().getTargetContext();
        InetAddress loopback = InetAddress.getByName("127.0.0.1");
        int testPort = 45077;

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
                    && receiver.getWrittenSamples() < 20L * 1920L) {
                Thread.sleep(50L);
            }

            assertTrue("Standalone Bridge audio must decode without driver ACK, decoded="
                            + receiver.getDecodedFrames(),
                    receiver.getDecodedFrames() >= 25);
            assertTrue("AudioTrack must receive nonzero samples in standalone Bridge mode",
                    receiver.getNonzeroSamples() > 500L);
        } finally {
            receiver.stop();
        }
    }
}
