#pragma once
#include <atomic>
#include <cstdint>
#include <functional>
#include <mutex>
#include <memory>
#include <string>
#include <thread>
#include <vector>
#include "DriverSettings.h"
#include "Platform.h"

namespace cbpp {

// Protocol v2 control channel: JSON documents over TCP with a 4-byte
// little-endian length prefix. The driver listens (default port 42075); the
// bridge and test clients connect. UDP 42070 keeps its legacy heartbeat and
// phone beacons: this channel is for schema/state/set traffic that needs
// request-response semantics, reliable delivery, and framing.
//
// Wire rules:
//   * frame length must be >= 2 and <= 1 MiB; violations drop the connection
//   * the first message from either side must be `hello`; a version mismatch
//     is answered with an actionable error and the connection closes
//   * unknown message types and unknown fields are answered/ignored, never
//     crash; per-request correlation via the optional "id" field
//   * accepted settings changes broadcast `changed` to every connected client
class ControlServer {
public:
    static constexpr uint16_t kDefaultPort = 42075;
    static constexpr uint32_t kProtocolVersion = 2;
    static constexpr size_t kMaxFrameBytes = 1024 * 1024;

    bool Start(uint16_t port, DriverSettings* settings, const std::string& driver_version);
    void Stop();
    ~ControlServer() { Stop(); }  // never leave accept threads joinable at teardown
    bool running() const { return running_.load(std::memory_order_acquire); }
    uint16_t port() const { return port_; }
    size_t client_count();

    // Server-side broadcasts (thread-safe, best-effort per client).
    void BroadcastChanged(const std::string& id, const Json* reqId = nullptr);
    void BroadcastRestartRequired(const std::string& level, const std::string& id);
    // Sends an arbitrary prepared JSON object to every client (state docs,
    // stream_stats from HmdDriver). There is no audio message.
    void BroadcastJson(const Json& doc);

private:
    struct Client {
        // Single-close protocol: whoever atomically exchanges `sock` to
        // kInvalidSocket owns closing that fd (ClientLoop on normal exit,
        // Stop() when waking a blocked read). Eliminates the double-close /
        // fd-reuse race between those two paths.
        std::atomic<PlatformSocket> sock{kInvalidSocket};
        // Set by HandleHello on a protocol-version mismatch: asks ClientLoop
        // to stop reading and close the socket on its way out (the handler
        // runs on the loop thread, so it must not close the fd itself: that
        // left the next ReadFrame polling an invalid fd for the full idle
        // budget before the client was reaped).
        std::atomic<bool> close_requested{false};
        // Set by Stop() after it takes the fd via exchange(): the joiner
        // closes it once the client thread is done with it.
        PlatformSocket taken_sock = kInvalidSocket;
        std::thread thread;
        std::atomic<bool> handshaken{false};
        std::atomic<bool> dead{false};  // set by ClientLoop right before it returns
        uint32_t protocol_version = 0;
        std::string client_name;
        std::mutex write_mutex;
    };

    void AcceptLoop();
    void ClientLoop(Client* client);
    // Joins and deletes flagged-dead clients (called from the accept thread
    // only, so join/delete ownership stays with one thread at a time).
    void ReapDeadClients();
    // Reads one length-prefixed frame; false when the peer is gone or the
    // frame breaks the rules (filled into `err`).
    bool ReadFrame(Client* client, std::string& payload, std::string& err);
    bool SendJsonLocked(Client* client, const Json& doc);
    void Dispatch(Client* client, const std::string& payload);
    void HandleHello(Client* client, const Json& doc, const Json* reqId);
    void HandleGetCapabilities(Client* client, const Json* reqId);
    void HandleGetState(Client* client, const Json* reqId);
    void HandleSet(Client* client, const Json& doc, const Json* reqId);
    void HandleResetDefaults(Client* client, const Json* reqId);
    void HandleSetPreset(Client* client, const Json& doc, const Json* reqId);
    void HandleExportProfile(Client* client, const Json* reqId);
    void HandleImportProfile(Client* client, const Json& doc, const Json* reqId);

    void SendError(Client* client, const Json* reqId, const char* code, const std::string& message);
    Json CapabilitiesDoc() const;
    Json StateDoc() const;

    PlatformSocket listen_sock_ = kInvalidSocket;
    std::atomic<bool> running_{false};
    std::atomic<bool> accept_running_{false};
    std::thread accept_thread_;
    std::mutex clients_mutex_;
    // Snapshots retain client lifetime while broadcasts race reaping/Stop.
    std::vector<std::shared_ptr<Client>> clients_;
    DriverSettings* settings_ = nullptr;
    std::string driver_version_;
    uint16_t port_ = kDefaultPort;
};

}  // namespace cbpp
