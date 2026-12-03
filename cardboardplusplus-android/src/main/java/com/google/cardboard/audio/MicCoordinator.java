package com.google.cardboard.audio;

import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import com.google.cardboard.telemetry.TelemetrySender;

/**
 * Coordinates the opt-in phone microphone between the Bridge's desired state
 * (CBMC control datagrams), Android's runtime permission, the activity
 * lifecycle, and the {@link MicStreamer}. All state lives on the main thread.
 *
 * <p>Rules:
 *
 * <ul>
 *   <li>Nothing happens until the Bridge asks for the microphone: the app
 *       never requests RECORD_AUDIO at startup.
 *   <li>The permission dialog is only shown while the activity is resumed,
 *       and at most once per enable episode (Bridge off -> on), so repeated
 *       control re-assertions cannot loop the dialog.
 *   <li>Denial, permanent denial ("Don't ask again"), revocation, and capture
 *       failures are reported to the Bridge (telemetry tag 0x14) and never
 *       touch video or PC-audio playback.
 *   <li>Capture stops in the background (Android blocks background mic
 *       access without a foreground service) and resumes on return.
 * </ul>
 */
public final class MicCoordinator implements MicStreamer.Listener {
  private static final String TAG = "MicCoordinator";
  // MIC_STATE_* codes, mirrored by the Bridge in net/telemetry.rs.
  public static final int STATE_OFF = 0;
  public static final int STATE_REQUESTING = 1;
  public static final int STATE_GRANTED = 2;
  public static final int STATE_CAPTURING = 3;
  public static final int STATE_DENIED = 4;
  public static final int STATE_BLOCKED = 5;
  public static final int STATE_ERROR = 6;
  // Capture failures retry with backoff while the user still wants the mic.
  private static final long RETRY_MS = 3000;
  private static final long STATUS_REPEAT_MS = 2000;

  /** Permission access the coordinator needs from the activity. */
  public interface PermissionHost {
    boolean isMicGranted();

    void requestMic();

    boolean shouldShowMicRationale();

    void showMicNotice(int state);
  }

  private final Handler main = new Handler(Looper.getMainLooper());
  private final PermissionHost host;
  private final TelemetrySender telemetry;
  private final MicStreamer streamer;
  private boolean desired;
  private boolean resumed;
  private boolean askedThisEpisode;
  private boolean dialogOpen;
  private int state = STATE_OFF;
  private boolean aec, ns, agc;
  private final Runnable statusRepeat = this::repeatStatus;
  private final Runnable retry = this::evaluate;

  public MicCoordinator(PermissionHost host, TelemetrySender telemetry, MicStreamer.Factory factory) {
    this.host = host;
    this.telemetry = telemetry;
    this.streamer = factory.create(this);
    main.postDelayed(statusRepeat, STATUS_REPEAT_MS);
  }

  public int getState() {
    return state;
  }

  /** Bridge control (any thread). */
  public void onBridgeDesired(boolean enabled) {
    main.post(() -> {
      if (enabled == desired) {
        // Re-assertion (hello/reconnect): just refresh the bridge's view.
        sendStatus();
        return;
      }
      desired = enabled;
      if (!enabled) askedThisEpisode = false;
      evaluate();
    });
  }

  public void onResume() {
    resumed = true;
    evaluate();
  }

  public void onPause() {
    resumed = false;
    stopCapture();
    if (desired && state == STATE_CAPTURING) setState(STATE_GRANTED);
  }

  public void shutdown() {
    main.removeCallbacks(statusRepeat);
    main.removeCallbacks(retry);
    streamer.stop();
  }

  /** Result of the RECORD_AUDIO request (main thread, from VrActivity). */
  public void onPermissionResult(boolean granted) {
    dialogOpen = false;
    if (granted) {
      evaluate();
      return;
    }
    // After a denial, a false rationale means "Don't ask again": only the
    // Android settings screen can grant it now.
    int denied = host.shouldShowMicRationale() ? STATE_DENIED : STATE_BLOCKED;
    setState(denied);
    host.showMicNotice(denied);
  }

  private void evaluate() {
    main.removeCallbacks(retry);
    if (!desired) {
      stopCapture();
      setState(STATE_OFF);
      return;
    }
    if (!host.isMicGranted()) {
      // Covers "never asked", "denied", and "revoked in Settings".
      stopCapture();
      if (!resumed || dialogOpen) return;
      if (askedThisEpisode) {
        if (state != STATE_DENIED && state != STATE_BLOCKED) {
          setState(host.shouldShowMicRationale() ? STATE_DENIED : STATE_BLOCKED);
        }
        return;
      }
      askedThisEpisode = true;
      dialogOpen = true;
      setState(STATE_REQUESTING);
      host.requestMic();
      return;
    }
    if (!resumed) {
      setState(STATE_GRANTED);
      return;
    }
    if (!streamer.isRunning()) {
      setState(STATE_GRANTED);
      streamer.start();
    }
  }

  private void stopCapture() {
    if (streamer.isRunning()) streamer.stop();
  }

  private void setState(int next) {
    if (next == state) return;
    state = next;
    sendStatus();
  }

  private void sendStatus() {
    if (telemetry == null) return;
    byte[] pkt = MicStreamer.buildStatusPacket(
        SystemClock.elapsedRealtime(), state, aec && state == STATE_CAPTURING,
        ns && state == STATE_CAPTURING, agc && state == STATE_CAPTURING);
    telemetry.sendDatagram(pkt);
  }

  // Periodic re-send so a Bridge that restarted (or missed a datagram)
  // converges; the Bridge raises alerts only on transitions.
  private void repeatStatus() {
    if (desired || state != STATE_OFF) sendStatus();
    main.postDelayed(statusRepeat, STATUS_REPEAT_MS);
  }

  @Override
  public void onCaptureStarted(boolean aec, boolean ns, boolean agc) {
    main.post(() -> {
      this.aec = aec;
      this.ns = ns;
      this.agc = agc;
      if (desired && resumed) {
        state = STATE_GRANTED;
        setState(STATE_CAPTURING);
      }
    });
  }

  @Override
  public void onCaptureFailed(String reason) {
    main.post(() -> {
      Log.w(TAG, "capture failed: " + reason);
      if (!desired) return;
      if (!host.isMicGranted()) {
        evaluate();
        return;
      }
      setState(STATE_ERROR);
      host.showMicNotice(STATE_ERROR);
      main.postDelayed(retry, RETRY_MS);
    });
  }

  @Override
  public void onCaptureStopped() {
    main.post(() -> {
      if (desired && state == STATE_CAPTURING) setState(STATE_GRANTED);
    });
  }
}
