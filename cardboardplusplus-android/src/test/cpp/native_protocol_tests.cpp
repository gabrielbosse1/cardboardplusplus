#include <algorithm>
#include <arpa/inet.h>
#include <cassert>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <sys/socket.h>
#include <thread>
#include <unistd.h>
#include <vector>

#include "H264FrameReassembler.h"
#include "VideoReceiver.h"
#include "opus.h"

namespace {

std::vector<uint8_t> MakeFrameHeaderPrefix(const std::vector<uint8_t>& au) {
    std::vector<uint8_t> out(4 + au.size());
    const uint32_t len = static_cast<uint32_t>(au.size());
    out[0] = static_cast<uint8_t>((len >> 24) & 0xFF);
    out[1] = static_cast<uint8_t>((len >> 16) & 0xFF);
    out[2] = static_cast<uint8_t>((len >> 8) & 0xFF);
    out[3] = static_cast<uint8_t>(len & 0xFF);
    std::memcpy(out.data() + 4, au.data(), au.size());
    return out;
}

std::vector<std::vector<uint8_t>> FragmentLikeDriver(const std::vector<uint8_t>& au) {
    const std::vector<uint8_t> framed = MakeFrameHeaderPrefix(au);
    std::vector<std::vector<uint8_t>> datagrams;
    size_t offset = 0;
    while (offset < framed.size()) {
        const size_t chunk = std::min<size_t>(1400, framed.size() - offset);
        datagrams.emplace_back(framed.begin() + static_cast<std::ptrdiff_t>(offset),
                               framed.begin() + static_cast<std::ptrdiff_t>(offset + chunk));
        offset += chunk;
    }
    return datagrams;
}

std::vector<uint8_t> BuildSyntheticKeyframeAu(size_t payload_bytes, uint8_t fill_tag) {
    // [00 00 00 01 67 SPS] [00 00 00 01 68 PPS] [00 00 00 01 65 88 IDR...]
    // Note: fill bytes avoid 0x00 to obey H.264 RBSP emulation prevention.
    std::vector<uint8_t> au = {
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1F, 0xDA, 0x01, 0xE0, 0x08, 0x9F, 0x96, 0x10,
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80,
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84
    };
    const uint8_t safe_byte = static_cast<uint8_t>((fill_tag == 0) ? 0x5A : fill_tag);
    while (au.size() < payload_bytes) {
        au.push_back(safe_byte);
    }
    return au;
}

std::vector<uint8_t> BuildSyntheticPFrameAu(size_t payload_bytes, uint8_t fill_tag) {
    // [00 00 00 01 41 9A ...] where 0x9A has leading '1' bit -> first_mb_in_slice == 0.
    std::vector<uint8_t> au = {
        0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x24
    };
    const uint8_t safe_byte = static_cast<uint8_t>((fill_tag == 0) ? 0x33 : fill_tag);
    while (au.size() < payload_bytes) {
        au.push_back(safe_byte);
    }
    return au;
}

void TestCleanChunkedStream() {
    std::vector<std::vector<uint8_t>> decoded;
    std::vector<bool> kf_flags;
    int kf_reqs = 0;

    cardboard::H264FrameReassembler reassembler(
        [&](std::vector<uint8_t>&& au, bool is_kf) {
            decoded.push_back(std::move(au));
            kf_flags.push_back(is_kf);
        },
        [&]() { kf_reqs++; });

    const auto idr = BuildSyntheticKeyframeAu(4500, 0x11);
    const auto p1 = BuildSyntheticPFrameAu(2100, 0x22);
    const auto p2 = BuildSyntheticPFrameAu(600, 0x33);

    for (const auto& d : FragmentLikeDriver(idr)) {
        reassembler.IngestDatagram(d.data(), d.size(), 1000);
    }
    for (const auto& d : FragmentLikeDriver(p1)) {
        reassembler.IngestDatagram(d.data(), d.size(), 2000);
    }
    for (const auto& d : FragmentLikeDriver(p2)) {
        reassembler.IngestDatagram(d.data(), d.size(), 3000);
    }

    assert(decoded.size() == 3);
    assert(decoded[0] == idr && kf_flags[0]);
    assert(decoded[1] == p1 && !kf_flags[1]);
    assert(decoded[2] == p2 && !kf_flags[2]);
    assert(kf_reqs == 0);
    assert(reassembler.GetStats().incomplete_frames_dropped == 0);
}

void TestMidFrameLossNeverEmitsIncompleteOrOrphanPFrames() {
    std::vector<std::vector<uint8_t>> decoded;
    int kf_reqs = 0;

    cardboard::H264FrameReassembler reassembler(
        [&](std::vector<uint8_t>&& au, bool /*is_kf*/) {
            decoded.push_back(std::move(au));
        },
        [&]() { kf_reqs++; });

    // Initial valid IDR.
    const auto idr0 = BuildSyntheticKeyframeAu(3200, 0x10);
    for (const auto& d : FragmentLikeDriver(idr0)) {
        reassembler.IngestDatagram(d.data(), d.size(), 1000);
    }
    assert(decoded.size() == 1);

    // P-frame 1 (3500 bytes -> 3 chunks: 1400, 1400, 704). Drop chunk 2 (tail)!
    const auto p1_broken = BuildSyntheticPFrameAu(3500, 0x21);
    const auto p1_chunks = FragmentLikeDriver(p1_broken);
    assert(p1_chunks.size() == 3);
    reassembler.IngestDatagram(p1_chunks[0].data(), p1_chunks[0].size(), 2000);
    reassembler.IngestDatagram(p1_chunks[1].data(), p1_chunks[1].size(), 2100);
    // p1_chunks[2] is lost! Next frame p2 arrives:
    const auto p2_orphan = BuildSyntheticPFrameAu(1800, 0x22);
    for (const auto& d : FragmentLikeDriver(p2_orphan)) {
        reassembler.IngestDatagram(d.data(), d.size(), 3000);
    }

    // Neither truncated p1 nor orphan p2 may be emitted!
    assert(decoded.size() == 1);
    assert(reassembler.GetStats().incomplete_frames_dropped == 1);
    assert(reassembler.GetStats().dependent_pframes_skipped == 1);
    assert(kf_reqs >= 1);
    assert(reassembler.IsAwaitingKeyframe());

    // Recovery IDR arrives: stream resumes cleanly!
    const auto idr_recovery = BuildSyntheticKeyframeAu(4100, 0x44);
    for (const auto& d : FragmentLikeDriver(idr_recovery)) {
        reassembler.IngestDatagram(d.data(), d.size(), 4000);
    }
    const auto p3_valid = BuildSyntheticPFrameAu(900, 0x55);
    for (const auto& d : FragmentLikeDriver(p3_valid)) {
        reassembler.IngestDatagram(d.data(), d.size(), 5000);
    }

    assert(decoded.size() == 3);
    assert(decoded[1] == idr_recovery);
    assert(decoded[2] == p3_valid);
    assert(!reassembler.IsAwaitingKeyframe());
}

void TestInteriorChunkLossDetectedImmediatelyOnShortTail() {
    std::vector<std::vector<uint8_t>> decoded;
    int kf_reqs = 0;

    cardboard::H264FrameReassembler reassembler(
        [&](std::vector<uint8_t>&& au, bool /*is_kf*/) {
            decoded.push_back(std::move(au));
        },
        [&]() { kf_reqs++; });

    // Frame of 3400 bytes -> chunks of 1400, 1400, 604. Drop middle chunk[1]!
    const auto idr = BuildSyntheticKeyframeAu(3400, 0x61);
    const auto chunks = FragmentLikeDriver(idr);
    assert(chunks.size() == 3);

    reassembler.IngestDatagram(chunks[0].data(), chunks[0].size(), 1000);
    // chunks[1] lost!
    reassembler.IngestDatagram(chunks[2].data(), chunks[2].size(), 1200);

    assert(decoded.empty());
    assert(reassembler.BufferedBytes() == 0);
    assert(reassembler.GetStats().incomplete_frames_dropped == 1);
    assert(kf_reqs == 1);
}

void TestAssemblyTimeoutDropsStuckPartialFrame() {
    std::vector<std::vector<uint8_t>> decoded;
    int kf_reqs = 0;

    cardboard::H264FrameReassembler reassembler(
        [&](std::vector<uint8_t>&& au, bool /*is_kf*/) {
            decoded.push_back(std::move(au));
        },
        [&]() { kf_reqs++; });

    const auto idr = BuildSyntheticKeyframeAu(3000, 0x71);
    const auto chunks = FragmentLikeDriver(idr);
    reassembler.IngestDatagram(chunks[0].data(), chunks[0].size(), 1000000ULL);
    assert(reassembler.BufferedBytes() == 1400);

    reassembler.CheckTimeout(1000000ULL + cardboard::H264FrameReassembler::kFrameAssemblyTimeoutNs + 1);
    assert(reassembler.BufferedBytes() == 0);
    assert(reassembler.GetStats().timeout_frames_dropped == 1);
    assert(kf_reqs == 1);
}

void TestCorruptAndOversizeHeadersRejected() {
    int emitted = 0;
    int kf_reqs = 0;
    cardboard::H264FrameReassembler reassembler(
        [&](std::vector<uint8_t>&&, bool) { emitted++; },
        [&]() { kf_reqs++; });

    // Oversize length (16 MB > 4 MB max).
    uint8_t oversize[16] = {0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x67, 0x42};
    reassembler.IngestDatagram(oversize, sizeof(oversize), 100);
    assert(emitted == 0);
    assert(reassembler.GetStats().oversize_frames_dropped == 1);

    // Non-Annex-B garbage payload.
    uint8_t garbage[16] = {0x00, 0x00, 0x00, 0x0C, 0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22};
    reassembler.IngestDatagram(garbage, sizeof(garbage), 200);
    assert(emitted == 0);
    assert(reassembler.GetStats().corrupt_headers_dropped == 1);
    assert(kf_reqs == 2);
}

void TestLiveUdpVideoReceiverEndToEndAndLifecycle() {
    // Bind ephemeral control socket to capture KEYFRAME_REQ from VideoReceiver.
    int ctrl_fd = socket(AF_INET, SOCK_DGRAM, 0);
    assert(ctrl_fd >= 0);
    sockaddr_in ctrl_addr{};
    ctrl_addr.sin_family = AF_INET;
    ctrl_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    ctrl_addr.sin_port = htons(0);
    assert(bind(ctrl_fd, reinterpret_cast<sockaddr*>(&ctrl_addr), sizeof(ctrl_addr)) == 0);
    socklen_t ctrl_len = sizeof(ctrl_addr);
    assert(getsockname(ctrl_fd, reinterpret_cast<sockaddr*>(&ctrl_addr), &ctrl_len) == 0);
    const int ctrl_port = ntohs(ctrl_addr.sin_port);

    struct timeval tv{0, 250000};
    setsockopt(ctrl_fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));

    const int video_port = 45679;
    VideoReceiver receiver(video_port, ctrl_port);
    receiver.Start();

    int tx_fd = socket(AF_INET, SOCK_DGRAM, 0);
    assert(tx_fd >= 0);
    // Bind tx_fd so VideoReceiver sees a consistent sender IP.
    sockaddr_in tx_bind{};
    tx_bind.sin_family = AF_INET;
    tx_bind.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    tx_bind.sin_port = htons(0);
    assert(bind(tx_fd, reinterpret_cast<sockaddr*>(&tx_bind), sizeof(tx_bind)) == 0);

    sockaddr_in dst{};
    dst.sin_family = AF_INET;
    dst.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    dst.sin_port = htons(static_cast<uint16_t>(video_port));

    // Send a 3-datagram IDR and pop it.
    const auto idr = BuildSyntheticKeyframeAu(3600, 0x42);
    for (const auto& d : FragmentLikeDriver(idr)) {
        assert(sendto(tx_fd, d.data(), d.size(), 0,
                      reinterpret_cast<const sockaddr*>(&dst), sizeof(dst)) ==
               static_cast<ssize_t>(d.size()));
    }

    std::vector<uint8_t> popped;
    bool is_kf = false;
    bool got = false;
    for (int attempt = 0; attempt < 10 && !got; ++attempt) {
        got = receiver.PopFrame(popped, &is_kf);
    }
    assert(got);
    assert(is_kf);
    assert(popped == idr);
    assert(receiver.GetLastSenderIp() == "127.0.0.1");

    // Simulate mid-frame packet drop -> verify KEYFRAME_REQ arrives on ctrl_fd!
    const auto broken_p = BuildSyntheticPFrameAu(3300, 0x51);
    const auto broken_chunks = FragmentLikeDriver(broken_p);
    sendto(tx_fd, broken_chunks[0].data(), broken_chunks[0].size(), 0,
           reinterpret_cast<const sockaddr*>(&dst), sizeof(dst));
    // Drop broken_chunks[1], send broken_chunks[2] (<1400 short tail triggers immediate drop).
    sendto(tx_fd, broken_chunks[2].data(), broken_chunks[2].size(), 0,
           reinterpret_cast<const sockaddr*>(&dst), sizeof(dst));

    char kf_buf[64] = {0};
    const ssize_t kf_n = recv(ctrl_fd, kf_buf, sizeof(kf_buf) - 1, 0);
    assert(kf_n == 12);
    assert(std::strcmp(kf_buf, "KEYFRAME_REQ") == 0);

    // The UDP control request is emitted from inside Reassembler::Ingest;
    // ReceiveLoop publishes the corresponding atomic stats immediately after
    // Ingest returns. The control socket can therefore wake before the stats
    // snapshot is refreshed. Wait for that publication instead of asserting on
    // a racy one-shot snapshot.
    auto snap = receiver.GetStatsSnapshot();
    const auto stats_deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(100);
    while ((snap.incomplete_frames_dropped < 1 || snap.keyframe_requests_sent < 1) &&
           std::chrono::steady_clock::now() < stats_deadline) {
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
        snap = receiver.GetStatsSnapshot();
    }
    assert(snap.frames_completed == 1);
    assert(snap.incomplete_frames_dropped >= 1);
    assert(snap.keyframe_requests_sent >= 1);

    receiver.Stop();

    // Stress rapid Start/Stop lifecycle cycling (10 cycles).
    for (int cycle = 0; cycle < 10; ++cycle) {
        receiver.Start();
        receiver.RequireKeyframeSync();
        receiver.Stop();
    }

    close(tx_fd);
    close(ctrl_fd);
}

void TestOpusStereoDecodeAndPlcContinuity() {
    int err = OPUS_OK;
    OpusEncoder* enc = opus_encoder_create(48000, 2, OPUS_APPLICATION_RESTRICTED_LOWDELAY, &err);
    assert(err == OPUS_OK && enc != nullptr);
    opus_encoder_ctl(enc, OPUS_SET_BITRATE(128000));

    OpusDecoder* dec = opus_decoder_create(48000, 2, &err);
    assert(err == OPUS_OK && dec != nullptr);

    constexpr int kSamples = 960;
    std::vector<opus_int16> in_pcm(kSamples * 2);
    std::vector<opus_int16> out_pcm(kSamples * 2);
    uint8_t packet[1275];

    double phase = 0.0;
    const double step = 2.0 * 3.14159265358979323846 * 440.0 / 48000.0;

    for (int frame = 0; frame < 25; ++frame) {
        for (int i = 0; i < kSamples; ++i) {
            const opus_int16 s = static_cast<opus_int16>(std::sin(phase) * 14000.0);
            in_pcm[i * 2] = s;
            in_pcm[i * 2 + 1] = s;
            phase += step;
        }
        const int pkt_len = opus_encode(enc, in_pcm.data(), kSamples, packet, sizeof(packet));
        assert(pkt_len > 0);

        int decoded = 0;
        if (frame == 10 || frame == 11) {
            // Simulate 2 lost frames concealed with Opus PLC.
            decoded = opus_decode(dec, nullptr, 0, out_pcm.data(), kSamples, 0);
        } else {
            decoded = opus_decode(dec, packet, pkt_len, out_pcm.data(), kSamples, 0);
        }
        assert(decoded == kSamples);

        // Verify non-silent output after warmup.
        if (frame >= 3) {
            long long energy = 0;
            for (opus_int16 v : out_pcm) {
                energy += static_cast<long long>(v) * v;
            }
            assert(energy > 0);
        }
    }

    opus_decoder_destroy(dec);
    opus_encoder_destroy(enc);
}

void TestReassemblyThroughputBudget() {
    // Measures reassembly throughput for 1440p-sized access units (~25 KB in
    // 1400 B chunks, the 60 fps driver cadence). CI asserts no throughput
    // regression against a generous multiple of the 16.7 ms frame budget;
    // absolute device speeds still need on-device confirmation.
    const size_t au_bytes = 25 * 1024;
    const auto au = BuildSyntheticPFrameAu(au_bytes, 0x44);
    const auto datagrams = FragmentLikeDriver(au);
    assert(datagrams.size() == (4 + au_bytes + 1399) / 1400);

    auto runFrames = [&](int frames) {
        int completed = 0;
        cardboard::H264FrameReassembler reassembler(
            [&](std::vector<uint8_t>&& /*au*/, bool /*kf*/) { completed++; },
            []() {});
        uint64_t now = 0;
        // Warm the GOP state so the measured frames are not P-frame skips.
        const auto idr = BuildSyntheticKeyframeAu(4 * 1024, 0x55);
        for (const auto& d : FragmentLikeDriver(idr)) {
            reassembler.IngestDatagram(d.data(), d.size(), now++);
        }
        assert(completed == 1);
        for (int f = 0; f < frames; f++) {
            for (const auto& d : datagrams) {
                reassembler.IngestDatagram(d.data(), d.size(), now++);
            }
        }
        assert(completed == frames + 1);
    };

    for (int w = 0; w < 3; w++) {
        runFrames(200);
    }
    double best_ns_per_frame = 1e18;
    for (int round = 0; round < 3; round++) {
        const auto t0 = std::chrono::steady_clock::now();
        runFrames(400);
        const auto t1 = std::chrono::steady_clock::now();
        const double ns = std::chrono::duration<double, std::nano>(t1 - t0).count() / 400.0;
        best_ns_per_frame = std::min(best_ns_per_frame, ns);
        std::printf("  reassembly bench round %d: %.0f ns/frame (%.1f KB AU)\n",
                    round, ns, au_bytes / 1024.0);
    }
    std::printf("  reassembly bench BEST: %.0f ns/frame of the 16,666,666 ns budget (%.2f%%)\n",
                best_ns_per_frame, 100.0 * best_ns_per_frame / 16666666.0);
    // Reassembly must stay far below the per-frame budget even under the
    // sanitizer's inflated allocator cost; 2 ms leaves >87% for MediaCodec.
    assert(best_ns_per_frame < 2.0 * 1000.0 * 1000.0);
}

}  // namespace

int main() {
    std::printf("[native_protocol_tests] Running H264FrameReassembler, VideoReceiver, and Opus sanitizer suite...\n");
    TestCleanChunkedStream();
    std::printf("  [PASS] TestCleanChunkedStream\n");
    TestMidFrameLossNeverEmitsIncompleteOrOrphanPFrames();
    std::printf("  [PASS] TestMidFrameLossNeverEmitsIncompleteOrOrphanPFrames\n");
    TestInteriorChunkLossDetectedImmediatelyOnShortTail();
    std::printf("  [PASS] TestInteriorChunkLossDetectedImmediatelyOnShortTail\n");
    TestAssemblyTimeoutDropsStuckPartialFrame();
    std::printf("  [PASS] TestAssemblyTimeoutDropsStuckPartialFrame\n");
    TestCorruptAndOversizeHeadersRejected();
    std::printf("  [PASS] TestCorruptAndOversizeHeadersRejected\n");
    TestLiveUdpVideoReceiverEndToEndAndLifecycle();
    std::printf("  [PASS] TestLiveUdpVideoReceiverEndToEndAndLifecycle\n");
    TestOpusStereoDecodeAndPlcContinuity();
    std::printf("  [PASS] TestOpusStereoDecodeAndPlcContinuity\n");
    TestReassemblyThroughputBudget();
    std::printf("  [PASS] TestReassemblyThroughputBudget\n");
    std::printf("[native_protocol_tests] ALL 8 NATIVE SANITIZER SUITES PASSED.\n");
    return 0;
}
