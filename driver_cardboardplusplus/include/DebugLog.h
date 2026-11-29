#pragma once
#include <atomic>
#include <cstdarg>
#include <cstdio>
#include <cstring>
#include "openvr_driver.h"
#include "Platform.h"
// Gated verbose logging; enabled in debug builds and in release only via CARDBOARD_DEBUG=1
// or the driver-owned debug.log_level setting (set_runtime_verbose).
namespace cbpp_debug {
// Runtime override driven by the settings system (debug.log_level = verbose).
inline std::atomic<bool>& runtime_verbose() {
    static std::atomic<bool> v{false};
    return v;
}
// Applies the settings-system log level at runtime.
inline void set_runtime_verbose(bool on) { runtime_verbose().store(on, std::memory_order_relaxed); }
// Reads CARDBOARD_DEBUG once per process in release; always true in debug builds.
inline bool debug_enabled() {
#ifdef NDEBUG
    static const bool envEnabled = cbpp::PlatformDebugEnv();
    return envEnabled || runtime_verbose().load(std::memory_order_relaxed);
#else
    return true;
#endif
}
// Formats with a tag header and writes to VRDriverLog; backing routine for the DebugLog macros below.
inline void log_msg(const char* tag, const char* pFormat, ...) {
    char buffer[2048];
    va_list args;
    va_start(args, pFormat);
    vsnprintf(buffer, sizeof(buffer), pFormat, args);
    va_end(args);
    char tagged[2100];
    snprintf(tagged, sizeof(tagged), "[%s] %s\n", tag, buffer);
    if (vr::VRDriverLog())
        vr::VRDriverLog()->Log(tagged);
    else
        cbpp::PlatformLogStderr(tagged);
}
}
// Public macros: DebugLog/Throttle respect the gate, Warn/Error always emit; Throttle logs 1 in N calls per call-site.
#define DebugLog(...) \
    do { if (cbpp_debug::debug_enabled()) cbpp_debug::log_msg("DEBUG", __VA_ARGS__); } while(0)
#define DebugLogWarn(...) \
    do { cbpp_debug::log_msg("WARN", __VA_ARGS__); } while(0)
#define DebugLogError(...) \
    do { cbpp_debug::log_msg("ERROR", __VA_ARGS__); } while(0)
#define DebugLogThrottle(interval, ...) \
    do { \
        static unsigned long _dbg_cnt = 0; \
        _dbg_cnt++; \
        if (cbpp_debug::debug_enabled() && (_dbg_cnt % (interval) == 1)) \
            cbpp_debug::log_msg("DEBUG", __VA_ARGS__); \
    } while(0)
