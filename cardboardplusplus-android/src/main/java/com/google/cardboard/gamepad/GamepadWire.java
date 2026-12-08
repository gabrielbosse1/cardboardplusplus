package com.google.cardboard.gamepad;

import com.google.cardboard.core.AppConstants;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;

/**
 * Phone to bridge gamepad frames (telemetry tag 0x16 on UDP 42071).
 *
 * <p>The layout is the contract with {@code bridge/.../gamepad/android_wire.rs}
 * and is the only place either side may describe it. Two message types share the
 * tag:
 *
 * <pre>
 * frame (version 1, 64 bytes)
 *   0  1  tag = 0x16
 *   1  1  version = 1
 *   2  2  byte length (LE)
 *   4  4  device id (LE)
 *   8  8  phone clock, milliseconds (LE)
 *  16  4  button mask (LE)
 *  20 40  10 x f32 axes (LE), schema order, Y up, triggers -1 pull side
 *  60  1  D-pad X (-1/0/1)
 *  61  1  D-pad Y (-1/0/1)
 *  62  1  flags: bit0 connected, bit1 bluetooth, bit2 has hat
 *  63  1  reserved zero
 *
 * descriptor (version 2, 96 bytes)
 *   0  1  tag, 1 = version, 2..4 = length
 *   4  4  device id
 *   8  2  vendor id (LE)
 *  10  2  product id (LE)
 *  12  4  button capability mask (LE)
 *  16  4  axis capability mask (LE)
 *  20  1  flags (connected, bluetooth, hat)
 *  24 72  UTF-8 name, NUL padded
 * </pre>
 *
 * <p>Axis indices mirror the bridge's {@code PadAxis}: 0 left X, 1 left Y, 2
 * right X, 3 right Y, 4 left trigger, 5 right trigger, 6..9 extra axes. Trigger
 * axes are signed so devices that rest at -1 and devices that rest at +1 both
 * describe a pull without a per-device convention.
 */
public final class GamepadWire {

  public static final byte TAG = AppConstants.TELEMETRY_TAG_GAMEPAD;
  public static final int VERSION_FRAME = 1;
  public static final int VERSION_DESCRIPTOR = 2;
  public static final int FRAME_BYTES = 64;
  public static final int DESCRIPTOR_BYTES = 96;

  public static final int AXIS_LEFT_X = 0;
  public static final int AXIS_LEFT_Y = 1;
  public static final int AXIS_RIGHT_X = 2;
  public static final int AXIS_RIGHT_Y = 3;
  public static final int AXIS_LEFT_TRIGGER = 4;
  public static final int AXIS_RIGHT_TRIGGER = 5;
  public static final int AXIS_COUNT = 10;

  public static final int FLAG_CONNECTED = 0x01;
  public static final int FLAG_BLUETOOTH = 0x02;
  public static final int FLAG_HAT = 0x04;

  private GamepadWire() {}

  /** Encodes one state frame. The caller reuses the returned buffer if it wants. */
  public static ByteBuffer encodeFrame(
      ByteBuffer reuse,
      int deviceId,
      long timestampMs,
      int buttons,
      float[] axes,
      int dpadX,
      int dpadY,
      boolean hasHat,
      boolean connected,
      boolean bluetooth) {
    ByteBuffer buf = ensure(reuse, FRAME_BYTES);
    buf.clear();
    buf.put(TAG);
    buf.put((byte) VERSION_FRAME);
    buf.putShort((short) FRAME_BYTES);
    buf.putInt(deviceId);
    buf.putLong(timestampMs);
    buf.putInt(buttons);
    for (int i = 0; i < AXIS_COUNT; i++) {
      float value = axes != null && i < axes.length ? axes[i] : 0f;
      // A non-finite axis would make the bridge drop the whole frame; sending a
      // neutral value keeps the rest of the state usable.
      if (Float.isNaN(value) || Float.isInfinite(value)) {
        value = 0f;
      }
      buf.putFloat(value);
    }
    buf.put((byte) dpadX);
    buf.put((byte) dpadY);
    int flags = 0;
    if (connected) {
      flags |= FLAG_CONNECTED;
    }
    if (bluetooth) {
      flags |= FLAG_BLUETOOTH;
    }
    if (hasHat) {
      flags |= FLAG_HAT;
    }
    buf.put((byte) flags);
    buf.put((byte) 0);
    buf.flip();
    return buf;
  }

  /** Encodes a device descriptor, sent once per connect so the bridge has identity. */
  public static ByteBuffer encodeDescriptor(
      ByteBuffer reuse,
      int deviceId,
      int vendorId,
      int productId,
      int buttonCaps,
      int axisCaps,
      boolean hasHat,
      boolean connected,
      boolean bluetooth,
      String name) {
    ByteBuffer buf = ensure(reuse, DESCRIPTOR_BYTES);
    buf.clear();
    buf.put(TAG);
    buf.put((byte) VERSION_DESCRIPTOR);
    buf.putShort((short) DESCRIPTOR_BYTES);
    buf.putInt(deviceId);
    buf.putShort((short) vendorId);
    buf.putShort((short) productId);
    buf.putInt(buttonCaps);
    buf.putInt(axisCaps);
    int flags = 0;
    if (connected) {
      flags |= FLAG_CONNECTED;
    }
    if (bluetooth) {
      flags |= FLAG_BLUETOOTH;
    }
    if (hasHat) {
      flags |= FLAG_HAT;
    }
    buf.put((byte) flags);
    for (int i = 0; i < 3; i++) {
      buf.put((byte) 0);
    }
    byte[] encoded = name == null ? new byte[0] : name.getBytes(java.nio.charset.StandardCharsets.UTF_8);
    int room = DESCRIPTOR_BYTES - 24;
    int length = Math.min(encoded.length, room - 1);
    buf.put(encoded, 0, length);
    for (int i = length; i < room; i++) {
      buf.put((byte) 0);
    }
    buf.flip();
    return buf;
  }

  private static ByteBuffer ensure(ByteBuffer reuse, int size) {
    if (reuse != null && reuse.capacity() >= size) {
      return reuse;
    }
    return ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN);
  }
}
