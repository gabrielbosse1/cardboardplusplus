#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <functional>
#include <vector>

namespace cardboard {

// Reassembles length-prefixed Annex-B H.264 access units ([4B BE len][AU])
// fragmented across UDP datagrams of up to 1400 bytes by SendFramedUdp, while
// enforcing complete-AU delivery and GOP reference recovery after packet loss.
class H264FrameReassembler {
public:
    static constexpr size_t kMaxFrameSize = 4 * 1024 * 1024;
    static constexpr size_t kSenderMaxDatagram = 1400;
    static constexpr uint64_t kFrameAssemblyTimeoutNs = 120000000ULL; // 120 ms

    struct Stats {
        uint64_t datagrams_received = 0;
        uint64_t frames_completed = 0;
        uint64_t keyframes_completed = 0;
        uint64_t incomplete_frames_dropped = 0;
        uint64_t corrupt_headers_dropped = 0;
        uint64_t oversize_frames_dropped = 0;
        uint64_t dependent_pframes_skipped = 0;
        uint64_t timeout_frames_dropped = 0;
        uint64_t keyframe_requests_triggered = 0;
    };

    using FrameCallback = std::function<void(std::vector<uint8_t>&& access_unit, bool is_keyframe)>;
    using KeyframeRequestCallback = std::function<void()>;

    H264FrameReassembler(FrameCallback on_frame = nullptr,
                         KeyframeRequestCallback on_keyframe_needed = nullptr)
        : on_frame_(std::move(on_frame)),
          on_keyframe_needed_(std::move(on_keyframe_needed)) {
        in_progress_.reserve(65536);
    }

    void SetCallbacks(FrameCallback on_frame, KeyframeRequestCallback on_keyframe_needed) {
        on_frame_ = std::move(on_frame);
        on_keyframe_needed_ = std::move(on_keyframe_needed);
    }

    void Reset() {
        in_progress_.clear();
        expected_payload_len_ = 0;
        started_chunked_1400_ = false;
        assembly_started_ns_ = 0;
        parameter_sets_seen_ = false;
        awaiting_keyframe_ = true;
    }

    // Marks the decoder GOP state dirty (for example when an external bounded
    // queue drops an already-reassembled frame), requiring an IDR before P-frames.
    void RequireKeyframe() {
        awaiting_keyframe_ = true;
        RequestKeyframe();
    }

    void CheckTimeout(uint64_t now_ns) {
        if (!in_progress_.empty() && assembly_started_ns_ > 0 &&
            now_ns > assembly_started_ns_ &&
            (now_ns - assembly_started_ns_) >= kFrameAssemblyTimeoutNs) {
            DropInProgressAsTimeout();
        }
    }

    // Processes one UDP datagram received on port 42069.
    void IngestDatagram(const uint8_t* data, size_t len, uint64_t now_ns = 0) {
        if (data == nullptr || len == 0) {
            return;
        }
        stats_.datagrams_received++;

        CheckTimeout(now_ns);

        // If an assembly is in progress, detect whether mid-frame loss occurred
        // and `data` is actually the first datagram of a subsequent frame.
        if (expected_payload_len_ > 0 && !in_progress_.empty()) {
            const size_t expected_total = 4 + expected_payload_len_;
            if (in_progress_.size() < expected_total && LooksLikeNewFrameDatagram(data, len)) {
                DropInProgressIncomplete();
            }
        }

        // Handle start of a new frame when nothing is buffered (or <9 header bytes).
        if (expected_payload_len_ == 0) {
            in_progress_.insert(in_progress_.end(), data, data + len);
            if (assembly_started_ns_ == 0) {
                assembly_started_ns_ = now_ns;
            }
            started_chunked_1400_ = (len == kSenderMaxDatagram);
            DrainStreamBuffer(now_ns);
            return;
        }

        // Continuing an in-progress multi-datagram frame.
        const size_t expected_total = 4 + expected_payload_len_;
        const size_t new_size = in_progress_.size() + len;

        // If the first datagram was a full 1400-byte chunk, SendFramedUdp only emits
        // a datagram shorter than 1400 bytes as the final chunk of that frame.
        // A short chunk that still leaves the frame incomplete means an earlier
        // 1400-byte chunk of this frame was dropped in transit.
        if (started_chunked_1400_ && len < kSenderMaxDatagram && new_size < expected_total) {
            DropInProgressIncomplete();
            return;
        }

        // If adding this datagram overshoots expected_total, check whether the
        // trailing bytes form a valid back-to-back frame header (used by stream
        // callers) or indicate lost interior chunks followed by mid-stream bytes.
        if (new_size > expected_total) {
            const size_t tail_offset_in_pkt = expected_total - in_progress_.size();
            const uint8_t* tail_ptr = data + tail_offset_in_pkt;
            const size_t tail_len = len - tail_offset_in_pkt;
            if (!LooksLikeValidStreamBoundary(tail_ptr, tail_len)) {
                DropInProgressIncomplete();
                return;
            }
        }

        in_progress_.insert(in_progress_.end(), data, data + len);
        DrainStreamBuffer(now_ns);
    }

    const Stats& GetStats() const { return stats_; }
    bool IsAwaitingKeyframe() const { return awaiting_keyframe_; }
    bool HasParameterSets() const { return parameter_sets_seen_; }
    size_t BufferedBytes() const { return in_progress_.size(); }

    struct NalSummary {
        bool has_sps = false;
        bool has_pps = false;
        bool has_idr = false;
        bool has_non_idr_slice = false;
        size_t nal_count = 0;
    };

    static NalSummary InspectAnnexB(const uint8_t* data, size_t size) {
        NalSummary s{};
        if (data == nullptr || size < 4) {
            return s;
        }
        size_t i = 0;
        while (i + 3 < size) {
            size_t sc_len = 0;
            if (data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1) {
                sc_len = 3;
            } else if (i + 4 < size && data[i] == 0 && data[i + 1] == 0 &&
                       data[i + 2] == 0 && data[i + 3] == 1) {
                sc_len = 4;
            }
            if (sc_len > 0) {
                const size_t nal_pos = i + sc_len;
                if (nal_pos < size) {
                    const uint8_t nal_hdr = data[nal_pos];
                    if ((nal_hdr & 0x80) == 0) {
                        const uint8_t nal_type = nal_hdr & 0x1F;
                        s.nal_count++;
                        if (nal_type == 7) s.has_sps = true;
                        else if (nal_type == 8) s.has_pps = true;
                        else if (nal_type == 5) s.has_idr = true;
                        else if (nal_type == 1) s.has_non_idr_slice = true;
                    }
                }
                i = nal_pos + 1;
            } else {
                i++;
            }
        }
        return s;
    }

private:
    static uint32_t ReadBe32(const uint8_t* p) {
        return (static_cast<uint32_t>(p[0]) << 24) |
               (static_cast<uint32_t>(p[1]) << 16) |
               (static_cast<uint32_t>(p[2]) << 8) |
               static_cast<uint32_t>(p[3]);
    }

    static size_t StartCodeLength(const uint8_t* p, size_t avail) {
        if (avail >= 4 && p[0] == 0 && p[1] == 0 && p[2] == 0 && p[3] == 1) {
            return 4;
        }
        if (avail >= 3 && p[0] == 0 && p[1] == 0 && p[2] == 1) {
            return 3;
        }
        return 0;
    }

    static bool HasValidLeadingNal(const uint8_t* p, size_t avail) {
        const size_t sc_len = StartCodeLength(p, avail);
        if (sc_len == 0 || avail <= sc_len) {
            return false;
        }
        const uint8_t nal_hdr = p[sc_len];
        if ((nal_hdr & 0x80) != 0) {
            return false;
        }
        const uint8_t nal_type = nal_hdr & 0x1F;
        return nal_type >= 1 && nal_type <= 12;
    }

    // Detects whether an incoming UDP datagram starts a brand-new length-prefixed
    // H.264 access unit while an earlier frame is still incomplete.
    static bool LooksLikeNewFrameDatagram(const uint8_t* pkt, size_t len) {
        if (len < 9) {
            return false;
        }
        const uint32_t cand_len = ReadBe32(pkt);
        if (cand_len == 0 || cand_len > kMaxFrameSize) {
            return false;
        }
        const bool single_pkt_exact = (len < kSenderMaxDatagram && static_cast<size_t>(cand_len) + 4 == len);
        const bool first_chunk_1400 = (len == kSenderMaxDatagram && cand_len >= (kSenderMaxDatagram - 4));
        if (!single_pkt_exact && !first_chunk_1400) {
            return false;
        }

        const size_t sc_len = StartCodeLength(pkt + 4, len - 4);
        if (sc_len == 0 || 4 + sc_len >= len) {
            return false;
        }
        const uint8_t nal_hdr = pkt[4 + sc_len];
        if ((nal_hdr & 0x80) != 0) {
            return false;
        }
        const uint8_t nal_type = nal_hdr & 0x1F;
        // Parameter sets, AUD, or SEI only appear at the beginning of an access unit.
        if (nal_type == 7 || nal_type == 9 || nal_type == 6 || nal_type == 8) {
            return true;
        }
        // An IDR or non-IDR slice at the start of a frame has first_mb_in_slice == 0,
        // encoded in Exp-Golomb as a single leading '1' bit ((first_slice_byte & 0x80) != 0).
        if ((nal_type == 1 || nal_type == 5) && (4 + sc_len + 1 < len)) {
            const uint8_t slice_first_byte = pkt[4 + sc_len + 1];
            return (slice_first_byte & 0x80) != 0;
        }
        return false;
    }

    static bool LooksLikeValidStreamBoundary(const uint8_t* tail, size_t tail_len) {
        if (tail_len == 0) {
            return true;
        }
        if (tail_len < 9) {
            // Allow partial <9 byte header only if any visible start-code prefix is 0x00/0x01.
            if (tail_len <= 4) {
                return true;
            }
            for (size_t i = 4; i < tail_len && i < 7; ++i) {
                if (tail[i] != 0 && !(i == 6 && tail[i] == 1)) {
                    return false;
                }
            }
            return ReadBe32(tail) > 0 && ReadBe32(tail) <= kMaxFrameSize;
        }
        const uint32_t next_len = ReadBe32(tail);
        if (next_len == 0 || next_len > kMaxFrameSize) {
            return false;
        }
        return HasValidLeadingNal(tail + 4, tail_len - 4);
    }

    void DrainStreamBuffer(uint64_t now_ns) {
        while (in_progress_.size() >= 9) {
            if (expected_payload_len_ == 0) {
                const uint32_t parsed_len = ReadBe32(in_progress_.data());
                if (parsed_len == 0 || parsed_len > kMaxFrameSize) {
                    if (parsed_len > kMaxFrameSize) {
                        stats_.oversize_frames_dropped++;
                    } else {
                        stats_.corrupt_headers_dropped++;
                    }
                    ClearBufferAndRequestKeyframe();
                    return;
                }
                if (!HasValidLeadingNal(in_progress_.data() + 4, in_progress_.size() - 4)) {
                    stats_.corrupt_headers_dropped++;
                    ClearBufferAndRequestKeyframe();
                    return;
                }
                expected_payload_len_ = parsed_len;
            }

            const size_t total_needed = 4 + expected_payload_len_;
            if (in_progress_.size() < total_needed) {
                return;
            }

            std::vector<uint8_t> au(in_progress_.begin() + 4,
                                    in_progress_.begin() + static_cast<std::ptrdiff_t>(total_needed));
            if (in_progress_.size() == total_needed) {
                in_progress_.clear();
                started_chunked_1400_ = false;
                assembly_started_ns_ = 0;
            } else {
                in_progress_.erase(in_progress_.begin(),
                                   in_progress_.begin() + static_cast<std::ptrdiff_t>(total_needed));
                started_chunked_1400_ = false;
                assembly_started_ns_ = now_ns;
            }
            expected_payload_len_ = 0;

            HandleCompletedAccessUnit(std::move(au));
        }
    }

    void HandleCompletedAccessUnit(std::vector<uint8_t>&& au) {
        const NalSummary summary = InspectAnnexB(au.data(), au.size());
        if (summary.nal_count == 0) {
            stats_.corrupt_headers_dropped++;
            awaiting_keyframe_ = true;
            RequestKeyframe();
            return;
        }

        if (summary.has_sps && summary.has_pps) {
            parameter_sets_seen_ = true;
        }

        // Parameter-set-only access unit (SPS + PPS without slice): forward so
        // MediaCodec can configure before the IDR slice arrives.
        const bool is_param_only = (summary.has_sps && summary.has_pps &&
                                    !summary.has_idr && !summary.has_non_idr_slice);
        const bool is_sync_idr = summary.has_idr && parameter_sets_seen_;

        if (awaiting_keyframe_) {
            if (is_sync_idr) {
                awaiting_keyframe_ = false;
            } else if (!is_param_only) {
                stats_.dependent_pframes_skipped++;
                RequestKeyframe();
                return;
            }
        }

        stats_.frames_completed++;
        const bool is_keyframe = is_sync_idr || is_param_only;
        if (is_sync_idr) {
            stats_.keyframes_completed++;
        }
        if (on_frame_) {
            on_frame_(std::move(au), is_keyframe);
        }
    }

    void DropInProgressIncomplete() {
        in_progress_.clear();
        expected_payload_len_ = 0;
        started_chunked_1400_ = false;
        assembly_started_ns_ = 0;
        stats_.incomplete_frames_dropped++;
        awaiting_keyframe_ = true;
        RequestKeyframe();
    }

    void DropInProgressAsTimeout() {
        in_progress_.clear();
        expected_payload_len_ = 0;
        started_chunked_1400_ = false;
        assembly_started_ns_ = 0;
        stats_.timeout_frames_dropped++;
        stats_.incomplete_frames_dropped++;
        awaiting_keyframe_ = true;
        RequestKeyframe();
    }

    void ClearBufferAndRequestKeyframe() {
        in_progress_.clear();
        expected_payload_len_ = 0;
        started_chunked_1400_ = false;
        assembly_started_ns_ = 0;
        awaiting_keyframe_ = true;
        RequestKeyframe();
    }

    void RequestKeyframe() {
        stats_.keyframe_requests_triggered++;
        if (on_keyframe_needed_) {
            on_keyframe_needed_();
        }
    }

    std::vector<uint8_t> in_progress_;
    size_t expected_payload_len_ = 0;
    bool started_chunked_1400_ = false;
    uint64_t assembly_started_ns_ = 0;
    bool parameter_sets_seen_ = false;
    bool awaiting_keyframe_ = true;
    Stats stats_{};
    FrameCallback on_frame_;
    KeyframeRequestCallback on_keyframe_needed_;
};

}  // namespace cardboard
