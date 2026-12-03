package com.google.cardboard.audio;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.os.SystemClock;
import android.util.Log;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.SocketTimeoutException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayDeque;
import java.util.HashMap;
import java.util.function.Supplier;

/** Bridge system audio, independent of the video decoder and camera. */
public final class AudioReceiver {
  private static final String TAG = "AudioReceiver";
  private static final int PORT = 42076, SAMPLES = 960, MAX_OPUS = 1275;
  private final AudioManager audioManager;
  private final Supplier<InetAddress> peer;
  private volatile boolean running;
  private volatile boolean focused;
  private volatile DatagramSocket socket;
  private volatile long writtenSamples;
  private volatile long nonzeroSamples;
  public long getWrittenSamples() { return writtenSamples; }
  public long getNonzeroSamples() { return nonzeroSamples; }
  private Thread worker;
  private final AudioAttributes attributes = new AudioAttributes.Builder()
      .setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build();
  private final AudioFocusRequest focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
      .setAudioAttributes(attributes).setOnAudioFocusChangeListener(change ->
          focused = change == AudioManager.AUDIOFOCUS_GAIN).build();
  private static native long nativeCreate();
  private static native int nativeDecode(long ptr, byte[] input, short[] output);
  private static native void nativeDestroy(long ptr);

  public AudioReceiver(Context context, Supplier<InetAddress> peer) {
    audioManager = (AudioManager) context.getSystemService(Context.AUDIO_SERVICE);
    this.peer = peer;
  }
  public synchronized void start() {
    if (worker != null && worker.isAlive()) return;
    running = true;
    writtenSamples = 0; nonzeroSamples = 0;
    worker = new Thread(this::run, "pc-audio-receiver");
    worker.start();
  }
  public synchronized void stop() {
    running = false;
    if (socket != null) socket.close();
    Thread old = worker; worker = null;
    if (old != null) {
      try { old.join(1000); } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
    }
  }
  private void run() {
    AudioTrack track = null;
    long decoder = 0;
    try (DatagramSocket sock = new DatagramSocket(PORT)) {
      socket = sock;
      sock.setSoTimeout(10);
      int min = AudioTrack.getMinBufferSize(48000, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
      if (min <= 0) throw new IllegalStateException("AudioTrack format unavailable");
      track = new AudioTrack.Builder().setAudioAttributes(attributes)
          .setAudioFormat(new AudioFormat.Builder().setSampleRate(48000)
              .setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build())
          .setBufferSizeInBytes(Math.max(min, SAMPLES * 2 * 2 * 4))
          .setTransferMode(AudioTrack.MODE_STREAM).build();
      if (track.getState() != AudioTrack.STATE_INITIALIZED) throw new IllegalStateException("AudioTrack init failed");
      track.setBufferSizeInFrames(SAMPLES * 4);
      track.play();
      byte[] datagram = new byte[24 + MAX_OPUS + 1];
      short[] pcm = new short[SAMPLES * 2];
      HashMap<Integer, byte[]> pending = new HashMap<>();
      ArrayDeque<Long> retired = new ArrayDeque<>();
      boolean haveStream = false, started = false;
      long stream = 0, lastPacket = 0, nextPlay = 0;
      int nextSeq = 0;
      while (running) {
        try {
          DatagramPacket p = new DatagramPacket(datagram, datagram.length);
          sock.receive(p);
          InetAddress expected = peer.get();
          if (expected == null || !expected.equals(p.getAddress()) || p.getLength() <= 24 || p.getLength() > 24 + MAX_OPUS) continue;
          ByteBuffer b = ByteBuffer.wrap(datagram, 0, p.getLength()).order(ByteOrder.BIG_ENDIAN);
          if (b.getInt() != 0x43424131) continue;
          long id = b.getLong(); int seq = b.getInt(); long stamp = b.getLong();
          if (stamp != Integer.toUnsignedLong(seq) * SAMPLES) continue;
          if (!haveStream || id != stream) {
            if (retired.contains(id)) continue;
            if (haveStream) { retired.addLast(stream); if (retired.size() > 16) retired.removeFirst(); }
            if (decoder != 0) nativeDestroy(decoder);
            if (audioManager != null && !focused)
              focused = audioManager.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
            decoder = nativeCreate();
            if (decoder == 0) throw new IllegalStateException("Opus decoder init failed");
            track.pause(); track.flush(); track.play();
            pending.clear(); stream = id; haveStream = true; started = false; nextSeq = seq;
          }
          int delta = seq - nextSeq; // wrapping serial-number comparison, limited to 8 frames
          if (delta >= 0 && delta < 8 && !pending.containsKey(seq)) {
            byte[] encoded = new byte[b.remaining()]; b.get(encoded); pending.put(seq, encoded);
            lastPacket = SystemClock.elapsedRealtime();
            if (!started && pending.size() >= 3) { started = true; nextPlay = lastPacket; }
          }
        } catch (SocketTimeoutException ignored) { }
        long now = SystemClock.elapsedRealtime();
        if (haveStream && now - lastPacket > 1000) {
          pending.clear(); started = false; haveStream = false;
          nativeDestroy(decoder); decoder = 0;
          if (audioManager != null) audioManager.abandonAudioFocusRequest(focus);
          focused = false;
          track.pause(); track.flush(); track.play();
        } else if (started && now >= nextPlay) {
          if (now - nextPlay > 100) {
            // Never play seconds of late audio after a scheduling pause.
            pending.clear(); started = false; nextPlay = now;
          } else {
            byte[] encoded = pending.remove(nextSeq++);
            int count = nativeDecode(decoder, encoded, pcm); // null invokes Opus PLC
            if (count > 0 && focused) {
              int written = track.write(pcm, 0, count * 2, AudioTrack.WRITE_NON_BLOCKING);
              if (written > 0) {
                writtenSamples += written;
                for (int i = 0; i < written; i++) if (Math.abs((int) pcm[i]) > 100) nonzeroSamples++;
              }
            }
            nextPlay += 20;
          }
        }
      }
    } catch (Exception e) {
      if (running) Log.e(TAG, "Audio playback stopped", e);
    } finally {
      socket = null;
      if (decoder != 0) nativeDestroy(decoder);
      if (track != null) { try { track.stop(); } catch (IllegalStateException ignored) {} track.release(); }
      if (audioManager != null) audioManager.abandonAudioFocusRequest(focus);
      focused = false;
    }
  }
}
