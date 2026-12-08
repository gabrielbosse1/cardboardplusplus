package com.google.cardboard.gamepad;

import android.content.Context;
import android.hardware.input.InputManager;
import android.os.Handler;
import android.os.HandlerThread;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.telemetry.TelemetrySender;
import java.nio.ByteBuffer;
import java.util.HashMap;
import java.util.Map;

/**
 * Collects Android gamepad input and streams it to the bridge as tag 0x16.
 *
 * <p>Called from the UI thread by {@code VrActivity} (key and motion dispatch),
 * and it owns one sender thread that pushes the current state at 8 Hz to match
 * the bridge's poll interval. Between reports the last state stands, which is
 * what the bridge's latest-value semantics expect: no report means "unchanged",
 * not "released".
 *
 * <p>Nothing here interprets the pad beyond picking schema bits and normalizing
 * ranges. Bindings, deadzones and curves live on the bridge so a phone pad and a
 * PC pad behave identically once they reach it.
 */
public final class GamepadSource {

  private static final String TAG = GamepadSource.class.getSimpleName();
  private static final DebugLog DBG = new DebugLog(TAG);

  /** 8 Hz, matching the bridge poll interval. */
  private static final long SEND_INTERVAL_MS = 125L;

  /** Where one attached pad's state lives. */
  private static final class PadState {
    int deviceId;
    int vendorId;
    int productId;
    String name = "";
    int buttons;
    final float[] axes = new float[GamepadWire.AXIS_COUNT];
    float hatX;
    float hatY;
    boolean hasHat;
    boolean connected;
    boolean bluetooth;
    boolean descriptorSent;
  }

  private final TelemetrySender sender;
  private final Map<Integer, PadState> pads = new HashMap<>();
  /** Registered so an unplugged pad is released instead of frozen at its last frame. */
  private InputManager inputManager;
  private InputManager.InputDeviceListener deviceListener;

  private HandlerThread thread;
  private Handler handler;
  private volatile boolean running;
  private ByteBuffer frameBuf;
  private ByteBuffer descriptorBuf;

  public GamepadSource(TelemetrySender sender) {
    this.sender = sender;
  }

  /**
   * Starts the device listener. Kept separate from {@link #start()} so the
   * activity, which owns the context, decides when the registration happens.
   */
  public void attach(Context context) {
    if (inputManager != null) {
      return;
    }
    inputManager = (InputManager) context.getSystemService(Context.INPUT_SERVICE);
    if (inputManager == null) {
      return;
    }
    deviceListener =
        new InputManager.InputDeviceListener() {
          @Override
          public void onInputDeviceAdded(int deviceId) {
            // Nothing to do: the pad registers itself on its first report.
          }

          @Override
          public void onInputDeviceRemoved(int deviceId) {
            onDeviceRemoved(deviceId);
          }

          @Override
          public void onInputDeviceChanged(int deviceId) {
            // A changed device may have gained or lost axes; the descriptor is
            // resent so the bridge's capability view follows the hardware.
            synchronized (pads) {
              PadState state = pads.get(deviceId);
              if (state != null) {
                state.descriptorSent = false;
              }
            }
          }
        };
    inputManager.registerInputDeviceListener(deviceListener, null);
  }

  private void detach() {
    if (inputManager != null && deviceListener != null) {
      inputManager.unregisterInputDeviceListener(deviceListener);
    }
    inputManager = null;
    deviceListener = null;
  }

  public synchronized void start() {
    if (running) {
      return;
    }
    running = true;
    thread = new HandlerThread("gamepad-tx");
    thread.start();
    handler = new Handler(thread.getLooper());
    handler.postDelayed(this::tick, SEND_INTERVAL_MS);
    DBG.i("start");
  }

  public synchronized void stop() {
    if (!running) {
      return;
    }
    running = false;
    detach();
    if (handler != null) {
      handler.removeCallbacksAndMessages(null);
      handler = null;
    }
    if (thread != null) {
      thread.quitSafely();
      thread = null;
    }
    synchronized (pads) {
      pads.clear();
    }
    DBG.i("stop");
  }

  /**
   * Handles a key event. Returns true when the event was a gamepad control and
   * has been consumed, false so the activity can pass it on.
   */
  public boolean onKeyEvent(KeyEvent event) {
    int bit = AndroidGamepadMapper.buttonForKeyCode(event.getKeyCode());
    if (bit == 0) {
      return false;
    }
    InputDevice device = event.getDevice();
    if (device == null) {
      return false;
    }
    PadState state = padFor(device);
    if (state == null) {
      return false;
    }
    boolean down = event.getAction() == KeyEvent.ACTION_DOWN;
    synchronized (state) {
      if (down) {
        state.buttons |= bit;
      } else {
        state.buttons &= ~bit;
      }
      // A trigger's digital bit is mapper state, not a wire bit: it becomes a
      // trigger value and is stripped before encoding, so the wire mask and a
      // real analog trigger cannot disagree about what the pad is doing.
      if ((bit & AndroidGamepadMapper.DIGITAL_LEFT_TRIGGER) != 0) {
        state.axes[GamepadWire.AXIS_LEFT_TRIGGER] = down ? 1f : -1f;
      }
      if ((bit & AndroidGamepadMapper.DIGITAL_RIGHT_TRIGGER) != 0) {
        state.axes[GamepadWire.AXIS_RIGHT_TRIGGER] = down ? 1f : -1f;
      }
    }
    return true;
  }

  /** Handles an analog motion event. Returns true when it belonged to a pad. */
  public boolean onMotionEvent(MotionEvent event) {
    InputDevice device = event.getDevice();
    if (device == null || !isGamepad(device)) {
      return false;
    }
    PadState state = padFor(device);
    if (state == null) {
      return false;
    }
    boolean handled = false;
    synchronized (state) {
      // Only the newest sample is sent: the bridge keeps latest value, so
      // replaying the batched history would just overwrite it in order.
      // Android has no MotionEvent axis list, so the device's motion ranges are
      // the source of truth for which axes exist and what their scale is.
      for (InputDevice.MotionRange range : device.getMotionRanges()) {
        int code = range.getAxis();
        // MotionRange has no isVirtual() (that is on KeyCharacterMap), and the
        // schema has no slot for most axes anyway, so the slot lookup below is
        // what filters: an axis the bridge cannot bind is never reported.
        float value = event.getAxisValue(code);
        if (code == MotionEvent.AXIS_HAT_X) {
          state.hatX = value;
          state.hasHat = true;
          handled = true;
        } else if (code == MotionEvent.AXIS_HAT_Y) {
          state.hatY = value;
          state.hasHat = true;
          handled = true;
        } else {
          // An axis the schema has no slot for is not an input the bridge can
          // bind, so it is reported nowhere rather than in a spare slot.
          int slot = axisIndexFor(code);
          if (slot < 0) {
            continue;
          }
          float before = state.axes[slot];
          AndroidGamepadMapper.applyAxis(
              state.axes, code, value, range.getMin(), range.getMax());
          if (state.axes[slot] != before) {
            handled = true;
          }
        }
      }
      if (state.hasHat) {
        // Hat and directional buttons are the same control; folding the hat in
        // here means the bridge sees one representation for both.
        state.buttons = AndroidGamepadMapper.foldHat(state.buttons, state.hatX, state.hatY);
      }
    }
    return handled;
  }

  /** Marks a device as gone, which the bridge renders as a disconnect notice. */
  public void onDeviceRemoved(int deviceId) {
    PadState state;
    synchronized (pads) {
      state = pads.remove(deviceId);
    }
    if (state == null) {
      return;
    }
    synchronized (state) {
      state.connected = false;
      state.buttons = 0;
      java.util.Arrays.fill(state.axes, 0f);
      // Send the released state once before the entry is dropped, so the
      // bridge and the driver see the release instead of a held button
      // expiring on the driver's 350 ms timer.
      frameBuf =
          GamepadWire.encodeFrame(
              frameBuf,
              state.deviceId,
              System.currentTimeMillis(),
              0,
              state.axes,
              0,
              0,
              state.hasHat,
              false,
              state.bluetooth);
      send(frameBuf);
    }
    DBG.i("pad detached: " + deviceId);
  }

  private static boolean isGamepad(InputDevice device) {
    int sources = device.getSources();
    return (sources & InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
        || (sources & InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK;
  }

  /** Returns the state for a device, registering it on first sight. */
  private PadState padFor(InputDevice device) {
    synchronized (pads) {
      PadState state = pads.get(device.getId());
      if (state == null) {
        state = new PadState();
        state.deviceId = device.getId();
        state.vendorId = device.getVendorId();
        state.productId = device.getProductId();
        state.name = device.getName() == null ? "" : device.getName();
        state.connected = true;
        state.axes[GamepadWire.AXIS_LEFT_TRIGGER] = -1f;
        state.axes[GamepadWire.AXIS_RIGHT_TRIGGER] = -1f;
        state.hasHat = hasHatAxes(device);
        state.bluetooth = isBluetooth(device);
        pads.put(device.getId(), state);
        DBG.i("pad attached: " + state.name);
      }
      return state;
    }
  }

  private static boolean hasHatAxes(InputDevice device) {
    return rangesContain(device, MotionEvent.AXIS_HAT_X);
  }

  private static boolean rangesContain(InputDevice device, int axis) {
    for (InputDevice.MotionRange range : device.getMotionRanges()) {
      if (range.getAxis() == axis) {
        return true;
      }
    }
    return false;
  }

  private static boolean isBluetooth(InputDevice device) {
    // Android reports the transport through the descriptor; a source check would
    // be a guess, so this is deliberately conservative and only marks the
    // wireless case it can actually see.
    String descriptor = device.getDescriptor();
    return descriptor != null && descriptor.startsWith("bluetooth");
  }

  private void tick() {
    if (!running) {
      return;
    }
    try {
      sendPending();
    } catch (RuntimeException e) {
      DBG.w("send failed: " + e);
    }
    Handler h = handler;
    if (h != null && running) {
      h.postDelayed(this::tick, SEND_INTERVAL_MS);
    }
  }

  private void sendPending() {
    long now = System.currentTimeMillis();
    synchronized (pads) {
      for (PadState state : pads.values()) {
        synchronized (state) {
          if (!state.descriptorSent) {
            descriptorBuf = GamepadWire.encodeDescriptor(
                descriptorBuf,
                state.deviceId,
                state.vendorId,
                state.productId,
                buttonCapsMask(),
                axisCapsMask(state),
                state.hasHat,
                state.connected,
                state.bluetooth,
                state.name);
            send(descriptorBuf);
            state.descriptorSent = true;
          }
          // Trigger bits are mapper state; they were already folded into the
          // axis values and must not appear as buttons on the wire.
          int mask = state.buttons & ~AndroidGamepadMapper.INTERNAL_BITS;
          int dpadX = 0;
          int dpadY = 0;
          if (state.hasHat) {
            if ((mask & AndroidGamepadMapper.BTN_DPAD_LEFT) != 0) {
              dpadX = -1;
            } else if ((mask & AndroidGamepadMapper.BTN_DPAD_RIGHT) != 0) {
              dpadX = 1;
            }
            if ((mask & AndroidGamepadMapper.BTN_DPAD_UP) != 0) {
              dpadY = -1;
            } else if ((mask & AndroidGamepadMapper.BTN_DPAD_DOWN) != 0) {
              dpadY = 1;
            }
          }
          frameBuf = GamepadWire.encodeFrame(
              frameBuf,
              state.deviceId,
              now,
              mask,
              state.axes,
              dpadX,
              dpadY,
              state.hasHat,
              state.connected,
              state.bluetooth);
          send(frameBuf);
        }
      }
    }
  }

  private void send(ByteBuffer buf) {
    int length = buf.remaining();
    byte[] bytes = new byte[length];
    buf.duplicate().get(bytes);
    sender.sendDatagram(bytes);
  }

  /** Schema slot for an Android axis code, or -1 when the schema has no slot. */
  private static int axisIndexFor(int code) {
    switch (code) {
      case MotionEvent.AXIS_X:
        return GamepadWire.AXIS_LEFT_X;
      case MotionEvent.AXIS_Y:
        return GamepadWire.AXIS_LEFT_Y;
      case MotionEvent.AXIS_Z:
        return GamepadWire.AXIS_RIGHT_X;
      case MotionEvent.AXIS_RZ:
        return GamepadWire.AXIS_RIGHT_Y;
      case MotionEvent.AXIS_LTRIGGER:
      case MotionEvent.AXIS_BRAKE:
        return GamepadWire.AXIS_LEFT_TRIGGER;
      case MotionEvent.AXIS_RTRIGGER:
      case MotionEvent.AXIS_GAS:
        return GamepadWire.AXIS_RIGHT_TRIGGER;
      default:
        return -1;
    }
  }

  private static int buttonCapsMask() {
    // The schema's button range is fixed, so the mask describes what the wire
    // can express rather than probing every key code on every device.
    return 0x003F_FFFF;
  }

  private static int axisCapsMask(PadState state) {
    int mask = AndroidGamepadMapper.AXIS_BIT_LEFT_X
        | AndroidGamepadMapper.AXIS_BIT_LEFT_Y
        | AndroidGamepadMapper.AXIS_BIT_RIGHT_X
        | AndroidGamepadMapper.AXIS_BIT_RIGHT_Y
        | AndroidGamepadMapper.AXIS_BIT_LEFT_TRIGGER
        | AndroidGamepadMapper.AXIS_BIT_RIGHT_TRIGGER;
    if (state.hasHat) {
      mask |= AndroidGamepadMapper.AXIS_BIT_HAT;
    }
    return mask;
  }
}
