package com.google.cardboard.diagnostics;

import java.net.Inet4Address;
import java.net.Inet6Address;
import java.net.InetAddress;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Redacts personal and network identifiers from diagnostic strings and exports.
 * Raw IP addresses, MAC addresses, and user filesystem paths are replaced with
 * privacy-safe classification tokens.
 */
public final class DiagnosticsRedactor {

    private static final Pattern MAC_PATTERN = Pattern.compile(
            "(?i)\\b(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}\\b");

    private static final Pattern IPV4_PATTERN = Pattern.compile(
            "\\b(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)"
            + "\\.(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)"
            + "\\.(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)"
            + "\\.(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)\\b");

    private static final Pattern IPV6_PATTERN = Pattern.compile(
            "(?i)(?:\\b[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){2,7}\\b|::1\\b|fe80:[0-9a-f:]+)");

    private static final Pattern USER_PATH_PATTERN = Pattern.compile(
            "(?:/storage/emulated/\\d+|/data/user/\\d+/[^/\\s\"']+|/Users/[^/\\s\"']+|/home/[^/\\s\"']+)");

    private DiagnosticsRedactor() {}

    /** Classifies an InetAddress without exposing the raw host address. */
    public static String classifyAddress(InetAddress address) {
        if (address == null) {
            return "none";
        }
        if (address.isLoopbackAddress()) {
            return address instanceof Inet6Address ? "<loopback-v6>" : "<loopback>";
        }
        if (address instanceof Inet4Address) {
            byte[] b = address.getAddress();
            int b0 = b[0] & 0xFF;
            int b1 = b[1] & 0xFF;
            int b3 = b[3] & 0xFF;
            if (b0 == 255 && b1 == 255 && (b[2] & 0xFF) == 255 && b3 == 255) {
                return "<global-broadcast>";
            }
            if (b3 == 255) {
                return "<subnet-broadcast>";
            }
            if (b0 == 10
                    || (b0 == 172 && b1 >= 16 && b1 <= 31)
                    || (b0 == 192 && b1 == 168)) {
                return "<lan-private>";
            }
            if (b0 == 169 && b1 == 254) {
                return "<link-local>";
            }
            return "<redacted-ip>";
        }
        if (address instanceof Inet6Address) {
            return "<redacted-ipv6>";
        }
        return "<redacted-addr>";
    }

    /** Scrubs IPv4, IPv6, MAC addresses, and user paths from free-form text. */
    public static String redactText(String input) {
        if (input == null || input.isEmpty()) {
            return "";
        }
        String out = MAC_PATTERN.matcher(input).replaceAll("<redacted-mac>");
        out = USER_PATH_PATTERN.matcher(out).replaceAll("<app-path>");

        Matcher m4 = IPV4_PATTERN.matcher(out);
        StringBuffer sb = new StringBuffer(out.length());
        while (m4.find()) {
            int o0 = Integer.parseInt(m4.group(1));
            int o1 = Integer.parseInt(m4.group(2));
            int o2 = Integer.parseInt(m4.group(3));
            int o3 = Integer.parseInt(m4.group(4));
            String token;
            if (o0 == 127) {
                token = "<loopback>";
            } else if (o0 == 255 && o1 == 255 && o2 == 255 && o3 == 255) {
                token = "<global-broadcast>";
            } else if (o3 == 255 && (o0 == 10 || o0 == 172 || o0 == 192)) {
                token = "<subnet-broadcast>";
            } else if (o0 == 10
                    || (o0 == 172 && o1 >= 16 && o1 <= 31)
                    || (o0 == 192 && o1 == 168)) {
                token = "<lan-private>";
            } else {
                token = "<redacted-ip>";
            }
            m4.appendReplacement(sb, Matcher.quoteReplacement(token));
        }
        m4.appendTail(sb);

        out = IPV6_PATTERN.matcher(sb.toString()).replaceAll("<redacted-ipv6>");
        return out;
    }

    /** Escapes a pre-redacted string for safe JSON string literal embedding. */
    public static String jsonEscape(String value) {
        if (value == null) {
            return "";
        }
        StringBuilder sb = new StringBuilder(value.length() + 8);
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            switch (c) {
                case '"':
                    sb.append("\\\"");
                    break;
                case '\\':
                    sb.append("\\\\");
                    break;
                case '\n':
                    sb.append("\\n");
                    break;
                case '\r':
                    sb.append("\\r");
                    break;
                case '\t':
                    sb.append("\\t");
                    break;
                default:
                    if (c < 0x20) {
                        sb.append(String.format("\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
                    break;
            }
        }
        return sb.toString();
    }
}
