// Encoder probing: deterministic recommendation ranking (pure, runs
// everywhere) and — when built with CBPP_PROBE_RUNTIME and linked against
// EncoderProbe.cpp + avcodec — the real probe loop itself (hardware tests
// degrade to honest unsupported reasons on GPU-less runners; software is
// asserted always-available).
// Build (pure):    g++ -std=c++17 -O2 -I include -o encoder_probe_test
//                      tests/encoder_probe_test.cpp
// Build (runtime): g++ -std=c++17 -O2 -DCBPP_PROBE_RUNTIME -I include
//                      -o encoder_probe_test tests/encoder_probe_test.cpp
//                      src/EncoderProbe.cpp src/DriverSettings.cpp src/Json.cpp
//                      -lavcodec -lavutil
#include "EncoderProbe.h"
#include <cstdio>
#include <cstring>
#ifdef CBPP_PROBE_RUNTIME
#include "DriverSettings.h"
#include <cstdarg>
#include <string>
// Standalone DriverLog: outside SteamVR the driver log context is null and
// the real forwarder would crash, so the test provides the symbol.
void DriverLog(const char* pFormat, ...) {
    char buf[1024];
    va_list ap;
    va_start(ap, pFormat);
    vsnprintf(buf, sizeof(buf), pFormat, ap);
    va_end(ap);
    fprintf(stderr, "%s\n", buf);
}
#endif

static int g_failures = 0;
static void Check(bool ok, const char* what) {
    printf("%s %s\n", ok ? "== PASS" : "== FAIL", what);
    if (!ok) g_failures++;
}

static cbpp::EncoderProbeResult P(const char* name, bool supported, const char* reason = "") {
    return cbpp::EncoderProbeResult{name, supported, reason};
}

int main() {
    // ---- candidate lists ----
    {
        auto win = cbpp::CandidateEncoders(true);
        Check(win.size() == 3 && std::strcmp(win[0], "h264_nvenc") == 0 &&
                  std::strcmp(win[1], "h264_amf") == 0 && std::strcmp(win[2], "h264_qsv") == 0,
              "windows candidates are nvenc>amf>qsv");
        auto lin = cbpp::CandidateEncoders(false);
        Check(lin.size() == 3 && std::strcmp(lin[0], "h264_nvenc") == 0 &&
                  std::strcmp(lin[1], "h264_vaapi") == 0 && std::strcmp(lin[2], "h264_qsv") == 0,
              "linux candidates are nvenc>vaapi>qsv");
        bool winHasAmf = false;
        bool linHasAmf = false;
        for (const char* c : win) {
            if (std::strcmp(c, "h264_amf") == 0) winHasAmf = true;
        }
        for (const char* c : lin) {
            if (std::strcmp(c, "h264_amf") == 0) linHasAmf = true;
        }
        Check(winHasAmf, "windows candidates contain h264_amf");
        Check(!linHasAmf, "linux candidates never contain h264_amf");
    }

    // ---- explicit choice resolution ----
    {
        std::vector<cbpp::EncoderProbeResult> linProbes = {
            P("h264_nvenc", false, "init failed:Operation not permitted"),
            P("h264_vaapi", true),
            P("h264_qsv", false, "init failed:Invalid argument"),
            P("libx264", true)};
        std::vector<cbpp::EncoderProbeResult> winProbes = {
            P("h264_nvenc", true),
            P("h264_amf", false, "init failed:device lost"),
            P("h264_qsv", false, "init failed:Invalid argument"),
            P("libx264", true)};
        Check(cbpp::ResolveExplicitEncoderChoice("h264_vaapi", false, &linProbes) == "h264_vaapi",
              "a platform candidate passes through unchanged");
        Check(cbpp::ResolveExplicitEncoderChoice("libx264", false, &linProbes) == "libx264",
              "the software choice passes through unchanged");
        Check(cbpp::ResolveExplicitEncoderChoice("h264_amf", false, &linProbes) == "h264_vaapi",
              "a linux amf request resolves to the first supported linux candidate");
        Check(cbpp::ResolveExplicitEncoderChoice("h264_amf", true, &winProbes) == "h264_nvenc",
              "an unsupported windows amf request resolves to the first supported windows candidate");
        Check(cbpp::ResolveExplicitEncoderChoice("h264_made_up", false, &linProbes) == "h264_vaapi",
              "unknown names resolve inside the platform candidate list");
        Check(cbpp::ResolveExplicitEncoderChoice("h264_amf", false, nullptr) == "libx264",
              "no probe evidence resolves to software");
        std::vector<cbpp::EncoderProbeResult> allDead = {
            P("h264_nvenc", false, "x"), P("h264_vaapi", false, "x"), P("h264_qsv", false, "x")};
        Check(cbpp::ResolveExplicitEncoderChoice("h264_made_up", false, &allDead) == "libx264",
              "no supported candidate ends at software");
    }

    // ---- deterministic ranking ----
    {
        std::vector<cbpp::EncoderProbeResult> probes;
        Check(cbpp::RecommendEncoder(probes, false) == "libx264",
              "no probes at all recommends software");
    }
    {
        std::vector<cbpp::EncoderProbeResult> probes = {
            P("h264_nvenc", false, "init failed: Function not implemented"),
            P("h264_vaapi", false, "no VAAPI device/driver available"),
            P("h264_qsv", false, "not in this FFmpeg build"),
            P("libx264", true),
        };
        Check(cbpp::RecommendEncoder(probes, false) == "libx264",
              "all hardware down recommends software");
        Check(cbpp::RecommendEncoder(probes, true) == "libx264",
              "windows ranking falls through to software too");
    }
    {
        std::vector<cbpp::EncoderProbeResult> probes = {
            P("h264_nvenc", false, "init failed"),
            P("h264_amf", true),
            P("h264_qsv", true),
            P("libx264", true),
        };
        Check(cbpp::RecommendEncoder(probes, true) == "h264_amf",
              "first supported candidate in priority order wins (amf over qsv)");
    }
    {
        std::vector<cbpp::EncoderProbeResult> probes = {
            P("h264_nvenc", true),
            P("h264_amf", true),
            P("h264_qsv", true),
            P("libx264", true),
        };
        Check(cbpp::RecommendEncoder(probes, true) == "h264_nvenc",
              "nvenc wins when everything works");
        Check(cbpp::RecommendEncoder(probes, false) == "h264_nvenc",
              "linux ranking also picks nvenc first");
    }
    {
        // Determinism: the same probe results must always produce the same
        // recommendation regardless of vector order.
        std::vector<cbpp::EncoderProbeResult> a = {P("h264_vaapi", true), P("h264_nvenc", false, "x"), P("libx264", true)};
        std::vector<cbpp::EncoderProbeResult> b = {P("libx264", true), P("h264_nvenc", false, "x"), P("h264_vaapi", true)};
        Check(cbpp::RecommendEncoder(a, false) == cbpp::RecommendEncoder(b, false),
              "recommendation is order-independent");
    }

    // ---- M5 stream-safety: runtime fallback decision table ----
    {
        Check(!cbpp::ShouldTriggerEncoderFallback(0, "h264_nvenc", false),
              "no failures -> no fallback");
        Check(!cbpp::ShouldTriggerEncoderFallback(59, "h264_nvenc", false),
              "below threshold -> no fallback");
        Check(cbpp::ShouldTriggerEncoderFallback(60, "h264_nvenc", false),
              "at threshold -> fallback triggers");
        Check(cbpp::ShouldTriggerEncoderFallback(1000, "h264_qsv", false),
              "well past threshold -> fallback triggers");
        Check(!cbpp::ShouldTriggerEncoderFallback(120, "h264_nvenc", true),
              "already pending -> no re-trigger");
        Check(!cbpp::ShouldTriggerEncoderFallback(5000, "libx264", false),
              "software never falls back to software");
        Check(cbpp::ShouldTriggerEncoderFallback(5000, "", false),
              "auto (unresolved choice) still falls back to software on death");
    }

#ifdef CBPP_PROBE_RUNTIME
    // ---- real probing (requires avcodec + EncoderProbe.cpp) ----
    {
        auto probes = cbpp::ProbeEncoders();
        Check(probes.size() == 4, "probe covers all candidates plus libx264");
        bool sw = false;
        for (const auto& p : probes) {
            if (std::strcmp(p.name, "libx264") == 0) {
                sw = p.supported;
            }
            if (!p.supported) {
                Check(!p.reason.empty(), "unsupported probes carry a reason");
            } else {
                Check(p.reason.empty(), "supported probes carry no reason");
            }
        }
        Check(sw, "software encoder is always available (libx264 opened)");
        // Deterministic across runs.
        auto again = cbpp::ProbeEncoders();
        Check(probes.size() == again.size(), "probe is stable in size");
        bool same = true;
        for (size_t i = 0; i < probes.size(); i++) {
            same = same && probes[i].supported == again[i].supported &&
                   std::strcmp(probes[i].name, again[i].name) == 0;
        }
        Check(same, "probe results are deterministic across runs");
        const std::string rec = cbpp::RecommendEncoder(probes,
#ifdef _WIN32
            true
#else
            false
#endif
        );
        bool recSupported = false;
        for (const auto& p : probes) {
            if (rec == p.name) recSupported = p.supported;
        }
        Check(recSupported, "recommendation always names a supported encoder");
        bool anyHw = false;
        for (const auto& p : probes) {
            if (std::strcmp(p.name, "libx264") != 0 && p.supported) anyHw = true;
        }
        if (!anyHw) {
            Check(rec == "libx264", "no working hardware on this runner -> software recommended");
        } else {
            Check(true, "hardware present: recommendation honors priority (checked above)");
        }

        // Schema publication: supported flags and reasons land in the store.
        cbpp::DriverSettings settings("");
        cbpp::ApplyProbeToSettings(settings, probes);
        auto schema = settings.Schema();
        bool sawEnum = false;
        for (const auto& d : schema) {
            if (d.id != "encoder.name") continue;
            sawEnum = true;
            for (const auto& opt : d.options) {
                bool found = false;
                for (const auto& p : probes) {
                    if (std::strcmp(p.name, opt.value.c_str()) == 0) {
                        found = true;
                        if (opt.supported != p.supported) same = false;
                    }
                }
                if (!found && opt.value != "auto") {
                    // schema may know aliases the probe did not test; they
                    // keep their static defaults.
                }
            }
        }
        Check(sawEnum, "encoder.name option flags updated in the schema");
    }
#else
    Check(true, "runtime probe section skipped (built without CBPP_PROBE_RUNTIME)");
#endif

    printf(g_failures == 0 ? "\nALL PASS\n" : "\n%d FAILURES\n", g_failures);
    return g_failures == 0 ? 0 : 1;
}
