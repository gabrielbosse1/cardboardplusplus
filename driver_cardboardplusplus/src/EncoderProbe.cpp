// FFmpeg-backed encoder probing: every candidate encoder must actually open
// before it is advertised as supported. Failure reasons carry the real
// avcodec/VAAPI error so the bridge UI can show why an option is disabled.
#include "EncoderProbe.h"

#include "DriverLog.h"
#include "DriverSettings.h"

extern "C" {
#include <libavcodec/avcodec.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/pixfmt.h>
}

#include <cstring>

namespace cbpp {

namespace {

std::string av_error_string(int ret) {
    char buf[AV_ERROR_MAX_STRING_SIZE] = {0};
    av_strerror(ret, buf, sizeof(buf));
    return buf;
}

// Opens one encoder with the minimal context a real encode would use.
// Returns true on success; otherwise fills `reason` with the actual failure.
bool TryOpenEncoder(const char* name, std::string& reason) {
    const AVCodec* codec = avcodec_find_encoder_by_name(name);
    if (!codec) {
        reason = "not in this FFmpeg build";
        return false;
    }
    AVCodecContext* ctx = avcodec_alloc_context3(codec);
    if (!ctx) {
        reason = "context allocation failed";
        return false;
    }
    ctx->width = 320;
    ctx->height = 192;  // 16-grid, same alignment rules as a real stream
    ctx->time_base = AVRational{1, 60};
    ctx->framerate = AVRational{60, 1};
    ctx->gop_size = 60;
    ctx->bit_rate = 2000000;

    AVBufferRef* device = nullptr;
    AVBufferRef* frames = nullptr;
    if (std::strcmp(name, "h264_vaapi") == 0) {
        // VAAPI needs a DRM/dri device; absent hardware/driver fails here.
        if (av_hwdevice_ctx_create(&device, AV_HWDEVICE_TYPE_VAAPI, nullptr, nullptr, 0) != 0) {
            reason = "no VAAPI device/driver available";
            avcodec_free_context(&ctx);
            return false;
        }
        ctx->hw_device_ctx = av_buffer_ref(device);
        ctx->pix_fmt = AV_PIX_FMT_VAAPI;
        frames = av_hwframe_ctx_alloc(device);
        if (!frames) {
            reason = "VAAPI hwframe allocation failed";
            avcodec_free_context(&ctx);
            av_buffer_unref(&device);
            return false;
        }
        AVHWFramesContext* fc = reinterpret_cast<AVHWFramesContext*>(frames->data);
        fc->format = AV_PIX_FMT_VAAPI;
        fc->sw_format = AV_PIX_FMT_NV12;
        fc->width = ctx->width;
        fc->height = ctx->height;
        fc->initial_pool_size = 2;
        if (av_hwframe_ctx_init(frames) != 0) {
            reason = "VAAPI hwframe init failed";
            avcodec_free_context(&ctx);
            av_buffer_unref(&frames);
            av_buffer_unref(&device);
            return false;
        }
        ctx->hw_frames_ctx = av_buffer_ref(frames);
    } else {
        ctx->pix_fmt = AV_PIX_FMT_YUV420P;
    }

    const int ret = avcodec_open2(ctx, codec, nullptr);
    const bool ok = ret == 0;
    if (!ok) {
        reason = "init failed: " + av_error_string(ret);
    }
    avcodec_free_context(&ctx);
    if (frames) av_buffer_unref(&frames);
    if (device) av_buffer_unref(&device);
    return ok;
}

}  // namespace

std::vector<EncoderProbeResult> ProbeEncoders() {
    std::vector<EncoderProbeResult> results;
#ifdef _WIN32
    const bool windows = true;
#else
    const bool windows = false;
#endif
    std::vector<const char*> candidates = CandidateEncoders(windows);
    candidates.push_back("libx264");
    results.reserve(candidates.size());
    for (const char* name : candidates) {
        EncoderProbeResult probe;
        probe.name = name;
        probe.supported = TryOpenEncoder(name, probe.reason);
        results.push_back(probe);
        if (probe.supported) {
            DriverLog("encoder probe: %s supported", name);
        } else {
            DriverLog("encoder probe: %s unavailable (%s)", name, probe.reason.c_str());
        }
    }
    return results;
}

void ApplyProbeToSettings(DriverSettings& settings, const std::vector<EncoderProbeResult>& probes) {
    for (const auto& probe : probes) {
        settings.SetOptionSupport("encoder.name", probe.name, probe.supported, probe.reason);
    }
}

}  // namespace cbpp
