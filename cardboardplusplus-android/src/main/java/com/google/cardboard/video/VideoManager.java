package com.google.cardboard.video;

import android.graphics.SurfaceTexture;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;
import com.google.cardboard.NativeBridge;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.settings.AppSettings;
import com.google.cardboard.telemetry.TelemetrySender;
import java.net.InetAddress;

/**
 * Coordinates the UDP H.264 receiver, MediaCodec VideoDecoder, OES SurfaceTexture
 * lifecycle across EGL contexts, stall watchdog, and net-stats reporting.
 */
public class VideoManager {

    private static final String TAG = VideoManager.class.getSimpleName();
    private static final DebugLog DBG = new DebugLog(TAG);

    private final NativeBridge bridge;
    private final AppSettings appSettings;

    private volatile VideoDecoder decoder;
    private SurfaceTexture videoSurfaceTexture;
    private Surface videoSurface;
    // GL-thread scratch for the per-frame OES transform read; updateTexture
    // runs only on the GL thread, which also writes the decoder matrix.
    private final float[] videoTransformMatrix = new float[16];
    private volatile int activeVideoTextureId = 0;
    private volatile boolean surfaceCreated = false;
    private volatile boolean receiverStarted = false;
    private volatile int videoPort = AppConstants.VIDEO_PORT;

    private Runnable reconnectAction;
    private Runnable reconfigureAction;
    private VideoWatchdog watchdog;
    private NetStatsReporter netStats;
    private TelemetrySender telemetrySender;
    private volatile PeerAddressResolver peerResolver;
    private long lastSenderProbeMs = 0L;

    public VideoManager(NativeBridge bridge, AppSettings appSettings) {
        this.bridge = bridge;
        this.appSettings = appSettings;
    }

    public void setTelemetrySender(TelemetrySender telemetrySender) {
        this.telemetrySender = telemetrySender;
    }

    public void setPeerAddressResolver(PeerAddressResolver resolver) {
        this.peerResolver = resolver;
        if (netStats != null) {
            netStats.setPeerAddressResolver(resolver);
        }
    }

    public void setVideoPort(int port) {
        if (port > 0 && port <= 65535) {
            this.videoPort = port;
        }
    }

    public int[] queryDecoderCap() {
        return DecoderCapabilityReporter.queryDecoderCapability();
    }

    public void setReconnectAction(Runnable reconnectAction) {
        this.reconnectAction = reconnectAction;
    }

    public void setReconfigureAction(Runnable reconfigureAction) {
        this.reconfigureAction = reconfigureAction;
    }

    public void reconfigureDecoder() {
        VideoDecoder d = decoder;
        if (d != null) {
            d.resetDecoder();
        }
    }

    /**
     * Allocates a fresh external OES texture on the active EGLContext and binds
     * or retargets the MediaCodec output surface. Must run on the GL thread.
     */
    public synchronized void onSurfaceCreated() {
        int texId = bridge.createVideoTexture();
        if (texId <= 0) {
            Log.e(TAG, "createVideoTexture returned invalid texture id=" + texId);
            surfaceCreated = false;
            return;
        }

        Surface oldSurface = videoSurface;
        SurfaceTexture oldSurfaceTexture = videoSurfaceTexture;

        SurfaceTexture newSt = new SurfaceTexture(texId);
        newSt.setDefaultBufferSize(
                AppConstants.DEFAULT_VIDEO_WIDTH, AppConstants.DEFAULT_VIDEO_HEIGHT);
        Surface newSurf = new Surface(newSt);

        videoSurfaceTexture = newSt;
        videoSurface = newSurf;
        activeVideoTextureId = texId;
        bridge.markVideoFrameReady(false);

        if (decoder != null) {
            decoder.attachSurface(newSurf, newSt);
        } else {
            VideoDecoder created = new VideoDecoder(newSurf, newSt, bridge::requestVideoKeyframe);
            created.setOutputFormatListener(bridge::setVideoVMax);
            decoder = created;
            bridge.setVideoDecoder(created);
        }

        if (oldSurface != null) {
            try {
                oldSurface.release();
            } catch (RuntimeException ignored) {
            }
        }
        if (oldSurfaceTexture != null) {
            try {
                oldSurfaceTexture.release();
            } catch (RuntimeException ignored) {
            }
        }

        bridge.onVideoActive();
        surfaceCreated = true;
        DiagnosticsCollector.getInstance().recordEvent(
                "video", "gl_surface_bound", "texId=" + texId);
        Log.i(TAG, "Video surface bound (tex=" + texId + ")");
    }

    /**
     * Starts native UDP H.264 reception, stall watchdog, and net-stats reporting.
     * Safe to invoke before or after onSurfaceCreated; idempotent while running.
     */
    public synchronized void start() {
        if (receiverStarted) {
            return;
        }
        receiverStarted = true;
        bridge.startVideoReceiver(videoPort);
        Log.i(TAG, "Video receiver started on port " + videoPort);
        startWatchdog();
        startNetStats();
    }

    private void startWatchdog() {
        if (watchdog == null) {
            watchdog = new VideoWatchdog(TAG, reconnectAction, reconfigureAction, () -> decoder);
        }
        watchdog.start();
    }

    private void stopWatchdog() {
        if (watchdog != null) {
            watchdog.stop();
        }
    }

    private void startNetStats() {
        if (netStats == null) {
            netStats = new NetStatsReporter(appSettings, () -> decoder, telemetrySender);
            netStats.setPeerAddressResolver(peerResolver);
        }
        netStats.start();
    }

    private void stopNetStats() {
        if (netStats != null) {
            netStats.stop();
        }
    }

    /**
     * Updates the SteamVR OES texture on the GL thread when SteamVR mode is active.
     */
    public void updateTexture() {
        VideoDecoder d = decoder;
        if (d == null) {
            return;
        }
        boolean ready = d.updateVideoTexture();
        if (ready) {
            d.copyTransformMatrixInto(videoTransformMatrix);
            bridge.setVideoTransformMatrix(videoTransformMatrix);
            bridge.markVideoFrameReady(true);
        }
        maybeRecordVideoPeer();
    }

    /**
     * Drains decoded video frames without rendering to any surface while camera
     * passthrough mode is active.
     */
    public void drainWithoutRender() {
        VideoDecoder d = decoder;
        if (d != null) {
            d.drainWithoutRender();
        }
        maybeRecordVideoPeer();
    }

    private void maybeRecordVideoPeer() {
        PeerAddressResolver resolver = peerResolver;
        if (resolver == null) {
            return;
        }
        long now = SystemClock.elapsedRealtime();
        if (now - lastSenderProbeMs < 1000L) {
            return;
        }
        lastSenderProbeMs = now;
        String senderIp = bridge.getVideoSenderIp();
        if (senderIp != null && !senderIp.isEmpty()) {
            try {
                resolver.notePeerObserved(InetAddress.getByName(senderIp), "driver_video");
            } catch (Exception ignored) {
            }
        }
    }

    public synchronized void onPause() {
        stopWatchdog();
        stopNetStats();
        bridge.setVideoDecoder(null);
        bridge.stopVideoReceiver();

        VideoDecoder d = decoder;
        decoder = null;
        if (d != null) {
            d.release();
        }
        if (videoSurface != null) {
            try {
                videoSurface.release();
            } catch (RuntimeException ignored) {
            }
            videoSurface = null;
        }
        if (videoSurfaceTexture != null) {
            try {
                videoSurfaceTexture.release();
            } catch (RuntimeException ignored) {
            }
            videoSurfaceTexture = null;
        }
        activeVideoTextureId = 0;
        surfaceCreated = false;
        receiverStarted = false;
    }

    public boolean isStarted() {
        return surfaceCreated && receiverStarted;
    }

    public boolean isSurfaceReady() {
        return surfaceCreated;
    }

    public VideoDecoder getDecoder() {
        return decoder;
    }

    public int getActiveVideoTextureId() {
        return activeVideoTextureId;
    }

    public String toDiagnosticsJson() {
        VideoDecoder d = decoder;
        return "{\"surfaceCreated\":" + surfaceCreated
                + ",\"receiverStarted\":" + receiverStarted
                + ",\"videoPort\":" + videoPort
                + ",\"videoTextureId\":" + activeVideoTextureId
                + ",\"decoder\":" + (d != null ? d.toDiagnosticsJson() : "null") + "}";
    }
}
