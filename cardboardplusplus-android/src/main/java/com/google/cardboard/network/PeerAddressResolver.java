package com.google.cardboard.network;

import com.google.cardboard.diagnostics.DiagnosticsCollector;
import com.google.cardboard.diagnostics.DiagnosticsRedactor;
import java.net.InetAddress;
import java.net.UnknownHostException;
import java.util.function.BooleanSupplier;
import java.util.function.Supplier;

/**
 * Coordinates PC peer address resolution across explicit user configuration,
 * learned inbound unicast peers (driver ACKs, Bridge control packets, video
 * packets, or audio packets), and broadcast fallback.
 */
public final class PeerAddressResolver {

    public enum Mode {
        CONFIGURED_UNICAST,
        LEARNED_UNICAST,
        SUBNET_BROADCAST,
        GLOBAL_BROADCAST,
        UNRESOLVED
    }

    public static final long DEFAULT_STALE_LEARNED_MS = 15_000L;

    private final Supplier<String> configuredIpSupplier;
    private final BooleanSupplier forceBroadcastSupplier;
    private final long staleTimeoutMs;

    private volatile String cachedConfiguredIp = "";
    private volatile InetAddress cachedConfiguredAddr = null;

    private volatile InetAddress learnedPeerAddr = null;
    private volatile long learnedAtMs = 0L;
    private volatile String learnedSource = "none";
    private volatile Mode lastMode = Mode.UNRESOLVED;

    public PeerAddressResolver(
            Supplier<String> configuredIpSupplier,
            BooleanSupplier forceBroadcastSupplier) {
        this(configuredIpSupplier, forceBroadcastSupplier, DEFAULT_STALE_LEARNED_MS);
    }

    public PeerAddressResolver(
            Supplier<String> configuredIpSupplier,
            BooleanSupplier forceBroadcastSupplier,
            long staleTimeoutMs) {
        this.configuredIpSupplier = configuredIpSupplier != null ? configuredIpSupplier : () -> "";
        this.forceBroadcastSupplier = forceBroadcastSupplier != null ? forceBroadcastSupplier : () -> false;
        this.staleTimeoutMs = Math.max(1_000L, staleTimeoutMs);
    }

    /** Records a live unicast peer observed on an inbound PC channel. */
    public void notePeerObserved(InetAddress sender, String source) {
        notePeerObservedAt(sender, source, monotonicMs());
    }

    public synchronized void notePeerObservedAt(InetAddress sender, String source, long nowMs) {
        if (sender == null || sender.isAnyLocalAddress() || sender.isMulticastAddress()) {
            return;
        }
        byte[] raw = sender.getAddress();
        if (raw != null && raw.length == 4 && (raw[3] & 0xFF) == 255) {
            return;
        }
        boolean changed = !sender.equals(learnedPeerAddr);
        learnedPeerAddr = sender;
        learnedAtMs = nowMs;
        learnedSource = source != null ? source : "unknown";
        if (changed) {
            DiagnosticsCollector.getInstance().recordEvent(
                    "network",
                    "peer_learned",
                    "source=" + learnedSource + " class=" + DiagnosticsRedactor.classifyAddress(sender));
        }
    }

    public synchronized void clearLearnedPeer() {
        learnedPeerAddr = null;
        learnedAtMs = 0L;
        learnedSource = "none";
    }

    /**
     * Resolves the destination address for telemetry, camera, and stats packets:
     * prefers explicit configured IP, then fresh learned unicast peer, then broadcast.
     */
    public InetAddress resolveTargetOrBroadcast() {
        return resolveTargetOrBroadcastAt(monotonicMs());
    }

    public InetAddress resolveTargetOrBroadcastAt(long nowMs) {
        InetAddress unicast = resolveUnicastPeerAt(nowMs);
        if (unicast != null) {
            return unicast;
        }
        try {
            InetAddress bcast = NetworkUtils.getBroadcastAddress();
            byte[] raw = bcast.getAddress();
            if (raw != null && raw.length == 4 && (raw[0] & 0xFF) == 255) {
                lastMode = Mode.GLOBAL_BROADCAST;
            } else {
                lastMode = Mode.SUBNET_BROADCAST;
            }
            return bcast;
        } catch (UnknownHostException e) {
            lastMode = Mode.UNRESOLVED;
            return null;
        }
    }

    /**
     * Resolves a unicast-only destination (used by microphone uplink and peer checks).
     * Never returns a broadcast address.
     */
    public InetAddress resolveUnicastPeer() {
        return resolveUnicastPeerAt(monotonicMs());
    }

    public InetAddress resolveUnicastPeerAt(long nowMs) {
        if (!forceBroadcastSupplier.getAsBoolean()) {
            InetAddress configured = resolveConfiguredAddress();
            if (configured != null) {
                lastMode = Mode.CONFIGURED_UNICAST;
                return configured;
            }
        }
        InetAddress learned = learnedPeerAddr;
        long seenAt = learnedAtMs;
        if (learned != null && (nowMs - seenAt) <= staleTimeoutMs) {
            lastMode = Mode.LEARNED_UNICAST;
            return learned;
        }
        return null;
    }

    /**
     * Verifies whether an inbound audio packet sender is authorized under the
     * current configuration or learned session peer.
     */
    public synchronized boolean authorizeInboundAudioPeer(InetAddress sender) {
        return authorizeInboundAudioPeerAt(sender, monotonicMs());
    }

    public synchronized boolean authorizeInboundAudioPeerAt(InetAddress sender, long nowMs) {
        if (sender == null || sender.isAnyLocalAddress() || sender.isMulticastAddress()) {
            return false;
        }
        if (sender.isLoopbackAddress()) {
            notePeerObservedAt(sender, "loopback_audio", nowMs);
            return true;
        }
        if (!forceBroadcastSupplier.getAsBoolean()) {
            InetAddress configured = resolveConfiguredAddress();
            if (configured != null) {
                return configured.equals(sender);
            }
        }
        if (learnedPeerAddr != null && (nowMs - learnedAtMs) <= 5_000L) {
            if (learnedPeerAddr.equals(sender)) {
                learnedAtMs = nowMs;
                return true;
            }
            return false;
        }
        notePeerObservedAt(sender, "bridge_audio", nowMs);
        return true;
    }

    private InetAddress resolveConfiguredAddress() {
        String ip = configuredIpSupplier.get();
        String trimmed = ip == null ? "" : ip.trim();
        if (trimmed.isEmpty()) {
            cachedConfiguredIp = "";
            cachedConfiguredAddr = null;
            return null;
        }
        if (trimmed.equals(cachedConfiguredIp) && cachedConfiguredAddr != null) {
            return cachedConfiguredAddr;
        }
        try {
            InetAddress parsed = InetAddress.getByName(trimmed);
            cachedConfiguredIp = trimmed;
            cachedConfiguredAddr = parsed;
            return parsed;
        } catch (UnknownHostException e) {
            cachedConfiguredIp = "";
            cachedConfiguredAddr = null;
            return null;
        }
    }

    public Mode getLastMode() {
        return lastMode;
    }

    public InetAddress getLearnedPeerAddress() {
        return learnedPeerAddr;
    }

    public String toDiagnosticsJson() {
        InetAddress learned = learnedPeerAddr;
        InetAddress configured = resolveConfiguredAddress();
        return "{\"mode\":\"" + lastMode.name()
                + "\",\"configuredClass\":\"" + DiagnosticsRedactor.classifyAddress(configured)
                + "\",\"learnedClass\":\"" + DiagnosticsRedactor.classifyAddress(learned)
                + "\",\"learnedSource\":\"" + DiagnosticsRedactor.jsonEscape(learnedSource) + "\"}";
    }

    private static long monotonicMs() {
        return System.nanoTime() / 1_000_000L;
    }
}
