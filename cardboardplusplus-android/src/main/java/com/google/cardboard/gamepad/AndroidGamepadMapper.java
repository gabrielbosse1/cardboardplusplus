package com.google.cardboard.gamepad;

/**
 * Translates Android {@code KeyEvent} / {@code MotionEvent} gamepad reports into
 * the wire schema.
 *
 * <p>Android already normalizes most of this, so the mapper is small on purpose:
 * it does not interpret the pad, it only picks the schema bit and axis for each
 * Android code and folds the two D-pad representations together. Anything
 * cleverer belongs on the bridge, where both PC and phone pads go through the
 * same binding table.
 *
 * <p>Axis convention: the schema is Y-up and triggers are signed, so Android's
 * trigger range 0..1 maps to -1..1 (rest -1, fully pulled +1). Deadzone and
 * curves stay on the bridge so a curve set on the PC applies to a phone pad.
 */
public final class AndroidGamepadMapper {

  // Schema button bits. These mirror `PadButton` on the bridge and are the
  // documented order in GAMEPAD_INPUT.md; the bit index is the contract.
  public static final int BTN_A = 1 << 0;
  public static final int BTN_B = 1 << 1;
  public static final int BTN_X = 1 << 2;
  public static final int BTN_Y = 1 << 3;
  public static final int BTN_LEFT_SHOULDER = 1 << 4;
  public static final int BTN_RIGHT_SHOULDER = 1 << 5;
  public static final int BTN_LEFT_THUMB = 1 << 6;
  public static final int BTN_RIGHT_THUMB = 1 << 7;
  public static final int BTN_BACK = 1 << 8;
  public static final int BTN_START = 1 << 9;
  public static final int BTN_GUIDE = 1 << 10;
  public static final int BTN_DPAD_UP = 1 << 11;
  public static final int BTN_DPAD_DOWN = 1 << 12;
  public static final int BTN_DPAD_LEFT = 1 << 13;
  public static final int BTN_DPAD_RIGHT = 1 << 14;
  public static final int BTN_LEFT_PADDLE = 1 << 15;
  public static final int BTN_RIGHT_PADDLE = 1 << 16;
  public static final int BTN_TOUCHPAD = 1 << 17;
  public static final int BTN_MISC_0 = 1 << 18;
  public static final int BTN_MISC_1 = 1 << 19;
  public static final int BTN_MISC_2 = 1 << 20;
  public static final int BTN_MISC_3 = 1 << 21;

  /**
   * L2 / R2 reported as digital buttons. These are not wire bits: they sit above
   * the button range so {@link GamepadSource} can recognise them, turn them into
   * a full trigger pull and strip them before the mask is encoded. A trigger has
   * no bit in the schema, and inventing one would give the D-pad a second owner.
   */
  public static final int DIGITAL_LEFT_TRIGGER = 1 << 24;
  public static final int DIGITAL_RIGHT_TRIGGER = 1 << 25;

  /** Axis bit positions, mirroring the schema. */
  public static final int AXIS_BIT_LEFT_X = 1 << 0;
  public static final int AXIS_BIT_LEFT_Y = 1 << 1;
  public static final int AXIS_BIT_RIGHT_X = 1 << 2;
  public static final int AXIS_BIT_RIGHT_Y = 1 << 3;
  public static final int AXIS_BIT_LEFT_TRIGGER = 1 << 4;
  public static final int AXIS_BIT_RIGHT_TRIGGER = 1 << 5;
  public static final int AXIS_BIT_HAT = 1 << 6;

  /** Bits that are mapper state only: they never appear on the wire. */
  public static final int INTERNAL_BITS = DIGITAL_LEFT_TRIGGER | DIGITAL_RIGHT_TRIGGER;

  private AndroidGamepadMapper() {}

  /**
   * Maps an Android key code to a schema button bit, or 0 when the key is not a
   * gamepad control (so the activity can pass it on to the rest of the app).
   */
  public static int buttonForKeyCode(int keyCode) {
    switch (keyCode) {
      case android.view.KeyEvent.KEYCODE_BUTTON_A:
        return BTN_A;
      case android.view.KeyEvent.KEYCODE_BUTTON_B:
        return BTN_B;
      case android.view.KeyEvent.KEYCODE_BUTTON_X:
        return BTN_X;
      case android.view.KeyEvent.KEYCODE_BUTTON_Y:
        return BTN_Y;
      case android.view.KeyEvent.KEYCODE_BUTTON_L1:
        return BTN_LEFT_SHOULDER;
      case android.view.KeyEvent.KEYCODE_BUTTON_R1:
        return BTN_RIGHT_SHOULDER;
      case android.view.KeyEvent.KEYCODE_BUTTON_THUMBL:
        return BTN_LEFT_THUMB;
      case android.view.KeyEvent.KEYCODE_BUTTON_THUMBR:
        return BTN_RIGHT_THUMB;
      case android.view.KeyEvent.KEYCODE_BUTTON_SELECT:
      case android.view.KeyEvent.KEYCODE_BACK:
        return BTN_BACK;
      case android.view.KeyEvent.KEYCODE_BUTTON_START:
        return BTN_START;
      case android.view.KeyEvent.KEYCODE_BUTTON_MODE:
        return BTN_GUIDE;
      case android.view.KeyEvent.KEYCODE_DPAD_UP:
        return BTN_DPAD_UP;
      case android.view.KeyEvent.KEYCODE_DPAD_DOWN:
        return BTN_DPAD_DOWN;
      case android.view.KeyEvent.KEYCODE_DPAD_LEFT:
        return BTN_DPAD_LEFT;
      case android.view.KeyEvent.KEYCODE_DPAD_RIGHT:
        return BTN_DPAD_RIGHT;
      case android.view.KeyEvent.KEYCODE_BUTTON_L2:
        return DIGITAL_LEFT_TRIGGER;
      case android.view.KeyEvent.KEYCODE_BUTTON_R2:
        return DIGITAL_RIGHT_TRIGGER;
      default:
        return 0;
    }
  }

  /** True when a key event carries a gamepad control (see {@link #buttonForKeyCode}). */
  public static boolean isGamepadKey(int keyCode) {
    return buttonForKeyCode(keyCode) != 0;
  }

  /**
   * Applies one analog axis report. Android reports axes in {@code AXIS_*} codes
   * with pad-specific ranges, so the caller passes the source range and this
   * normalizes to -1..1.
   */
  public static void applyAxis(
      float[] axes, int axisCode, float value, float min, float max) {
    float normalized = normalize(value, min, max);
    switch (axisCode) {
      case android.view.MotionEvent.AXIS_X:
        axes[GamepadWire.AXIS_LEFT_X] = normalized;
        break;
      case android.view.MotionEvent.AXIS_Y:
        // Android's Y is down-positive; the schema is up-positive.
        axes[GamepadWire.AXIS_LEFT_Y] = -normalized;
        break;
      case android.view.MotionEvent.AXIS_Z:
        axes[GamepadWire.AXIS_RIGHT_X] = normalized;
        break;
      case android.view.MotionEvent.AXIS_RZ:
        axes[GamepadWire.AXIS_RIGHT_Y] = -normalized;
        break;
      case android.view.MotionEvent.AXIS_LTRIGGER:
        axes[GamepadWire.AXIS_LEFT_TRIGGER] = triggerToSigned(normalized);
        break;
      case android.view.MotionEvent.AXIS_RTRIGGER:
        axes[GamepadWire.AXIS_RIGHT_TRIGGER] = triggerToSigned(normalized);
        break;
      case android.view.MotionEvent.AXIS_BRAKE:
        axes[GamepadWire.AXIS_LEFT_TRIGGER] = triggerToSigned(normalized);
        break;
      case android.view.MotionEvent.AXIS_GAS:
        axes[GamepadWire.AXIS_RIGHT_TRIGGER] = triggerToSigned(normalized);
        break;
      default:
        break;
    }
  }

  /** Folds a hat report into the four directional bits, which is unambiguous. */
  public static int foldHat(int buttons, float hatX, float hatY) {
    int cleared =
        buttons & ~(BTN_DPAD_UP | BTN_DPAD_DOWN | BTN_DPAD_LEFT | BTN_DPAD_RIGHT);
    if (hatY < -0.5f) {
      cleared |= BTN_DPAD_UP;
    } else if (hatY > 0.5f) {
      cleared |= BTN_DPAD_DOWN;
    }
    if (hatX < -0.5f) {
      cleared |= BTN_DPAD_LEFT;
    } else if (hatX > 0.5f) {
      cleared |= BTN_DPAD_RIGHT;
    }
    return cleared;
  }

  /** Clamps to the source range and rescales to -1..1. A degenerate range reads as centre. */
  public static float normalize(float value, float min, float max) {
    float lo = Math.min(min, max);
    float hi = Math.max(min, max);
    if (!(hi - lo > 1e-6f)) {
      return 0f;
    }
    float clamped = Math.max(lo, Math.min(hi, value));
    return 2f * (clamped - lo) / (hi - lo) - 1f;
  }

  /** 0..1 pull (or -1..1 already) to the schema's -1 rest, +1 full pull. */
  public static float triggerToSigned(float normalized) {
    // Accept both conventions: a device resting at -1 stays, a device resting at
    // 0 (the common Android case) is mapped from 0..1 to -1..1.
    if (normalized < -0.05f) {
      return normalized;
    }
    float pull = Math.max(0f, Math.min(1f, normalized));
    return 2f * pull - 1f;
  }
}
