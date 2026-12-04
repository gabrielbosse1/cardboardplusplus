package com.google.cardboard.diagnostics;

import static org.junit.Assert.*;

import java.io.File;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/**
 * Verifies PII redaction, bounded diagnostic ring-buffer eviction, disabled
 * no-op behavior, and monotonic percentile tracking.
 */
public class DiagnosticsAndLatencyTest {

    @Rule
    public final TemporaryFolder tmpFolder = new TemporaryFolder();

    @Test
    public void redactorScrubsIpsMacsAndUserPaths() throws Exception {
        assertEquals("<loopback>",
                DiagnosticsRedactor.classifyAddress(InetAddress.getByName("127.0.0.1")));
        assertEquals("<lan-private>",
                DiagnosticsRedactor.classifyAddress(InetAddress.getByName("192.168.1.42")));
        assertEquals("<lan-private>",
                DiagnosticsRedactor.classifyAddress(InetAddress.getByName("10.20.30.40")));
        assertEquals("<subnet-broadcast>",
                DiagnosticsRedactor.classifyAddress(InetAddress.getByName("192.168.1.255")));
        assertEquals("<redacted-ip>",
                DiagnosticsRedactor.classifyAddress(InetAddress.getByName("8.8.8.8")));

        String raw = "Peer 192.168.1.42 public 8.8.8.8 mac AA:BB:CC:DD:EE:FF file /storage/emulated/0/DCIM/test.jpg";
        String scrubbed = DiagnosticsRedactor.redactText(raw);
        assertFalse(scrubbed.contains("192.168.1.42"));
        assertFalse(scrubbed.contains("8.8.8.8"));
        assertFalse(scrubbed.contains("AA:BB:CC:DD:EE:FF"));
        assertFalse(scrubbed.contains("/storage/emulated/0"));
        assertTrue(scrubbed.contains("<lan-private>"));
        assertTrue(scrubbed.contains("<redacted-ip>"));
        assertTrue(scrubbed.contains("<redacted-mac>"));
        assertTrue(scrubbed.contains("<app-path>"));
    }

    @Test
    public void collectorEnforcesBoundedRingBufferAndDisabledFastPath() throws Exception {
        DiagnosticsCollector collector = new DiagnosticsCollector(8);
        collector.setEnabled(false);
        collector.recordEvent("video", "ignored", "192.168.0.5");
        assertEquals(0, collector.getRecentEvents().size());

        collector.setEnabled(true);
        for (int i = 0; i < 25; i++) {
            collector.recordEvent("audio", "pkt_" + i, "from 192.168.1." + i);
        }
        assertEquals(8, collector.getRecentEvents().size());
        assertEquals(17L, collector.getEvictedEventCount());

        collector.registerSection("sample", () -> "{\"ok\":true}");
        File out = tmpFolder.newFile("diag.json");
        collector.exportToFile(out);
        String json = new String(Files.readAllBytes(out.toPath()), StandardCharsets.UTF_8);
        assertTrue(json.contains("\"schemaVersion\": 1"));
        assertTrue(json.contains("\"sample\": {\"ok\":true}"));
        assertTrue(json.contains("\"ringEvictedEvents\": 17"));
        assertFalse("Raw IPv4 must never leak into exported diagnostics",
                json.contains("192.168.1."));
    }

    @Test
    public void rollingLatencyTrackerComputesPercentilesAcrossWraparound() {
        RollingLatencyTracker tracker = new RollingLatencyTracker(16);
        for (int i = 1; i <= 32; i++) {
            tracker.recordUs(i * 100L);
        }
        RollingLatencyTracker.Snapshot snap = tracker.snapshot();
        assertEquals(32L, snap.totalSamples);
        assertEquals(16, snap.windowSamples);
        assertEquals(3200L, snap.lastUs);
        assertEquals(3200L, snap.maxUs);
        assertTrue(snap.p50Us >= 2400L && snap.p50Us <= 2500L);
        assertTrue(snap.p95Us >= 3100L && snap.p95Us <= 3200L);
    }
}
