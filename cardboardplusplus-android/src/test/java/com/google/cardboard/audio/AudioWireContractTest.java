package com.google.cardboard.audio;

import static org.junit.Assert.*;

import com.google.cardboard.core.AppConstants;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import org.junit.Test;

/**
 * Phone-side audio wire contracts, decoded the way the Bridge does
 * (audio/uplink.rs parse_mic_packet, net/telemetry.rs tags 0x14/0x15).
 */
public class AudioWireContractTest {

  @Test
  public void micPacketMatchesBridgeUplinkHeader() {
    byte[] opus = {1, 2, 3, 4, 5};
    byte[] pkt = MicStreamer.buildPacket(0x0102030405060708L, 7, opus, opus.length);
    assertEquals(24 + opus.length, pkt.length);
    assertEquals('C', pkt[0]);
    assertEquals('B', pkt[1]);
    assertEquals('U', pkt[2]);
    assertEquals('P', pkt[3]);
    ByteBuffer b = ByteBuffer.wrap(pkt).order(ByteOrder.BIG_ENDIAN);
    assertEquals(0x0102030405060708L, b.getLong(4));
    assertEquals(7, b.getInt(12));
    // Bridge rejects any packet whose stamp != seq * 960.
    assertEquals(7L * 960, b.getLong(16));
    assertEquals(1, pkt[24]);
    assertEquals(5, pkt[28]);
  }

  @Test
  public void micPacketStampUsesUnsignedSequence() {
    byte[] opus = {9};
    byte[] pkt = MicStreamer.buildPacket(1, -1, opus, 1);
    ByteBuffer b = ByteBuffer.wrap(pkt).order(ByteOrder.BIG_ENDIAN);
    assertEquals(0xFFFFFFFFL * 960, b.getLong(16));
  }

  @Test
  public void micPacketPortIsDistinctFromDownlink() {
    assertEquals(42077, AppConstants.MIC_PORT);
    assertEquals(42076, AppConstants.AUDIO_PORT);
  }

  @Test
  public void micStatusPacketMatchesTag0x14() {
    byte[] pkt = MicStreamer.buildStatusPacket(1234L, MicCoordinator.STATE_BLOCKED, true, false, true);
    assertEquals(13, pkt.length);
    assertEquals(0x14, pkt[0]);
    ByteBuffer b = ByteBuffer.wrap(pkt).order(ByteOrder.LITTLE_ENDIAN);
    assertEquals(1234L, b.getLong(1));
    assertEquals(5, pkt[9]);
    assertEquals(1, pkt[10]);
    assertEquals(0, pkt[11]);
    assertEquals(1, pkt[12]);
  }

  @Test
  public void micStateCodesMatchBridge() {
    assertEquals(0, MicCoordinator.STATE_OFF);
    assertEquals(1, MicCoordinator.STATE_REQUESTING);
    assertEquals(2, MicCoordinator.STATE_GRANTED);
    assertEquals(3, MicCoordinator.STATE_CAPTURING);
    assertEquals(4, MicCoordinator.STATE_DENIED);
    assertEquals(5, MicCoordinator.STATE_BLOCKED);
    assertEquals(6, MicCoordinator.STATE_ERROR);
  }

  @Test
  public void audioStatsPacketMatchesTag0x15() {
    byte[] pkt = AudioReceiver.buildAudioStatsPacket(99L, 3, 4, 5);
    assertEquals(21, pkt.length);
    assertEquals(0x15, pkt[0]);
    ByteBuffer b = ByteBuffer.wrap(pkt).order(ByteOrder.LITTLE_ENDIAN);
    assertEquals(99L, b.getLong(1));
    assertEquals(3, b.getInt(9));
    assertEquals(4, b.getInt(13));
    assertEquals(5, b.getInt(17));
  }

  @Test
  public void audioStatsCountersSaturateInsteadOfWrapping() {
    byte[] pkt = AudioReceiver.buildAudioStatsPacket(0, Long.MAX_VALUE, 0, 0);
    assertEquals(Integer.MAX_VALUE, ByteBuffer.wrap(pkt).order(ByteOrder.LITTLE_ENDIAN).getInt(9));
  }
}
