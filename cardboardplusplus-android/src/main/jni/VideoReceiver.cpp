#include "VideoReceiver.h"

#include <arpa/inet.h>
#include <cerrno>
#include <cstring>
#include <sys/socket.h>
#include <unistd.h>

#ifdef __ANDROID__
#include <android/log.h>
#define VR_LOGI(...) __android_log_print(ANDROID_LOG_INFO, "VideoReceiver", __VA_ARGS__)
#define VR_LOGE(...) __android_log_print(ANDROID_LOG_ERROR, "VideoReceiver", __VA_ARGS__)
#else
#include <cstdio>
#define VR_LOGI(...) do { (void)0; } while (0)
#define VR_LOGE(...) do { fprintf(stderr, "[VideoReceiver] " __VA_ARGS__); fprintf(stderr, "\n"); } while (0)
#endif

namespace {

uint64_t MonotonicNs() {
    const auto now = std::chrono::steady_clock::now().time_since_epoch();
    return static_cast<uint64_t>(
        std::chrono::duration_cast<std::chrono::nanoseconds>(now).count());
}

}  // namespace

VideoReceiver::VideoReceiver(int port, int control_port)
    : port_(port), control_port_(control_port) {
    const auto now = std::chrono::steady_clock::now();
    last_fps_time_ = now;
    last_bw_time_ = now;
}

VideoReceiver::~VideoReceiver() {
    Stop();
}

void VideoReceiver::Start() {
    if (running_.exchange(true)) {
        return;
    }

    const int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        VR_LOGE("Failed to create UDP socket: errno=%d", errno);
        running_ = false;
        return;
    }

    int reuse = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));

    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_port = htons(static_cast<uint16_t>(port_));
    addr.sin_addr.s_addr = INADDR_ANY;

    if (bind(fd, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)) < 0) {
        VR_LOGE("Failed to bind UDP socket on port %d: errno=%d", port_, errno);
        close(fd);
        running_ = false;
        return;
    }

    int rcvbuf = 4 * 1024 * 1024;
    setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof(rcvbuf));

    struct timeval tv;
    tv.tv_sec = 0;
    tv.tv_usec = 100000;  // 100 ms poll interval for assembly timeout checks and shutdown.
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));

    {
        std::lock_guard<std::mutex> lock(queue_mutex_);
        frame_queue_.clear();
        keyframe_flags_.clear();
    }

    sock_fd_.store(fd);
    recv_thread_ = std::thread(&VideoReceiver::ReceiveLoop, this);
    VR_LOGI("Started UDP video receiver on port %d", port_);
}

void VideoReceiver::Stop() {
    if (!running_.exchange(false)) {
        return;
    }

    const int fd = sock_fd_.exchange(-1);
    if (fd >= 0) {
        shutdown(fd, SHUT_RDWR);
        close(fd);
    }

    queue_cv_.notify_all();

    if (recv_thread_.joinable()) {
        recv_thread_.join();
    }

    {
        std::lock_guard<std::mutex> lock(queue_mutex_);
        frame_queue_.clear();
        keyframe_flags_.clear();
    }
    VR_LOGI("Stopped UDP video receiver");
}

void VideoReceiver::RequireKeyframeSync() {
    require_keyframe_sync_.store(true, std::memory_order_release);
    RequestKeyframeNow();
}

void VideoReceiver::RequestKeyframeNow() {
    sockaddr_in target{};
    {
        std::lock_guard<std::mutex> lock(sender_mutex_);
        if (!has_sender_addr_) {
            return;
        }
        target = last_sender_addr_;
    }
    RequestKeyframe(target, true);
}

void VideoReceiver::RequestKeyframe(const sockaddr_in& sender_addr, bool force) {
    const int fd = sock_fd_.load();
    if (fd < 0 || sender_addr.sin_addr.s_addr == 0) {
        return;
    }

    const auto now = std::chrono::steady_clock::now();
    {
        std::lock_guard<std::mutex> lock(sender_mutex_);
        const auto min_gap = force ? std::chrono::milliseconds(50) : std::chrono::milliseconds(200);
        if (last_kf_req_.time_since_epoch().count() != 0 && (now - last_kf_req_) < min_gap) {
            return;
        }
        last_kf_req_ = now;
    }

    sockaddr_in ctrl = sender_addr;
    ctrl.sin_port = htons(static_cast<uint16_t>(control_port_));
    static constexpr char kMsg[] = "KEYFRAME_REQ";
    if (sendto(fd, kMsg, sizeof(kMsg) - 1, 0,
               reinterpret_cast<const sockaddr*>(&ctrl), sizeof(ctrl)) >= 0) {
        keyframe_requests_sent_.fetch_add(1, std::memory_order_relaxed);
    }
}

void VideoReceiver::EnqueueCompletedFrame(std::vector<uint8_t>&& frame, bool is_keyframe) {
    bool dropped_reference_frame = false;
    {
        std::lock_guard<std::mutex> lock(queue_mutex_);
        if (is_keyframe && !frame_queue_.empty()) {
            // A fresh IDR supersedes any queued stale frames.
            queue_evictions_.fetch_add(frame_queue_.size(), std::memory_order_relaxed);
            frame_queue_.clear();
            keyframe_flags_.clear();
        } else if (frame_queue_.size() >= kMaxQueueSize) {
            // Queue is full on a non-keyframe: drop stale frames and require a fresh
            // IDR so dependent P-frames do not decode against an evicted reference.
            queue_evictions_.fetch_add(frame_queue_.size() + 1, std::memory_order_relaxed);
            frame_queue_.clear();
            keyframe_flags_.clear();
            dropped_reference_frame = true;
        }

        if (!dropped_reference_frame) {
            frame_queue_.push_back(std::move(frame));
            keyframe_flags_.push_back(is_keyframe);
            frame_count_.fetch_add(1, std::memory_order_relaxed);
        }
    }

    if (dropped_reference_frame) {
        reassembler_.RequireKeyframe();
    } else {
        queue_cv_.notify_one();
    }
}

void VideoReceiver::ReceiveLoop() {
    std::vector<uint8_t> pkt_buf(65536);

    sockaddr_in current_sender{};
    reassembler_.Reset();
    reassembler_.SetCallbacks(
        [this](std::vector<uint8_t>&& access_unit, bool is_keyframe) {
            EnqueueCompletedFrame(std::move(access_unit), is_keyframe);
        },
        [this, &current_sender]() {
            if (current_sender.sin_addr.s_addr != 0) {
                RequestKeyframe(current_sender, false);
            }
        });

    auto sync_stats = [this]() {
        const auto& s = reassembler_.GetStats();
        datagrams_received_.store(s.datagrams_received, std::memory_order_relaxed);
        frames_completed_.store(s.frames_completed, std::memory_order_relaxed);
        keyframes_completed_.store(s.keyframes_completed, std::memory_order_relaxed);
        incomplete_frames_dropped_.store(s.incomplete_frames_dropped, std::memory_order_relaxed);
        corrupt_headers_dropped_.store(
            s.corrupt_headers_dropped + s.oversize_frames_dropped,
            std::memory_order_relaxed);
        dependent_pframes_skipped_.store(s.dependent_pframes_skipped, std::memory_order_relaxed);
    };

    while (running_.load(std::memory_order_relaxed)) {
        const int fd = sock_fd_.load(std::memory_order_relaxed);
        if (fd < 0) {
            break;
        }

        sockaddr_in sender_addr{};
        socklen_t sender_len = sizeof(sender_addr);
        const ssize_t bytes = recvfrom(fd, pkt_buf.data(), pkt_buf.size(), 0,
                                       reinterpret_cast<struct sockaddr*>(&sender_addr), &sender_len);
        const uint64_t now_ns = MonotonicNs();
        if (require_keyframe_sync_.exchange(false, std::memory_order_acq_rel)) {
            reassembler_.RequireKeyframe();
        }

        if (bytes < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK) {
                reassembler_.CheckTimeout(now_ns);
                sync_stats();
                continue;
            }
            if (running_.load(std::memory_order_relaxed)) {
                VR_LOGE("recvfrom error: errno=%d", errno);
            }
            break;
        }

        if (bytes == 0) {
            continue;
        }

        current_sender = sender_addr;
        {
            std::lock_guard<std::mutex> lock(sender_mutex_);
            last_sender_addr_ = sender_addr;
            has_sender_addr_ = true;
        }

        byte_count_.fetch_add(static_cast<long>(bytes), std::memory_order_relaxed);
        total_bytes_received_.fetch_add(static_cast<uint64_t>(bytes), std::memory_order_relaxed);

        reassembler_.IngestDatagram(pkt_buf.data(), static_cast<size_t>(bytes), now_ns);
        sync_stats();
    }
}

bool VideoReceiver::PopFrame(std::vector<uint8_t>& out_frame, bool* out_is_keyframe) {
    std::unique_lock<std::mutex> lock(queue_mutex_);
    queue_cv_.wait_for(lock, std::chrono::milliseconds(100), [this]() {
        return !frame_queue_.empty() || !running_.load(std::memory_order_relaxed);
    });

    if (frame_queue_.empty()) {
        return false;
    }

    out_frame = std::move(frame_queue_.front());
    frame_queue_.pop_front();
    bool is_kf = false;
    if (!keyframe_flags_.empty()) {
        is_kf = keyframe_flags_.front();
        keyframe_flags_.pop_front();
    }
    if (out_is_keyframe != nullptr) {
        *out_is_keyframe = is_kf;
    }
    return true;
}

int VideoReceiver::GetFps() {
    const auto now = std::chrono::steady_clock::now();
    const float elapsed = std::chrono::duration<float>(now - last_fps_time_).count();
    if (elapsed >= 1.0f) {
        current_fps_ = static_cast<int>(frame_count_.exchange(0) / elapsed);
        last_fps_time_ = now;
    }
    return current_fps_;
}

float VideoReceiver::GetBandwidthMbps() {
    const auto now = std::chrono::steady_clock::now();
    const float elapsed = std::chrono::duration<float>(now - last_bw_time_).count();
    if (elapsed >= 1.0f) {
        const long bytes = byte_count_.exchange(0);
        current_mbps_ = (bytes * 8.0f) / (elapsed * 1000000.0f);
        last_bw_time_ = now;
    }
    return current_mbps_;
}

VideoReceiver::StatsSnapshot VideoReceiver::GetStatsSnapshot() const {
    StatsSnapshot snap{};
    snap.datagrams_received = datagrams_received_.load(std::memory_order_relaxed);
    snap.bytes_received = total_bytes_received_.load(std::memory_order_relaxed);
    snap.frames_completed = frames_completed_.load(std::memory_order_relaxed);
    snap.keyframes_completed = keyframes_completed_.load(std::memory_order_relaxed);
    snap.incomplete_frames_dropped = incomplete_frames_dropped_.load(std::memory_order_relaxed);
    snap.corrupt_headers_dropped = corrupt_headers_dropped_.load(std::memory_order_relaxed);
    snap.dependent_pframes_skipped = dependent_pframes_skipped_.load(std::memory_order_relaxed);
    snap.queue_evictions = queue_evictions_.load(std::memory_order_relaxed);
    snap.keyframe_requests_sent = keyframe_requests_sent_.load(std::memory_order_relaxed);
    return snap;
}

std::string VideoReceiver::GetLastSenderIp() const {
    std::lock_guard<std::mutex> lock(sender_mutex_);
    if (!has_sender_addr_ || last_sender_addr_.sin_addr.s_addr == 0) {
        return "";
    }
    char buf[INET_ADDRSTRLEN] = {0};
    if (inet_ntop(AF_INET, &last_sender_addr_.sin_addr, buf, sizeof(buf)) == nullptr) {
        return "";
    }
    return std::string(buf);
}
