package com.google.cardboard.diagnostics;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Supplier;

/**
 * Bounded, privacy-redacted structured diagnostics recorder and JSON exporter.
 * Event recording is gated by an atomic toggle so hot paths incur no allocation
 * when structured event capture is disabled.
 */
public final class DiagnosticsCollector {

    public static final int DEFAULT_MAX_EVENTS = 256;

    public static final class EventEntry {
        public final long monotonicMs;
        public final String subsystem;
        public final String event;
        public final String detail;

        EventEntry(long monotonicMs, String subsystem, String event, String detail) {
            this.monotonicMs = monotonicMs;
            this.subsystem = subsystem;
            this.event = event;
            this.detail = detail;
        }
    }

    private static final DiagnosticsCollector GLOBAL = new DiagnosticsCollector(DEFAULT_MAX_EVENTS);

    public static DiagnosticsCollector getInstance() {
        return GLOBAL;
    }

    private final int maxEvents;
    private final EventEntry[] ring;
    private int writeIndex = 0;
    private int eventCount = 0;
    private long droppedRingEvents = 0;
    private final AtomicBoolean enabled = new AtomicBoolean(false);
    private final Map<String, Supplier<String>> sectionJsonSuppliers = new LinkedHashMap<>();

    public DiagnosticsCollector(int maxEvents) {
        if (maxEvents <= 0) {
            throw new IllegalArgumentException("maxEvents must be positive");
        }
        this.maxEvents = maxEvents;
        this.ring = new EventEntry[maxEvents];
    }

    public void setEnabled(boolean enable) {
        enabled.set(enable);
    }

    public boolean isEnabled() {
        return enabled.get();
    }

    public synchronized void registerSection(String name, Supplier<String> jsonObjectSupplier) {
        if (name == null || jsonObjectSupplier == null) {
            return;
        }
        sectionJsonSuppliers.put(name, jsonObjectSupplier);
    }

    public synchronized void unregisterSection(String name) {
        sectionJsonSuppliers.remove(name);
    }

    public void recordEvent(String subsystem, String event, String detail) {
        if (!enabled.get()) {
            return;
        }
        recordEventAt(monotonicMillis(), subsystem, event, detail);
    }

    public synchronized void recordEventAt(long monotonicMs, String subsystem, String event, String detail) {
        if (!enabled.get()) {
            return;
        }
        String safeSub = DiagnosticsRedactor.redactText(subsystem == null ? "unknown" : subsystem);
        String safeEvt = DiagnosticsRedactor.redactText(event == null ? "event" : event);
        String safeDet = DiagnosticsRedactor.redactText(detail == null ? "" : detail);

        if (eventCount == maxEvents) {
            droppedRingEvents++;
        } else {
            eventCount++;
        }
        ring[writeIndex] = new EventEntry(monotonicMs, safeSub, safeEvt, safeDet);
        writeIndex = (writeIndex + 1) % maxEvents;
    }

    public synchronized List<EventEntry> getRecentEvents() {
        if (eventCount == 0) {
            return Collections.emptyList();
        }
        List<EventEntry> out = new ArrayList<>(eventCount);
        int start = (eventCount == maxEvents) ? writeIndex : 0;
        for (int i = 0; i < eventCount; i++) {
            out.add(ring[(start + i) % maxEvents]);
        }
        return out;
    }

    public synchronized long getEvictedEventCount() {
        return droppedRingEvents;
    }

    public synchronized void clearEvents() {
        writeIndex = 0;
        eventCount = 0;
        droppedRingEvents = 0;
        for (int i = 0; i < maxEvents; i++) {
            ring[i] = null;
        }
    }

    public String exportRedactedJson() {
        Map<String, Supplier<String>> suppliersCopy;
        List<EventEntry> eventsCopy;
        long evicted;
        synchronized (this) {
            suppliersCopy = new LinkedHashMap<>(sectionJsonSuppliers);
            eventsCopy = getRecentEvents();
            evicted = droppedRingEvents;
        }

        StringBuilder sb = new StringBuilder(2048);
        sb.append("{\n");
        sb.append("  \"schemaVersion\": 1,\n");
        sb.append("  \"exportedMonotonicMs\": ").append(monotonicMillis()).append(",\n");
        sb.append("  \"diagnosticsEnabled\": ").append(enabled.get()).append(",\n");
        sb.append("  \"ringCapacity\": ").append(maxEvents).append(",\n");
        sb.append("  \"ringEvictedEvents\": ").append(evicted).append(",\n");
        sb.append("  \"sections\": {");

        int idx = 0;
        for (Map.Entry<String, Supplier<String>> entry : suppliersCopy.entrySet()) {
            if (idx++ > 0) {
                sb.append(",");
            }
            sb.append("\n    \"").append(DiagnosticsRedactor.jsonEscape(entry.getKey())).append("\": ");
            String rawJson;
            try {
                rawJson = entry.getValue().get();
            } catch (RuntimeException ex) {
                rawJson = "{\"error\":\"" + DiagnosticsRedactor.jsonEscape(
                        DiagnosticsRedactor.redactText(ex.getMessage())) + "\"}";
            }
            sb.append(rawJson == null ? "{}" : DiagnosticsRedactor.redactText(rawJson));
        }
        if (idx > 0) {
            sb.append("\n  ");
        }
        sb.append("},\n");

        sb.append("  \"recentEvents\": [");
        for (int i = 0; i < eventsCopy.size(); i++) {
            EventEntry e = eventsCopy.get(i);
            if (i > 0) {
                sb.append(",");
            }
            sb.append("\n    {\"tMs\":").append(e.monotonicMs)
              .append(",\"sub\":\"").append(DiagnosticsRedactor.jsonEscape(e.subsystem)).append("\"")
              .append(",\"event\":\"").append(DiagnosticsRedactor.jsonEscape(e.event)).append("\"")
              .append(",\"detail\":\"").append(DiagnosticsRedactor.jsonEscape(e.detail)).append("\"}");
        }
        if (!eventsCopy.isEmpty()) {
            sb.append("\n  ");
        }
        sb.append("]\n}\n");
        return sb.toString();
    }

    public File exportToFile(File destination) throws IOException {
        File parent = destination.getParentFile();
        if (parent != null && !parent.exists() && !parent.mkdirs() && !parent.exists()) {
            throw new IOException("Unable to create diagnostics directory");
        }
        byte[] bytes = exportRedactedJson().getBytes(StandardCharsets.UTF_8);
        try (FileOutputStream fos = new FileOutputStream(destination, false)) {
            fos.write(bytes);
            fos.getFD().sync();
        }
        return destination;
    }

    private static long monotonicMillis() {
        return System.nanoTime() / 1_000_000L;
    }
}
