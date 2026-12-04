#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <functional>
#include <mutex>
#include <netinet/in.h>
#include <string>
#include <thread>
#include <vector>

#include "H264FrameReassembler.h"

class VideoReceiver {
public:
    static constexpr size_t kMaxFrameSize = cardboard::H264FrameReassembler::kMaxFrameSize;
    static constexpr size_t kMaxQueueSize = 4;
    static constexpr int kControlPort = 42070;

    struct StatsSnapshot {
        uint64_t datagrams_received = 0;
        uint64_t bytes_received = 0;
        uint64_t frames_completed = 0;
        uint64_t keyframes_completed = 0;
        uint64_t incomplete_frames_dropped = 0;
        uint64_t corrupt_headers_dropped = 0;
        uint64_t dependent_pframes_skipped = 0;
        uint64_t queue_evictions = 0;
        uint64_t keyframe_requests_sent = 0;
    };

    VideoReceiver(int port = 42069, int control_port = kControlPort);
    ~VideoReceiver();

    void Start();
    void Stop();

    bool PopFrame(std::vector<uint8_t>& out_frame, bool* out_is_keyframe = nullptr);

    // Marks GOP state dirty from another thread so ReceiveLoop drops P-frames
    // until a fresh IDR arrives and sends KEYFRAME_REQ.
    void RequireKeyframeSync();

    // Explicitly requests an IDR keyframe from the most recently observed video sender.
    void RequestKeyframeNow();

    int GetFps();
    float GetBandwidthMbps();
    StatsSnapshot GetStatsSnapshot() const;
    std::string GetLastSenderIp() const;

private:
    void ReceiveLoop();
    void EnqueueCompletedFrame(std::vector<uint8_t>&& frame, bool is_keyframe);
    void RequestKeyframe(const sockaddr_in& sender_addr, bool force = false);

    int port_;
    int control_port_;
    std::atomic<int> sock_fd_{-1};
    std::atomic<bool> running_{false};
    std::atomic<bool> require_keyframe_sync_{false};
    std::thread recv_thread_;

    std::deque<std::vector<uint8_t>> frame_queue_;
    std::deque<bool> keyframe_flags_;
    mutable std::mutex queue_mutex_;
    std::condition_variable queue_cv_;

    cardboard::H264FrameReassembler reassembler_;

    mutable std::mutex sender_mutex_;
    sockaddr_in last_sender_addr_{};
    bool has_sender_addr_{false};
    std::chrono::steady_clock::time_point last_kf_req_{};

    std::atomic<int> frame_count_{0};
    std::atomic<long> byte_count_{0};
    std::atomic<uint64_t> total_bytes_received_{0};
    std::atomic<uint64_t> datagrams_received_{0};
    std::atomic<uint64_t> frames_completed_{0};
    std::atomic<uint64_t> keyframes_completed_{0};
    std::atomic<uint64_t> incomplete_frames_dropped_{0};
    std::atomic<uint64_t> corrupt_headers_dropped_{0};
    std::atomic<uint64_t> dependent_pframes_skipped_{0};
    std::atomic<uint64_t> queue_evictions_{0};
    std::atomic<uint64_t> keyframe_requests_sent_{0};

    std::chrono::steady_clock::time_point last_fps_time_;
    std::chrono::steady_clock::time_point last_bw_time_;
    int current_fps_{0};
    float current_mbps_{0.0f};
};
