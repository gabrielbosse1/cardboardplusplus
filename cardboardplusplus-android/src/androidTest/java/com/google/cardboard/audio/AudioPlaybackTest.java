package com.google.cardboard.audio;

import static org.junit.Assert.assertTrue;
import android.content.Context;
import android.util.Base64;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import org.junit.Test;
import org.junit.runner.RunWith;

@RunWith(AndroidJUnit4.class)
public class AudioPlaybackTest {
  // 20 ms 48 kHz stereo sine frame produced by the Bridge's bundled Opus
  // encoder. This tests the product receiver, JNI decoder and real AudioTrack.
  private static final String FRAME = "/LTrb/wwOgNm7SlSLs6OgD8P71+sVgAuZ8+gIaH89qSoipaFPAdJ84mvc1C/HMCpk3prReNxSuBhcVV374665HmmOYa6943txghTP0cTEJeUaZw4Kvsuctel+DPghWfQg3Z+Gyik88Mh2Y26VwsBz0xljSZVozjLgAAAAAH54HhgfzffhIMzO0Q59IlrxUQ59FCT+T//VeqRKviv9F2lzkdSpPCZxqo47uj1QMFt/za8NkAg1NsuOGRgNeaLs3wVEKrDv4xd/w4o0nzOuyabpGdYLp01VoPLKySljqJBxV7IWpBXHyVUibaTj1BmCf/EfpE2pbfX1S19B+tt";
  @Test public void externalBridgeCaptureReachesAudioTrack() throws Exception {
    String enabled = InstrumentationRegistry.getArguments().getString("cbppExternalAudio", "0");
    org.junit.Assume.assumeTrue("1".equals(enabled));
    System.loadLibrary("cardboard_jni");
    Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
    InetAddress host = InetAddress.getByName("10.0.2.2");
    AudioReceiver receiver = new AudioReceiver(context, () -> host);
    receiver.start();
    try {
      long deadline = android.os.SystemClock.elapsedRealtime() + 20000;
      while (android.os.SystemClock.elapsedRealtime() < deadline && receiver.getNonzeroSamples() < 100) {
        Thread.sleep(100);
      }
      assertTrue("Bridge sink capture did not reach AudioTrack", receiver.getNonzeroSamples() >= 100);
    } finally { receiver.stop(); }
  }
  @Test public void opusDatagramsReachAudioTrack() throws Exception {
    System.loadLibrary("cardboard_jni");
    Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
    InetAddress loopback = InetAddress.getByName("127.0.0.1");
    AudioReceiver receiver = new AudioReceiver(context, () -> loopback);
    byte[] opus = Base64.decode(FRAME, Base64.DEFAULT);
    receiver.start();
    try (DatagramSocket socket = new DatagramSocket()) {
      Thread.sleep(300);
      for (int seq = 0; seq < 100; seq++) {
        byte[] data = ByteBuffer.allocate(24 + opus.length).order(ByteOrder.BIG_ENDIAN)
            .putInt(0x43424131).putLong(1234).putInt(seq).putLong((long) seq * 960).put(opus).array();
        socket.send(new DatagramPacket(data, data.length, loopback, 42076));
        Thread.sleep(20);
      }
      assertTrue("no samples written to AudioTrack", receiver.getWrittenSamples() > 0);
      assertTrue("only silence written to AudioTrack", receiver.getNonzeroSamples() > 0);
    } finally { receiver.stop(); }
  }
}
