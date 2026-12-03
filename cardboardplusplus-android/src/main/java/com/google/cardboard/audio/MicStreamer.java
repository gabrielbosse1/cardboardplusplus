package com.google.cardboard.audio;

import android.annotation.SuppressLint;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.audiofx.AudioEffect;
import android.media.audiofx.AutomaticGainControl;
import android.media.audiofx.NoiseSuppressor;
import android.os.SystemClock;
import android.util.Log;
import com.google.cardboard.core.AppConstants;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.security.SecureRandom;
import java.util.function.Supplier;

/**
 * Phone microphone uplink: AudioRecord (48 kHz mono PCM16) -> Opus (VOIP,
 * 24 kbps, in-band FEC) -> UDP 42077 to the Bridge, which decodes into the
 * PC virtual microphone. Only started by {@link MicCoordinator} after the
 * user enabled the phone microphone on the Bridge AND the RECORD_AUDIO
 * permission is granted; it never requests permissions itself.
 *
 * <p>Wire format (must match bridge audio/uplink.rs): {@code "CBUP"} | stream
 * id u64 BE | seq u32 BE | timestamp u64 BE (= seq * 960) | Opus packet.
 * Every (re)start uses a fresh random stream id so the Bridge discards
 * anything buffered from a previous session.
 */
public final class MicStreamer {
  private static final String TAG = "MicStreamer";
  static final int SAMPLE_RATE = 48000;
  static final int FRAME_SAMPLES = 960;
  static final int HEADER_LEN = 24;
  static final int MAX_OPUS = 1275;
  static final int BITRATE = 24000;
  static final byte[] MAGIC = {'C', 'B', 'U', 'P'};

  /** Reports capture lifecycle to the coordinator (called on the capture thread). */
  public interface Listener {
    void onCaptureStarted(boolean aec, boolean ns, boolean agc);
    void onCaptureFailed(String reason);
    void onCaptureStopped();
  }

  /** Builds the streamer once the coordinator (its listener) exists. */
  public interface Factory {
    MicStreamer create(Listener listener);
  }

  private final Supplier<InetAddress> peer;
  private final Listener listener;
  private volatile boolean running;
  private Thread worker;
  private volatile long sentFrames;

  public MicStreamer(Supplier<InetAddress> peer, Listener listener) {
    this.peer = peer;
    this.listener = listener;
  }

  public long getSentFrames() {
    return sentFrames;
  }

  public synchronized boolean isRunning() {
    return worker != null && worker.isAlive();
  }

  public synchronized void start() {
    if (worker != null && worker.isAlive()) return;
    running = true;
    worker = new Thread(this::run, "phone-mic-uplink");
    worker.start();
  }

  public synchronized void stop() {
    running = false;
    Thread t = worker;
    worker = null;
    if (t != null) {
      t.interrupt();
      try {
        t.join(500);
      } catch (InterruptedException ignored) {
        Thread.currentThread().interrupt();
      }
    }
  }

  /** Builds one uplink datagram; static so the wire contract is unit-testable. */
  static byte[] buildPacket(long streamId, int seq, byte[] opus, int opusLen) {
    ByteBuffer b = ByteBuffer.allocate(HEADER_LEN + opusLen).order(ByteOrder.BIG_ENDIAN);
    b.put(MAGIC);
    b.putLong(streamId);
    b.putInt(seq);
    b.putLong((seq & 0xFFFFFFFFL) * FRAME_SAMPLES);
    b.put(opus, 0, opusLen);
    return b.array();
  }

  /** Builds the 13-byte tag 0x14 mic status telemetry packet (LE). */
  public static byte[] buildStatusPacket(long timestampMs, int state, boolean aec, boolean ns, boolean agc) {
    ByteBuffer b = ByteBuffer.allocate(13).order(ByteOrder.LITTLE_ENDIAN);
    b.put(AppConstants.TELEMETRY_TAG_MIC_STATUS);
    b.putLong(timestampMs);
    b.put((byte) state);
    b.put((byte) (aec ? 1 : 0));
    b.put((byte) (ns ? 1 : 0));
    b.put((byte) (agc ? 1 : 0));
    return b.array();
  }

  // Enables a platform effect when the device offers one; returns whether
  // it is actually active so the Bridge never displays processing that is
  // not running.
  private static boolean enable(AudioEffect effect) {
    if (effect == null) return false;
    try {
      effect.setEnabled(true);
      return effect.getEnabled();
    } catch (RuntimeException e) {
      return false;
    }
  }

  private static void release(AudioEffect effect) {
    if (effect != null) {
      try {
        effect.release();
      } catch (RuntimeException ignored) {
      }
    }
  }

  @SuppressLint("MissingPermission") // MicCoordinator only starts us when granted.
  private void run() {
    AudioRecord record = null;
    AcousticEchoCanceler aec = null;
    NoiseSuppressor ns = null;
    AutomaticGainControl agc = null;
    long encoder = 0;
    String failure = null;
    try (DatagramSocket socket = new DatagramSocket()) {
      int min = AudioRecord.getMinBufferSize(
          SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
      if (min <= 0) {
        failure = "48 kHz mono capture unsupported (" + min + ")";
        return;
      }
      // VOICE_COMMUNICATION routes through the platform voice pre-processing
      // chain (AEC/NS where the vendor provides it).
      record = new AudioRecord(
          MediaRecorder.AudioSource.VOICE_COMMUNICATION,
          SAMPLE_RATE,
          AudioFormat.CHANNEL_IN_MONO,
          AudioFormat.ENCODING_PCM_16BIT,
          Math.max(min, FRAME_SAMPLES * 2 * 4));
      if (record.getState() != AudioRecord.STATE_INITIALIZED) {
        failure = "AudioRecord init failed";
        return;
      }
      int session = record.getAudioSessionId();
      boolean aecOn = AcousticEchoCanceler.isAvailable() && enable(aec = AcousticEchoCanceler.create(session));
      boolean nsOn = NoiseSuppressor.isAvailable() && enable(ns = NoiseSuppressor.create(session));
      boolean agcOn = AutomaticGainControl.isAvailable() && enable(agc = AutomaticGainControl.create(session));
      encoder = nativeCreateEncoder(BITRATE);
      if (encoder == 0) {
        failure = "Opus encoder init failed";
        return;
      }
      record.startRecording();
      if (record.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
        failure = "microphone busy or blocked";
        return;
      }
      listener.onCaptureStarted(aecOn, nsOn, agcOn);
      long streamId = new SecureRandom().nextLong();
      int seq = 0;
      short[] pcm = new short[FRAME_SAMPLES];
      byte[] opus = new byte[MAX_OPUS];
      int consecutiveReadErrors = 0;
      while (running) {
        int filled = 0;
        while (filled < FRAME_SAMPLES && running) {
          int n = record.read(pcm, filled, FRAME_SAMPLES - filled);
          if (n < 0) {
            // ERROR_DEAD_OBJECT etc.: the capture was interrupted (another
            // app grabbed the mic, audio server restart). Bounded retry,
            // then report failure so the coordinator can restart us.
            if (++consecutiveReadErrors > 10) {
              failure = "capture interrupted (" + n + ")";
              return;
            }
            SystemClock.sleep(20);
            continue;
          }
          consecutiveReadErrors = 0;
          filled += n;
        }
        if (!running) break;
        int len = nativeEncode(encoder, pcm, opus);
        if (len <= 0) continue;
        InetAddress addr = peer.get();
        if (addr == null) {
          // No bridge known yet: keep capturing (keeps the stream timeline
          // continuous) but skip the send.
          seq++;
          continue;
        }
        byte[] datagram = buildPacket(streamId, seq++, opus, len);
        try {
          socket.send(new DatagramPacket(datagram, datagram.length, addr, AppConstants.MIC_PORT));
          sentFrames++;
        } catch (Exception e) {
          // Wi-Fi drop: the next frame retries; never block capture on network.
        }
      }
    } catch (SecurityException e) {
      failure = "permission revoked";
    } catch (Exception e) {
      failure = e.getClass().getSimpleName() + ": " + e.getMessage();
    } finally {
      if (record != null) {
        try {
          record.stop();
        } catch (IllegalStateException ignored) {
        }
        record.release();
      }
      release(aec);
      release(ns);
      release(agc);
      if (encoder != 0) nativeDestroyEncoder(encoder);
      if (failure != null && running) {
        Log.w(TAG, "mic capture failed: " + failure);
        listener.onCaptureFailed(failure);
      } else {
        listener.onCaptureStopped();
      }
      running = false;
    }
  }

  private static native long nativeCreateEncoder(int bitrate);

  private static native void nativeDestroyEncoder(long encoder);

  private static native int nativeEncode(long encoder, short[] pcm, byte[] out);
}
