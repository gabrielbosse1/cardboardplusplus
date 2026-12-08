package com.google.cardboard.gamepad;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.view.KeyEvent;
import android.view.MotionEvent;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import java.nio.ByteBuffer;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * Checks the phone side of the tag 0x16 contract.
 *
 * <p>These run as instrumented tests because they touch {@code KeyEvent} and
 * {@code MotionEvent} constants, but nothing here needs a real pad: the mapper is
 * pure, and the encoder is checked byte for byte against the offsets the bridge
 * decoder reads.
 */
@RunWith(AndroidJUnit4.class)
public class GamepadWireTest {

  @Test
  public void frameHeaderMatchesTheBridgeDecoder() {
    ByteBuffer buf =
        GamepadWire.encodeFrame(
            null, 7, 123456789L, 0x5, new float[GamepadWire.AXIS_COUNT], 0, 0, false, true, false);
    byte[] bytes = new byte[buf.remaining()];
    buf.duplicate().get(bytes);

    assertEquals(GamepadWire.FRAME_BYTES, bytes.length);
    assertEquals(0x16, bytes[0]);
    assertEquals(1, bytes[1]);
    assertEquals(GamepadWire.FRAME_BYTES, (int) readU16(bytes, 2));
    assertEquals(7, (int) readU32(bytes, 4));
    assertEquals(123456789L, readU64(bytes, 8));
    assertEquals(0x5, (int) readU32(bytes, 16));
    // Connected flag only; frame is not a hat frame, so bit 2 stays clear.
    assertEquals(GamepadWire.FLAG_CONNECTED, bytes[62] & 0xFF);
    assertEquals(0, bytes[63]);
  }

  @Test
  public void axesSurviveTheRoundTripAtTheDocumentedOffsets() {
    float[] axes = new float[GamepadWire.AXIS_COUNT];
    for (int i = 0; i < axes.length; i++) {
      axes[i] = 0.1f * (i + 1);
    }
    ByteBuffer buf =
        GamepadWire.encodeFrame(null, 1, 0L, 0, axes, 0, 0, false, true, false);
    byte[] bytes = new byte[buf.remaining()];
    buf.duplicate().get(bytes);
    for (int i = 0; i < axes.length; i++) {
      assertEquals(axes[i], readF32(bytes, 20 + 4 * i), 1e-6f);
    }
  }

  @Test
  public void aNonFiniteAxisIsNeutralisedInsteadOfDroppingTheFrame() {
    // The bridge rejects a frame with an infinite axis, which would stall the
    // whole pad on one bad device report.
    float[] axes = new float[GamepadWire.AXIS_COUNT];
    axes[GamepadWire.AXIS_RIGHT_Y] = Float.NaN;
    axes[GamepadWire.AXIS_LEFT_Y] = Float.POSITIVE_INFINITY;
    ByteBuffer buf = GamepadWire.encodeFrame(null, 1, 0L, 0, axes, 0, 0, false, true, false);
    byte[] bytes = new byte[buf.remaining()];
    buf.duplicate().get(bytes);
    assertEquals(0f, readF32(bytes, 20 + 4 * GamepadWire.AXIS_RIGHT_Y), 0f);
    assertEquals(0f, readF32(bytes, 20 + 4 * GamepadWire.AXIS_LEFT_Y), 0f);
    assertEquals(GamepadWire.FRAME_BYTES, bytes.length);
  }

  @Test
  public void descriptorCarriesIdentityAndCaps() {
    ByteBuffer buf =
        GamepadWire.encodeDescriptor(
            null, 3, 0x045E, 0x02FD, 0x1, 0x3, true, true, true, "Xbox Wireless Controller");
    byte[] bytes = new byte[buf.remaining()];
    buf.duplicate().get(bytes);
    assertEquals(GamepadWire.DESCRIPTOR_BYTES, bytes.length);
    assertEquals(0x16, bytes[0]);
    assertEquals(GamepadWire.VERSION_DESCRIPTOR, bytes[1]);
    assertEquals(0x045E, (int) readU16(bytes, 8));
    assertEquals(0x02FD, (int) readU16(bytes, 10));
    assertEquals(0x1, (int) readU32(bytes, 12));
    assertEquals(0x3, (int) readU32(bytes, 16));
    assertEquals(
        GamepadWire.FLAG_CONNECTED | GamepadWire.FLAG_BLUETOOTH | GamepadWire.FLAG_HAT,
        bytes[20] & 0xFF);
    String name = new String(bytes, 24, 24, java.nio.charset.StandardCharsets.UTF_8);
    assertTrue(name.startsWith("Xbox Wireless Controller"));
  }

  @Test
  public void aLongDescriptorNameIsTruncatedNotOverflowed() {
    StringBuilder name = new StringBuilder();
    for (int i = 0; i < 200; i++) {
      name.append('a');
    }
    ByteBuffer buf =
        GamepadWire.encodeDescriptor(null, 1, 0, 0, 0, 0, false, true, false, name.toString());
    assertEquals(GamepadWire.DESCRIPTOR_BYTES, buf.remaining());
  }

  @Test
  public void everyFaceButtonMapsToADistinctBit() {
    int a = AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_BUTTON_A);
    int b = AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_BUTTON_B);
    int x = AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_BUTTON_X);
    int y = AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_BUTTON_Y);
    assertTrue(a != 0 && b != 0 && x != 0 && y != 0);
    assertEquals(4, Integer.bitCount(a | b | x | y));
  }

  @Test
  public void nonGamepadKeysAreNotClaimed() {
    // The activity relies on this to let volume and the system back gesture
    // through; claiming them would swallow them.
    assertEquals(0, AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_VOLUME_UP));
    assertEquals(0, AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_HOME));
    assertFalse(AndroidGamepadMapper.isGamepadKey(KeyEvent.KEYCODE_VOLUME_DOWN));
    assertTrue(AndroidGamepadMapper.isGamepadKey(KeyEvent.KEYCODE_BUTTON_START));
  }

  @Test
  public void triggersReportSignedValuesSoRestAndPullAgree() {
    assertEquals(-1f, AndroidGamepadMapper.triggerToSigned(0f), 1e-6f);
    assertEquals(1f, AndroidGamepadMapper.triggerToSigned(1f), 1e-6f);
    assertEquals(0f, AndroidGamepadMapper.triggerToSigned(0.5f), 1e-6f);
    // A device that already rests at -1 passes through untouched, and the
    // closest point to rest that still counts as pressed stays negative so
    // "at rest" and "just pulled" never read the same.
    assertEquals(-1f, AndroidGamepadMapper.triggerToSigned(-1f), 1e-6f);
    assertEquals(-0.5f, AndroidGamepadMapper.triggerToSigned(-0.5f), 1e-6f);
  }

  @Test
  public void sticksNormalizeFromADeviceRangeAndFlipY() {
    float[] axes = new float[GamepadWire.AXIS_COUNT];
    // A pad reporting 0..255 on both sticks, pushed fully up and right.
    AndroidGamepadMapper.applyAxis(axes, MotionEvent.AXIS_X, 255f, 0f, 255f);
    AndroidGamepadMapper.applyAxis(axes, MotionEvent.AXIS_Y, 0f, 0f, 255f);
    assertEquals(1f, axes[GamepadWire.AXIS_LEFT_X], 1e-5f);
    assertEquals(1f, axes[GamepadWire.AXIS_LEFT_Y], 1e-5f);
    AndroidGamepadMapper.applyAxis(axes, MotionEvent.AXIS_Y, 255f, 0f, 255f);
    assertEquals(-1f, axes[GamepadWire.AXIS_LEFT_Y], 1e-5f);
  }

  @Test
  public void degenerateAxisRangeReadsAsCentre() {
    assertEquals(0f, AndroidGamepadMapper.normalize(5f, 5f, 5f), 0f);
    assertEquals(0f, AndroidGamepadMapper.normalize(5f, 0f, 0.0000001f), 1e-6f);
  }

  @Test
  public void hatFoldsIntoDirectionalBitsAndClearsThemFirst() {
    int stale = AndroidGamepadMapper.BTN_DPAD_UP | AndroidGamepadMapper.BTN_A;
    int folded = AndroidGamepadMapper.foldHat(stale, 1f, 0f);
    assertEquals(AndroidGamepadMapper.BTN_A | AndroidGamepadMapper.BTN_DPAD_RIGHT, folded);
    // Diagonal input sets both bits.
    // hatY is inverted: up is -1, matching the stick's flipped Y.
    int diagonal = AndroidGamepadMapper.foldHat(0, -1f, -1f);
    assertEquals(
        AndroidGamepadMapper.BTN_DPAD_LEFT | AndroidGamepadMapper.BTN_DPAD_UP, diagonal);
    // Centred hat clears every directional bit and leaves the rest alone:
    // BTN_A is not a directional bit, so it survives the fold.
    assertEquals(AndroidGamepadMapper.BTN_A, AndroidGamepadMapper.foldHat(stale, 0f, 0f));
  }

  @Test
  public void triggerKeyCodesUseInternalBitsOnlyAndNeverCollideWithButtons() {
    int l2 = AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_BUTTON_L2);
    int r2 = AndroidGamepadMapper.buttonForKeyCode(KeyEvent.KEYCODE_BUTTON_R2);
    assertEquals(AndroidGamepadMapper.DIGITAL_LEFT_TRIGGER, l2);
    assertEquals(AndroidGamepadMapper.DIGITAL_RIGHT_TRIGGER, r2);
    // 22 schema bits live below bit 22, so the internal bits must sit above it.
    int allButtons = 0x003F_FFFF;
    assertEquals(0, l2 & allButtons);
    assertEquals(0, r2 & allButtons);
  }

  @Test
  public void theEncoderNeverWritesMoreThanTheBuffer() {
    ByteBuffer small = ByteBuffer.allocate(GamepadWire.FRAME_BYTES);
    ByteBuffer reused =
        GamepadWire.encodeFrame(small, 1, 1L, 0, new float[GamepadWire.AXIS_COUNT], 0, 0, false, true, false);
    assertNotNull(reused);
    assertEquals(GamepadWire.FRAME_BYTES, reused.remaining());
  }

  private static int readU16(byte[] p, int at) {
    return (p[at] & 0xFF) | ((p[at + 1] & 0xFF) << 8);
  }

  private static long readU32(byte[] p, int at) {
    return (p[at] & 0xFFL)
        | ((p[at + 1] & 0xFFL) << 8)
        | ((p[at + 2] & 0xFFL) << 16)
        | ((p[at + 3] & 0xFFL) << 24);
  }

  private static long readU64(byte[] p, int at) {
    return readU32(p, at) | (readU32(p, at + 4) << 32);
  }

  private static float readF32(byte[] p, int at) {
    return Float.intBitsToFloat((int) readU32(p, at));
  }
}
