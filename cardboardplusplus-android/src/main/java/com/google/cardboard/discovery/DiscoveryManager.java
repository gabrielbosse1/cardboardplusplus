package com.google.cardboard.discovery;

import android.os.SystemClock;
import android.util.Log;
import com.google.cardboard.core.AppConstants;
import com.google.cardboard.core.DebugLog;
import com.google.cardboard.diagnostics.DiagnosticsCollector;
import com.google.cardboard.network.NetworkUtils;
import com.google.cardboard.network.PeerAddressResolver;
import com.google.cardboard.settings.AppSettings;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Broadcasts CARDBOARD_DISCOVERY on UDP port 42070, drains driver ACK and
 * CARDBOARD_CAP responses, maintains driver heartbeat within the 5s timeout,
 * and announces phone decoder bounds.
 */
public class DiscoveryManager {

    private static final String TAG = DiscoveryManager.class.getSimpleName();
    private static final DebugLog DBG = new DebugLog(TAG);

    private static final String DISCOVERY_MESSAGE = AppConstants.DISCOVERY_MESSAGE;
    private static final String ACK_RESPONSE = AppConstants.DISCOVERY_ACK;
    private static final String CAP_PREFIX = AppConstants.CAP_PREFIX;

    private static final int CAP_SEND_ATTEMPTS = 3;
    private static final long CAP_SEND_GAP_MS = 500;
    static final long HEARTBEAT_INTERVAL_MS = 2000;
    private static final int FALLBACK_AFTER_FAILURES = 5;
    private static final int DRAIN_TIMEOUT_MS = 20;
    private static final int MAX_DRAIN_PACKETS = 16;

    private final AppSettings appSettings;
    private volatile PeerAddressResolver peerResolver;

    private volatile boolean broadcasting = false;
    private Thread discoveryThread = null;
    private Thread capBurstThread = null;
    private volatile DatagramSocket liveSocket;
    private volatile InetAddress lastDriverAddr;
    private volatile int capWidth;
    private volatile int capHeight;
    private String cachedIp;
    private InetAddress cachedAddr;
    private volatile boolean forceBroadcast = false;

    private final AtomicLong discoverySentCount = new AtomicLong();
    private final AtomicLong ackReceivedCount = new AtomicLong();
    private final AtomicLong capSentCount = new AtomicLong();

    public DiscoveryManager(AppSettings appSettings) {
        this.appSettings = appSettings;
    }

    public void setPeerAddressResolver(PeerAddressResolver resolver) {
        this.peerResolver = resolver;
    }

    public boolean shouldForceBroadcast() {
        return forceBroadcast;
    }

    public InetAddress getLastDriverAddress() {
        return lastDriverAddr;
    }

    public void setDecoderCap(int width, int height) {
        this.capWidth = width;
        this.capHeight = height;
    }

    public synchronized void startDiscovery() {
        if (discoveryThread != null && discoveryThread.isAlive()) {
            return;
        }
        broadcasting = true;
        discoveryThread = new Thread(
                () -> {
                    try (DatagramSocket socket = new DatagramSocket()) {
                        socket.setBroadcast(true);
                        socket.setSoTimeout(AppConstants.DISCOVERY_INTERVAL_MS);
                        liveSocket = socket;
                        try {
                            broadcastUntilAck(
                                    socket,
                                    DISCOVERY_MESSAGE.getBytes(StandardCharsets.UTF_8),
                                    new byte[256]);
                        } finally {
                            if (liveSocket == socket) {
                                liveSocket = null;
                            }
                        }
                    } catch (Exception e) {
                        if (broadcasting) {
                            Log.e(TAG, "Discovery error: " + e.getMessage());
                        }
                    }
                },
                "CbppDiscovery");
        discoveryThread.setDaemon(true);
        discoveryThread.start();
    }

    public void pokeNow() {
        DatagramSocket socket = liveSocket;
        InetAddress driverAddr = lastDriverAddr;
        if (socket == null || socket.isClosed()) {
            startDiscovery();
            return;
        }
        try {
            String configuredIp = appSettings.getPcIp();
            InetAddress target = resolveTarget(configuredIp);
            byte[] discovery = DISCOVERY_MESSAGE.getBytes(StandardCharsets.UTF_8);
            socket.send(new DatagramPacket(
                    discovery, discovery.length, target, AppConstants.UDP_DISCOVERY_PORT));
            discoverySentCount.incrementAndGet();
            InetAddress capTarget = (driverAddr != null) ? driverAddr : target;
            if (capWidth > 0 && capHeight > 0) {
                startCapBurstAsync(socket, capTarget);
            }
        } catch (Exception e) {
            Log.w(TAG, "Discovery poke failed: " + e.getMessage());
        }
    }

    public void requestKeyframe() {
        DatagramSocket socket = liveSocket;
        InetAddress driverAddr = lastDriverAddr;
        if (socket == null || socket.isClosed() || driverAddr == null) {
            return;
        }
        try {
            byte[] req = AppConstants.KEYFRAME_REQ.getBytes(StandardCharsets.UTF_8);
            socket.send(new DatagramPacket(
                    req, req.length, driverAddr, AppConstants.UDP_DISCOVERY_PORT));
            DBG.i("Sent KEYFRAME_REQ to driver");
        } catch (Exception e) {
            Log.w(TAG, "KEYFRAME_REQ failed: " + e.getMessage());
        }
    }

    public synchronized void stopDiscovery() {
        broadcasting = false;
        lastDriverAddr = null;
        DatagramSocket sock = liveSocket;
        liveSocket = null;
        if (sock != null && !sock.isClosed()) {
            sock.close();
        }
        Thread burst = capBurstThread;
        capBurstThread = null;
        if (burst != null) {
            burst.interrupt();
        }
        Thread t = discoveryThread;
        discoveryThread = null;
        if (t != null) {
            t.interrupt();
            try {
                t.join(1000);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private void broadcastUntilAck(DatagramSocket socket, byte[] sendData, byte[] recvBuffer) {
        int ackCount = 0;
        int consecutiveFailures = 0;
        long lastAckMs = 0;

        while (broadcasting && !socket.isClosed()) {
            String configuredIp = appSettings.getPcIp();
            try {
                InetAddress target = resolveTarget(configuredIp);
                DatagramPacket sendPacket = new DatagramPacket(
                        sendData, sendData.length, target, AppConstants.UDP_DISCOVERY_PORT);
                socket.send(sendPacket);
                discoverySentCount.incrementAndGet();
            } catch (Exception e) {
                if (!broadcasting || socket.isClosed()) {
                    break;
                }
                DBG.w("Discovery send failed: " + e.getMessage());
            }

            boolean gotAckThisRound = false;
            InetAddress ackSender = null;

            try {
                socket.setSoTimeout(AppConstants.DISCOVERY_INTERVAL_MS);
                for (int i = 0; i < MAX_DRAIN_PACKETS && broadcasting && !socket.isClosed(); i++) {
                    DatagramPacket recvPacket = new DatagramPacket(recvBuffer, recvBuffer.length);
                    try {
                        socket.receive(recvPacket);
                    } catch (SocketTimeoutException timeout) {
                        break;
                    }
                    String response = new String(
                            recvPacket.getData(), 0, recvPacket.getLength(), StandardCharsets.UTF_8).trim();
                    InetAddress sender = recvPacket.getAddress();
                    if (ACK_RESPONSE.equals(response)) {
                        gotAckThisRound = true;
                        ackSender = sender;
                    } else if (response.startsWith(CAP_PREFIX) && sender != null) {
                        lastDriverAddr = sender;
                        PeerAddressResolver resolver = peerResolver;
                        if (resolver != null) {
                            resolver.notePeerObserved(sender, "driver_cap");
                        }
                    }
                    socket.setSoTimeout(DRAIN_TIMEOUT_MS);
                }
            } catch (Exception e) {
                if (!broadcasting || socket.isClosed()) {
                    break;
                }
            }

            if (gotAckThisRound && ackSender != null) {
                consecutiveFailures = 0;
                forceBroadcast = false;
                lastAckMs = SystemClock.elapsedRealtime();
                lastDriverAddr = ackSender;
                ackCount++;
                ackReceivedCount.incrementAndGet();

                PeerAddressResolver resolver = peerResolver;
                if (resolver != null) {
                    resolver.notePeerObserved(ackSender, "driver_ack");
                }

                if (capWidth > 0 && capHeight > 0 && ackCount % 60 == 1) {
                    startCapBurstAsync(socket, ackSender);
                }
            } else if (configuredIp != null && !configuredIp.trim().isEmpty()) {
                consecutiveFailures++;
                if (consecutiveFailures >= FALLBACK_AFTER_FAILURES && !forceBroadcast) {
                    Log.w(TAG, "No ACK from configured IP after " + consecutiveFailures
                            + " attempts, temporarily falling back to broadcast");
                    forceBroadcast = true;
                    consecutiveFailures = 0;
                    synchronized (this) {
                        cachedAddr = null;
                    }
                    DiagnosticsCollector.getInstance().recordEvent(
                            "discovery", "configured_ip_broadcast_fallback",
                            "failures=" + FALLBACK_AFTER_FAILURES);
                }
            }

            if (!broadcasting) {
                break;
            }
            boolean ackedRecently = ackCount > 0
                    && (SystemClock.elapsedRealtime() - lastAckMs) < HEARTBEAT_INTERVAL_MS;
            try {
                Thread.sleep(ackedRecently ? HEARTBEAT_INTERVAL_MS : AppConstants.DISCOVERY_INTERVAL_MS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                break;
            }
        }
    }

    private synchronized InetAddress resolveTarget(String configuredIp) throws Exception {
        String key = (forceBroadcast || configuredIp == null || configuredIp.trim().isEmpty())
                ? "" : configuredIp.trim();
        if (cachedAddr == null || !key.equals(cachedIp)) {
            cachedAddr = NetworkUtils.getPcOrBroadcastAddress(key);
            cachedIp = key;
        }
        return cachedAddr;
    }

    private void startCapBurstAsync(DatagramSocket socket, InetAddress driverAddr) {
        if (capWidth <= 0 || capHeight <= 0 || driverAddr == null) {
            return;
        }
        Thread prev = capBurstThread;
        if (prev != null && prev.isAlive()) {
            return;
        }
        final int w = capWidth;
        final int h = capHeight;
        Thread capThread = new Thread(() -> sendCapBurst(socket, driverAddr, w, h), "CbppCapBurst");
        capThread.setDaemon(true);
        capBurstThread = capThread;
        capThread.start();
    }

    private void sendCapBurst(DatagramSocket socket, InetAddress driverAddr, int w, int h) {
        String msg = CAP_PREFIX + w + " " + h;
        byte[] data = msg.getBytes(StandardCharsets.UTF_8);
        for (int i = 0; i < CAP_SEND_ATTEMPTS && broadcasting && !socket.isClosed(); i++) {
            try {
                socket.send(new DatagramPacket(
                        data, data.length, driverAddr, AppConstants.UDP_DISCOVERY_PORT));
                capSentCount.incrementAndGet();
                if (i + 1 < CAP_SEND_ATTEMPTS) {
                    Thread.sleep(CAP_SEND_GAP_MS);
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                break;
            } catch (Exception e) {
                break;
            }
        }
    }

    public String toDiagnosticsJson() {
        return "{\"broadcasting\":" + broadcasting
                + ",\"forceBroadcast\":" + forceBroadcast
                + ",\"sent\":" + discoverySentCount.get()
                + ",\"acks\":" + ackReceivedCount.get()
                + ",\"capsSent\":" + capSentCount.get()
                + ",\"capWidth\":" + capWidth
                + ",\"capHeight\":" + capHeight + "}";
    }
}
