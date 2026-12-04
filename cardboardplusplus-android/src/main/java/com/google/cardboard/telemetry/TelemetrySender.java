package com.google.cardboard.telemetry;

import android.content.Context;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.util.Log;
import android.view.Display;
import android.view.Surface;
import android.view.WindowManager;
import com.google.cardboard.BuildConfig;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsRedactor;
import com.google.cardboard.diagnostics.RollingLatencyTracker;
import com.google.cardboard.network.NetworkUtils;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.settings.AppSettings;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Streams head-pose rotation vectors (tag 0x12) and 10 Hz raw IMU samples
 * (tag 0x10) on UDP 42071, answers Bridge RTT echo requests (0x21 -> 0x22),
 * and dispatches CBMC microphone control messages.
 */
public class TelemetrySender implements SensorEventListener {

    private static final String TAG = TelemetrySender.class.getSimpleName();
    private static final DebugLog DBG = new DebugLog(TAG);
    private static final byte GYRO_TAG = AppConstants.TELEMETRY_TAG_GYRO;
    private static final byte ROTATION_TAG = AppConstants.TELEMETRY_TAG_ROTATION;
    private static final long MIN_RAW_INTERVAL_NS = 100_000_000L;
    private static final long ROTATION_CACHE_MS = 1000L;
    private static final long RETARGET_POLL_MS = 250L;

    private final Context context;
    private final SensorManager sensorManager;
    private final AppSettings appSettings;
    private volatile PeerAddressResolver peerResolver;

    private volatile DatagramSocket socket;
    private volatile InetAddress bridgeAddress;
    private volatile InetAddress lastLearnedBridgePeer;
    private volatile boolean connected;
    private volatile boolean running;

    private final float[] accel = new float[3];
    private final float[] gyro = new float[3];
    private final float[] mag = new float[3];
    private final float[] rotationQuat = new float[4];
    private long lastRawNs = 0L;
    private long lastRotEventNs = 0L;

    private final ByteBuffer rawBuf = ByteBuffer.allocate(45).order(ByteOrder.LITTLE_ENDIAN);
    private final ByteBuffer rotBuf = ByteBuffer.allocate(25).order(ByteOrder.LITTLE_ENDIAN);
    private final DatagramPacket rawPacket = new DatagramPacket(new byte[45], 45);
    private final DatagramPacket rotPacket = new DatagramPacket(new byte[25], 25);

    private HandlerThread sensorThread;
    private Handler sensorHandler;
    private Thread connectThread;
    private Thread controlThread;

    private final float[] tmpA = new float[4];
    private final float[] tmpB = new float[4];
    private int cachedRotation = Surface.ROTATION_0;
    private long lastRotCheckMs = 0L;

    private final AtomicLong rotationPacketsSent = new AtomicLong();
    private final AtomicLong gyroPacketsSent = new AtomicLong();
    private final AtomicLong echoRepliesSent = new AtomicLong();
    private final AtomicLong sendErrors = new AtomicLong();
    private final RollingLatencyTracker sensorToSendTracker = new RollingLatencyTracker(128);
    private final RollingLatencyTracker sensorCadenceTracker = new RollingLatencyTracker(128);

    public interface ControlListener {
        void onMicControl(boolean enabled);
    }

    private volatile ControlListener controlListener;

    public void setControlListener(ControlListener listener) {
        this.controlListener = listener;
    }

    public void setPeerAddressResolver(PeerAddressResolver resolver) {
        this.peerResolver = resolver;
    }

    public InetAddress getLastBridgeAddress() {
        return lastLearnedBridgePeer;
    }

    public TelemetrySender(Context context, AppSettings appSettings) {
        this.context = context;
        this.sensorManager = (SensorManager) context.getSystemService(Context.SENSOR_SERVICE);
        this.appSettings = appSettings;
    }

    public synchronized void start() {
        if (running) {
            return;
        }
        running = true;
        connected = false;
        lastRawNs = 0L;
        lastRotEventNs = 0L;

        sensorThread = new HandlerThread("TelemetrySensors");
        sensorThread.start();
        sensorHandler = new Handler(sensorThread.getLooper());

        if (sensorManager != null) {
            Sensor accelSensor = sensorManager.getDefaultSensor(Sensor.TYPE_ACCELEROMETER);
            Sensor gyroSensor = sensorManager.getDefaultSensor(Sensor.TYPE_GYROSCOPE);
            Sensor magSensor = sensorManager.getDefaultSensor(Sensor.TYPE_MAGNETIC_FIELD);
            Sensor rotVecSensor = sensorManager.getDefaultSensor(Sensor.TYPE_GAME_ROTATION_VECTOR);
            if (rotVecSensor == null) {
                rotVecSensor = sensorManager.getDefaultSensor(Sensor.TYPE_ROTATION_VECTOR);
            }

            int delay = SensorManager.SENSOR_DELAY_GAME;
            if (accelSensor != null) {
                sensorManager.registerListener(this, accelSensor, delay, sensorHandler);
            }
            if (gyroSensor != null) {
                sensorManager.registerListener(this, gyroSensor, delay, sensorHandler);
            }
            if (magSensor != null) {
                sensorManager.registerListener(this, magSensor, delay, sensorHandler);
            }
            if (rotVecSensor != null) {
                sensorManager.registerListener(this, rotVecSensor, delay, sensorHandler);
            }

            Log.i(TAG, "TelemetrySender started ("
                    + (accelSensor != null ? "accel" : "no-accel") + ", "
                    + (gyroSensor != null ? "gyro" : "no-gyro") + ", "
                    + (magSensor != null ? "mag" : "no-mag") + ", "
                    + (rotVecSensor != null ? "rotVec" : "no-rotVec") + ")");
        }

        Thread ct = new Thread(this::connectLoop, "CbppTelemetryConnect");
        ct.setDaemon(true);
        connectThread = ct;
        ct.start();
    }

    public synchronized void stop() {
        running = false;
        connected = false;
        if (sensorManager != null) {
            sensorManager.unregisterListener(this);
        }
        DatagramSocket s = socket;
        socket = null;
        bridgeAddress = null;
        if (s != null && !s.isClosed()) {
            s.close();
        }
        Thread ct = connectThread;
        connectThread = null;
        if (ct != null) {
            ct.interrupt();
        }
        HandlerThread st = sensorThread;
        sensorThread = null;
        sensorHandler = null;
        if (st != null) {
            st.quitSafely();
            try {
                st.join(500);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private InetAddress resolveCurrentTarget() throws Exception {
        PeerAddressResolver resolver = peerResolver;
        if (resolver != null) {
            InetAddress resolved = resolver.resolveTargetOrBroadcast();
            if (resolved != null) {
                return resolved;
            }
        }
        return NetworkUtils.getPcOrBroadcastAddress(appSettings.getPcIp());
    }

    private void connectLoop() {
        while (running) {
            try {
                DatagramSocket old = socket;
                if (old != null && !old.isClosed()) {
                    old.close();
                }
                DatagramSocket s = new DatagramSocket();
                s.setBroadcast(true);
                InetAddress addr = resolveCurrentTarget();
                socket = s;
                bridgeAddress = addr;
                connected = true;

                startControlReceiver(s);
                sendPhoneHello(s, addr);

                while (running && !s.isClosed()) {
                    Thread.sleep(RETARGET_POLL_MS);
                    try {
                        InetAddress fresh = resolveCurrentTarget();
                        if (fresh != null && !fresh.equals(bridgeAddress)) {
                            bridgeAddress = fresh;
                            sendPhoneHello(s, fresh);
                        }
                    } catch (Exception e) {
                        DBG.w("Telemetry retarget lookup failed: " + e.getClass().getSimpleName());
                    }
                }
            } catch (InterruptedException ie) {
                Thread.currentThread().interrupt();
                break;
            } catch (Exception e) {
                connected = false;
                if (running) {
                    Log.w(TAG, "Telemetry socket setup failed: " + e.getClass().getSimpleName());
                }
            }
            if (!running) {
                break;
            }
            try {
                Thread.sleep(1000L);
            } catch (InterruptedException ie) {
                Thread.currentThread().interrupt();
                break;
            }
        }
    }

    private void sendPhoneHello(DatagramSocket s, InetAddress target) {
        if (s == null || s.isClosed() || target == null) {
            return;
        }
        try {
            byte[] hello = phoneHelloBytes();
            s.send(new DatagramPacket(hello, hello.length, target, AppConstants.TELEMETRY_PORT));
        } catch (Exception e) {
            sendErrors.incrementAndGet();
        }
    }

    private void startControlReceiver(DatagramSocket s) {
        Thread t = new Thread(() -> controlLoop(s), "CbppTelemetryCtrl");
        t.setDaemon(true);
        controlThread = t;
        t.start();
    }

    private void controlLoop(DatagramSocket s) {
        byte[] buf = new byte[64];
        DatagramPacket pkt = new DatagramPacket(buf, buf.length);
        while (running && !s.isClosed()) {
            try {
                pkt.setLength(buf.length);
                s.receive(pkt);
                InetAddress src = pkt.getAddress();
                if (!fromBridge(src)) {
                    continue;
                }
                int n = pkt.getLength();
                boolean validControl = false;
                if (isEchoRequest(buf, n)) {
                    validControl = true;
                    byte[] resp = echoResponse(buf);
                    s.send(new DatagramPacket(resp, resp.length, pkt.getSocketAddress()));
                    echoRepliesSent.incrementAndGet();
                } else if (isMicControl(buf, n)) {
                    validControl = true;
                    ControlListener l = controlListener;
                    if (l != null) {
                        l.onMicControl(buf[4] != 0);
                    }
                }

                if (validControl && src != null && !src.isAnyLocalAddress() && !src.isMulticastAddress()) {
                    lastLearnedBridgePeer = src;
                    PeerAddressResolver resolver = peerResolver;
                    if (resolver != null) {
                        resolver.notePeerObserved(src, "bridge_ctrl");
                        InetAddress updated = resolver.resolveTargetOrBroadcast();
                        if (updated != null) {
                            bridgeAddress = updated;
                        }
                    }
                }
            } catch (Exception e) {
                if (!running || s.isClosed()) {
                    break;
                }
            }
        }
    }

    private boolean fromBridge(InetAddress src) {
        InetAddress target = bridgeAddress;
        if (target == null || src == null) {
            return false;
        }
        if (target.equals(src) || src.isLoopbackAddress()) {
            return true;
        }
        InetAddress learned = lastLearnedBridgePeer;
        if (learned != null && learned.equals(src)) {
            return true;
        }
        byte[] t = target.getAddress();
        return t != null && t.length == 4 && (t[3] & 0xFF) == 255;
    }

    static boolean isEchoRequest(byte[] buf, int n) {
        return n >= 9 && buf[0] == AppConstants.TELEMETRY_TAG_ECHO_REQ;
    }

    static byte[] echoResponse(byte[] req) {
        byte[] resp = new byte[9];
        resp[0] = AppConstants.TELEMETRY_TAG_ECHO_RESP;
        System.arraycopy(req, 1, resp, 1, 8);
        return resp;
    }

    static boolean isMicControl(byte[] buf, int n) {
        if (n < 5) {
            return false;
        }
        for (int i = 0; i < 4; i++) {
            if (buf[i] != AppConstants.MIC_CONTROL_MAGIC[i]) {
                return false;
            }
        }
        return true;
    }

    static byte[] phoneHelloBytes() {
        return AppConstants.phoneHello(BuildConfig.VERSION_NAME).getBytes(StandardCharsets.UTF_8);
    }

    /**
     * Thread-safe datagram transmission over the active telemetry socket.
     * Transient send errors increment a diagnostic counter without tearing down
     * the live sensor stream.
     */
    public boolean sendDatagram(byte[] data) {
        DatagramSocket s = socket;
        InetAddress addr = bridgeAddress;
        if (s == null || s.isClosed() || addr == null || !connected || data == null) {
            return false;
        }
        try {
            s.send(new DatagramPacket(data, data.length, addr, AppConstants.TELEMETRY_PORT));
            return true;
        } catch (Exception e) {
            sendErrors.incrementAndGet();
            return false;
        }
    }

    @Override
    public void onSensorChanged(SensorEvent event) {
        if (!connected) {
            return;
        }
        switch (event.sensor.getType()) {
            case Sensor.TYPE_ACCELEROMETER:
                System.arraycopy(event.values, 0, accel, 0, 3);
                maybeSendRaw(event.timestamp);
                break;
            case Sensor.TYPE_GYROSCOPE:
                System.arraycopy(event.values, 0, gyro, 0, 3);
                maybeSendRaw(event.timestamp);
                break;
            case Sensor.TYPE_MAGNETIC_FIELD:
                System.arraycopy(event.values, 0, mag, 0, 3);
                maybeSendRaw(event.timestamp);
                break;
            case Sensor.TYPE_ROTATION_VECTOR:
            case Sensor.TYPE_GAME_ROTATION_VECTOR:
                handleRotationVector(event);
                break;
            default:
                break;
        }
    }

    private static final float S = 0.70710678f;
    private static final float[] Q_WORLD = {S, -S, 0f, 0f};
    private static final float[] Q_ROLL180 = {0f, 0f, 0f, 1f};
    private static final float[][] Q_DEV_INV = {
        {1f, 0f, 0f, 0f},
        {S, 0f, 0f, S},
        {0f, 0f, 0f, -1f},
        {S, 0f, 0f, -S},
    };

    private static void qmulInto(float[] a, float[] b, float[] out) {
        out[0] = a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3];
        out[1] = a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2];
        out[2] = a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1];
        out[3] = a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0];
    }

    private void handleRotationVector(SensorEvent event) {
        if (lastRotEventNs > 0L && event.timestamp > lastRotEventNs) {
            sensorCadenceTracker.recordNs(event.timestamp - lastRotEventNs);
        }
        lastRotEventNs = event.timestamp;

        float x = event.values[0];
        float y = event.values[1];
        float z = event.values[2];
        float w = event.values.length > 3
                ? event.values[3]
                : (float) Math.sqrt(Math.max(0f, 1f - x * x - y * y - z * z));
        tmpB[0] = w;
        tmpB[1] = x;
        tmpB[2] = y;
        tmpB[3] = z;
        qmulInto(Q_WORLD, tmpB, tmpA);
        int rot = getDisplayRotation();
        qmulInto(tmpA, Q_DEV_INV[rot & 3], tmpB);
        qmulInto(tmpB, Q_ROLL180, tmpA);
        rotationQuat[0] = tmpA[0];
        rotationQuat[1] = tmpA[1];
        rotationQuat[2] = tmpA[2];
        rotationQuat[3] = tmpA[3];
        sendRotationPacket(event.timestamp);
    }

    private void maybeSendRaw(long timestampNs) {
        if (timestampNs - lastRawNs < MIN_RAW_INTERVAL_NS) {
            return;
        }
        lastRawNs = timestampNs;
        sendRawPacket(timestampNs);
    }

    private void sendRawPacket(long timestampNs) {
        DatagramSocket s = socket;
        InetAddress addr = bridgeAddress;
        if (s == null || s.isClosed() || addr == null) {
            return;
        }
        long timestampMs = timestampNs / 1_000_000L;
        rawBuf.clear();
        rawBuf.put(GYRO_TAG);
        rawBuf.putLong(timestampMs);
        int rot = getDisplayRotation();
        if (rot == Surface.ROTATION_90) {
            putVec3(rawBuf, gyro[1], -gyro[0], gyro[2]);
            putVec3(rawBuf, accel[1], -accel[0], accel[2]);
            putVec3(rawBuf, mag[1], -mag[0], mag[2]);
        } else if (rot == Surface.ROTATION_270) {
            putVec3(rawBuf, -gyro[1], gyro[0], gyro[2]);
            putVec3(rawBuf, -accel[1], accel[0], accel[2]);
            putVec3(rawBuf, -mag[1], mag[0], mag[2]);
        } else {
            putVec3(rawBuf, gyro[0], gyro[1], gyro[2]);
            putVec3(rawBuf, accel[0], accel[1], accel[2]);
            putVec3(rawBuf, mag[0], mag[1], mag[2]);
        }
        try {
            rawPacket.setData(rawBuf.array(), 0, rawBuf.position());
            rawPacket.setAddress(addr);
            rawPacket.setPort(AppConstants.TELEMETRY_PORT);
            s.send(rawPacket);
            gyroPacketsSent.incrementAndGet();
        } catch (Exception e) {
            sendErrors.incrementAndGet();
            if (s.isClosed()) {
                connected = false;
            }
        }
    }

    private static void putVec3(ByteBuffer buf, float x, float y, float z) {
        buf.putFloat(x);
        buf.putFloat(y);
        buf.putFloat(z);
    }

    private void sendRotationPacket(long timestampNs) {
        DatagramSocket s = socket;
        InetAddress addr = bridgeAddress;
        if (s == null || s.isClosed() || addr == null) {
            return;
        }
        long timestampMs = timestampNs / 1_000_000L;
        rotBuf.clear();
        rotBuf.put(ROTATION_TAG);
        rotBuf.putLong(timestampMs);
        for (float v : rotationQuat) {
            rotBuf.putFloat(v);
        }
        try {
            rotPacket.setData(rotBuf.array(), 0, rotBuf.position());
            rotPacket.setAddress(addr);
            rotPacket.setPort(AppConstants.TELEMETRY_PORT);
            s.send(rotPacket);
            rotationPacketsSent.incrementAndGet();
            long nowBootNs = SystemClock.elapsedRealtimeNanos();
            if (nowBootNs >= timestampNs) {
                sensorToSendTracker.recordNs(nowBootNs - timestampNs);
            }
        } catch (Exception e) {
            sendErrors.incrementAndGet();
            if (s.isClosed()) {
                connected = false;
            }
        }
    }

    @Override
    public void onAccuracyChanged(Sensor sensor, int accuracy) {}

    private int getDisplayRotation() {
        long now = SystemClock.elapsedRealtime();
        if (now - lastRotCheckMs < ROTATION_CACHE_MS) {
            return cachedRotation;
        }
        lastRotCheckMs = now;
        try {
            WindowManager wm = (WindowManager) context.getSystemService(Context.WINDOW_SERVICE);
            if (wm != null) {
                Display display = wm.getDefaultDisplay();
                cachedRotation = display.getRotation();
            }
        } catch (Exception ignored) {
        }
        return cachedRotation;
    }

    public String toDiagnosticsJson() {
        return "{\"connected\":" + connected
                + ",\"targetClass\":\"" + DiagnosticsRedactor.classifyAddress(bridgeAddress) + "\""
                + ",\"rotationPacketsSent\":" + rotationPacketsSent.get()
                + ",\"gyroPacketsSent\":" + gyroPacketsSent.get()
                + ",\"echoRepliesSent\":" + echoRepliesSent.get()
                + ",\"sendErrors\":" + sendErrors.get()
                + ",\"sensorToSendUs\":" + sensorToSendTracker.snapshot().toJson()
                + ",\"sensorCadenceUs\":" + sensorCadenceTracker.snapshot().toJson() + "}";
    }
}
