// Runtime encoder capability probing: candidates, deterministic
// recommendation, and the schema hand-off. The pure decision logic lives in
// this header (testable without FFmpeg); the real probing (actual
// avcodec opens, no GPU-name guessing) lives in EncoderProbe.cpp.
#pragma once

#include <cstring>
#include <string>
#include <vector>

namespace cbpp {

class DriverSettings;

struct EncoderProbeResult {
    const char* name;    // FFmpeg encoder id (h264_nvenc, h264_amf, ...)
    bool supported;
    std::string reason;  // "" when supported; the real failure, otherwise
};

// Probe candidates in recommendation-priority order for the platform.
// Windows: NVENC > AMF > QSV. Linux: NVENC > VAAPI > QSV. The software
// encoder is appended by ProbeEncoders and never needs a candidate slot:
// it is the fallback of last resort, not a preference.
inline std::vector<const char*> CandidateEncoders(bool windows) {
    if (windows) {
        return {"h264_nvenc", "h264_amf", "h264_qsv"};
    }
    return {"h264_nvenc", "h264_vaapi", "h264_qsv"};
}

// Pure stream-safety policy: after how many consecutive encoder-stage
// failures should the runtime hardware->software fallback trigger, given the
// current encoder choice? Software never "falls back" to itself; any working
// hardware choice does at kEncoderFallbackStreak failures. Fault-injection
// tests exercise the decision table; the encode loop just feeds it.
constexpr unsigned kEncoderFallbackStreak = 60;
inline bool ShouldTriggerEncoderFallback(unsigned consecutive_failures,
                                         const std::string& encoder_choice,
                                         bool fallback_already_pending) {
    if (fallback_already_pending) return false;
    if (encoder_choice == "libx264") return false;
    return consecutive_failures >= kEncoderFallbackStreak;
}

// Pure deterministic recommendation: the first supported hardware candidate
// in candidate order, else libx264. The decision input is the probe result
// (did the encoder actually open?), never a GPU name or vendor string.
inline std::string RecommendEncoder(const std::vector<EncoderProbeResult>& probes, bool windows) {
    const auto candidates = CandidateEncoders(windows);
    for (const char* candidate : candidates) {
        for (const auto& probe : probes) {
            if (std::strcmp(probe.name, candidate) == 0 && probe.supported) {
                return candidate;
            }
        }
    }
    return "libx264";
}

// Resolves an explicit encoder request against the platform candidate list
// and the probe evidence. A request passes through only when it is a platform
// candidate (or libx264) AND the probe opened it; anything else — another
// platform's name, a stale persisted value, an unknown id, a candidate the
// probe could not open — resolves to the first probe-supported platform
// candidate, or libx264 when none opened or no probe evidence exists, so the
// stream ends on a working encoder instead of a codec this platform can never
// open. Settings validation already refuses probe-unsupported values; this is
// the same evidence applied where stale values could bypass it. Pure.
inline std::string ResolveExplicitEncoderChoice(
    const std::string& requested, bool windows,
    const std::vector<EncoderProbeResult>* probes) {
    const auto candidates = CandidateEncoders(windows);
    auto in_list = [&](const std::string& n) {
        if (n == "libx264") return true;
        for (const char* c : candidates) {
            if (n == c) return true;
        }
        return false;
    };
    auto probe_supported = [&](const char* n) {
        if (!probes) return true;  // no evidence: settings validation governs
        for (const auto& p : *probes) {
            if (std::strcmp(p.name, n) == 0) return p.supported;
        }
        return true;  // never probed: not the resolver's call
    };
    if (in_list(requested) && probe_supported(requested.c_str())) return requested;
    if (probes) {
        for (const char* candidate : candidates) {
            for (const auto& probe : *probes) {
                if (std::strcmp(probe.name, candidate) == 0 && probe.supported) {
                    return candidate;
                }
            }
        }
    }
    return "libx264";
}

// Real probing via libavcodec: every candidate must actually initialize
// (find -> alloc -> open with a minimal YUV420P context; VAAPI additionally
// builds a hwdevice + hwframes). A codec that exists in the FFmpeg build but
// fails to initialize reports unsupported with the exact error. Never
// throws; always includes libx264.
std::vector<EncoderProbeResult> ProbeEncoders();

// Publishes probe results into the settings schema: encoder.name options get
// their supported flags and reasons, so get_capabilities reflects reality.
void ApplyProbeToSettings(DriverSettings& settings, const std::vector<EncoderProbeResult>& probes);

}  // namespace cbpp
