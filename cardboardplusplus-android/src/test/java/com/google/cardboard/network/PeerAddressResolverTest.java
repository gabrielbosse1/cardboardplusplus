package com.google.cardboard.network;

import static org.junit.Assert.*;

import java.net.InetAddress;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Test;

/**
 * Unit tests for {@link PeerAddressResolver} unicast learning, configured IP
 * priority, broadcast fallback, and audio peer authorization.
 */
public class PeerAddressResolverTest {

    @Test
    public void autoDiscoverySwitchesFromBroadcastToLearnedBridgeUnicastAndExpiresCleanly() throws Exception {
        AtomicReference<String> configured = new AtomicReference<>("");
        AtomicBoolean forceBroadcast = new AtomicBoolean(false);
        PeerAddressResolver resolver = new PeerAddressResolver(
                configured::get, forceBroadcast::get, 5_000L);

        assertNull("Before peer observation, unicast target must be null",
                resolver.resolveUnicastPeerAt(1000L));
        InetAddress initialTarget = resolver.resolveTargetOrBroadcastAt(1000L);
        assertNotNull(initialTarget);

        InetAddress bridgeIp = InetAddress.getByName("192.168.1.50");
        resolver.notePeerObservedAt(bridgeIp, "bridge_ctrl", 1200L);

        assertEquals(bridgeIp, resolver.resolveUnicastPeerAt(1500L));
        assertEquals(bridgeIp, resolver.resolveTargetOrBroadcastAt(1500L));
        assertEquals(PeerAddressResolver.Mode.LEARNED_UNICAST, resolver.getLastMode());

        // Stale after 5000ms without refresh -> reverts to broadcast discovery.
        assertNull(resolver.resolveUnicastPeerAt(7000L));
    }

    @Test
    public void configuredIpTakesPrecedenceUnlessForceBroadcastIsActive() throws Exception {
        AtomicReference<String> configured = new AtomicReference<>("10.0.0.25");
        AtomicBoolean forceBroadcast = new AtomicBoolean(false);
        PeerAddressResolver resolver = new PeerAddressResolver(
                configured::get, forceBroadcast::get, 10_000L);

        InetAddress learned = InetAddress.getByName("10.0.0.99");
        resolver.notePeerObservedAt(learned, "driver_ack", 1000L);

        assertEquals(InetAddress.getByName("10.0.0.25"), resolver.resolveUnicastPeerAt(1200L));
        assertEquals(PeerAddressResolver.Mode.CONFIGURED_UNICAST, resolver.getLastMode());

        // When discovery enters temporary broadcast fallback, learned peer can take over.
        forceBroadcast.set(true);
        assertEquals(learned, resolver.resolveUnicastPeerAt(1300L));
    }

    @Test
    public void broadcastAndMulticastAddressesAreNeverRecordedAsUnicastPeer() throws Exception {
        PeerAddressResolver resolver = new PeerAddressResolver(() -> "", () -> false);
        resolver.notePeerObservedAt(InetAddress.getByName("255.255.255.255"), "test", 1000L);
        resolver.notePeerObservedAt(InetAddress.getByName("192.168.1.255"), "test", 1000L);
        resolver.notePeerObservedAt(InetAddress.getByName("224.0.0.1"), "test", 1000L);
        assertNull(resolver.resolveUnicastPeerAt(1000L));
    }

    @Test
    public void inboundAudioPeerLocksToBridgeEvenWithoutDriverAndRejectsConcurrentSpoof() throws Exception {
        PeerAddressResolver resolver = new PeerAddressResolver(() -> "", () -> false);
        InetAddress bridge = InetAddress.getByName("192.168.10.20");
        InetAddress rogue = InetAddress.getByName("192.168.10.77");

        // Standalone Bridge audio arrives with no prior driver ACK -> accepted and locked.
        assertTrue(resolver.authorizeInboundAudioPeerAt(bridge, 1000L));
        assertEquals(bridge, resolver.resolveUnicastPeerAt(1050L));

        // Rogue host while Bridge stream is active -> rejected.
        assertFalse(resolver.authorizeInboundAudioPeerAt(rogue, 2000L));

        // Loopback is always authorized for on-device integration tests.
        assertTrue(resolver.authorizeInboundAudioPeerAt(InetAddress.getByName("127.0.0.1"), 2100L));
    }
}
