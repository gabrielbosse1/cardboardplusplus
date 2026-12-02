#include "BridgeServer.h"
#include <cstring>
#include <mutex>
namespace cbpp {
#ifdef _WIN32
const char* kRegionName = "Local\\cardboard_pp_bridge";
#else
const char* kRegionName = "/cardboard_pp_bridge";
#endif
// Telemetry region name; the bridge opens the same name to read slots published here.
// Constructs an idle server; call Start to create the shared-memory region.
BridgeServer::BridgeServer() = default;
// Tears down the mapping; HmdDriver::ShutdownBridge also calls Stop explicitly.
BridgeServer::~BridgeServer()
{
    Stop();
}
// Creates and zeroes the telemetry file mapping with slotCount slots of slotSize bytes; called once from InitializeBridge.
bool BridgeServer::Start(uint32_t slotCount, uint32_t slotSize)
{
    if (running_.load(std::memory_order_acquire))
        return true;
    if (slotSize < MIN_SLOT_SIZE || slotCount == 0)
        return false;
    const uint64_t regionSize = HEADER_SIZE + (uint64_t)slotSize * slotCount;
    mapping_ = PlatformCreateMapping(kRegionName, (size_t)regionSize);
    if (mapping_ == kInvalidMapping)
        return false;
    base_ = PlatformMapView(mapping_, (size_t)regionSize);
    if (!base_) {
        PlatformCloseMapping(mapping_);
        mapping_ = kInvalidMapping;
        return false;
    }
    region_size_ = (size_t)regionSize;
    slot_size_ = slotSize;
    slot_count_ = slotCount;
    RegionHeader* h = reinterpret_cast<RegionHeader*>(base_);
    std::memset(h, 0, sizeof(RegionHeader));
    std::memcpy(h->magic, MAGIC, sizeof(MAGIC));
    h->version = VERSION;
    h->header_size = HEADER_SIZE;
    h->slot_size = slotSize;
    h->slot_count = slotCount;
    h->flags = 0;
    std::memset(base_ + HEADER_SIZE, 0, regionSize - HEADER_SIZE);
    StoreReleaseU64(reinterpret_cast<volatile uint64_t&>(h->write_seq), 0);
    running_.store(true, std::memory_order_release);
    return true;
}
// Unmaps and closes the telemetry region.
void BridgeServer::Stop()
{
    running_.store(false, std::memory_order_release);
    if (base_) {
        PlatformUnmapView(base_, region_size_);
        base_ = nullptr;
    }
    if (mapping_ != kInvalidMapping) {
        PlatformCloseMapping(mapping_);
        mapping_ = kInvalidMapping;
    }
    region_size_ = 0;
}
// Maps a sequence number to its ring slot; helper for Publish.
void* BridgeServer::SlotPtr(uint64_t seq) const
{
    const uint64_t idx = seq % slot_count_;
    return base_ + HEADER_SIZE + (size_t)idx * slot_size_;
}
// Writes one message into the next ring slot under the spinlock; payload is truncated to the slot capacity.
uint64_t BridgeServer::Publish(uint32_t msgType, const void* payload, uint32_t payloadLen)
{
    if (!running_.load(std::memory_order_acquire) || !base_)
        return 0;
    while (write_lock_.test_and_set(std::memory_order_acquire))
        ;
    uint64_t seq = 0;
    do {
        RegionHeader* h = reinterpret_cast<RegionHeader*>(base_);
        seq = LoadRelaxedU64(reinterpret_cast<volatile uint64_t&>(h->write_seq));
        SlotHeader* slot = reinterpret_cast<SlotHeader*>(SlotPtr(seq));
        std::memset(slot, 0, slot_size_);
        slot->slot_seq = seq;
        slot->msg_type = msgType;
        uint32_t cap = slot_size_ - sizeof(SlotHeader);
        uint32_t n = payloadLen;
        if (n > cap) n = cap;
        slot->payload_len = n;
        if (payload && n)
            std::memcpy(reinterpret_cast<uint8_t*>(slot) + sizeof(SlotHeader), payload, n);
        StoreReleaseU64(reinterpret_cast<volatile uint64_t&>(h->write_seq), seq + 1);
    } while (false);
    write_lock_.clear(std::memory_order_release);
    return seq + 1;
}
// Caches the sample for PublishStatus and publishes it as MT_TELEMETRY; invoked from the encoder telemetry callback.
uint64_t BridgeServer::PublishTelemetry(const PayloadTelemetry& t)
{
    {
        std::lock_guard<std::mutex> lock(telemetryMutex_);
        lastTelemetry_ = t;
        hasTelemetry_ = true;
    }
    return Publish(MT_TELEMETRY, &t, sizeof(t));
}
// Republishes the last telemetry sample with the live write_seq; driven by the 1 Hz RunBridgeHeartbeat.
void BridgeServer::PublishStatus()
{
    PayloadTelemetry t;
    {
        std::lock_guard<std::mutex> lock(telemetryMutex_);
        if (!hasTelemetry_)
            return;
        t = lastTelemetry_;
    }
    t.summary_frames = LoadRelaxedU64(reinterpret_cast<volatile uint64_t&>(
        reinterpret_cast<RegionHeader*>(base_)->write_seq));
    Publish(MT_TELEMETRY, &t, sizeof(t));
}
}