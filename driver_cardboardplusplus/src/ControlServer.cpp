#include "ControlServer.h"
#include <chrono>
#include <cstring>

namespace cbpp {
namespace {

constexpr uint32_t kRecvTimeoutMs = 60000;   // idle client reaping
constexpr uint32_t kSendTimeoutMs = 2000;    // slow-client bound per send

bool SendAll(PlatformSocket sock, const char* data, size_t len, uint32_t timeout_ms) {
    // select() gates every send chunk. On Windows a blocking send that hits
    // SO_SNDTIMEO leaves the socket in an indeterminate state returning
    // corrupt data, so the timeout is enforced with select instead: a slow
    // client still fails the send after the budget (and gets dropped), but
    // the socket is never poisoned mid-life.
    size_t sent = 0;
    while (sent < len) {
        // A closed-out socket must fail fast (see RecvAll): poll(-1, timeout)
        // treats a negative fd as "ignore" and just sleeps out the budget.
        if (sock == kInvalidSocket) return false;
        cbpp::PlatformPollFd pfd{sock, POLLRDNORM, 0};
        int sr = cbpp::PlatformPollWrite(&pfd, (int)timeout_ms);
        if (sr <= 0) return false; // slow client: budget elapsed
        // MSG_NOSIGNAL: a peer that disconnects mid-send must fail the send
        // (EPIPE), not raise SIGPIPE and kill the whole driver/test process.
        // Platform.h defines MSG_NOSIGNAL as 0 on Windows, so this is a no-op
        // there (WSA never raises SIGPIPE).
        int n = send(sock, data + sent, (int)(len - sent), MSG_NOSIGNAL);
        if (n <= 0) {
            int err = PlatformSocketError();
            if (PlatformInterrupted(err)) continue;
            return false;
        }
        sent += (size_t)n;
    }
    return true;
}

bool RecvAll(PlatformSocket sock, char* data, size_t len, uint32_t timeout_ms) {
    // Same select() gating as SendAll: a timed-out blocking recv poisons a
    // Windows socket, so reads wait on select instead. A silent client still
    // fails the read after the idle budget (idle reaping is unchanged).
    size_t got = 0;
    while (got < len) {
        // A closed-out socket must fail fast: poll(-1, timeout) treats a
        // negative fd as "ignore" and just sleeps out the whole budget.
        if (sock == kInvalidSocket) return false;
        cbpp::PlatformPollFd pfd{sock, POLLRDNORM, 0};
        int sr = cbpp::PlatformPollRead(&pfd, (int)timeout_ms);
        if (sr <= 0) return false; // idle budget elapsed or socket error
        int n = recv(sock, data + got, (int)(len - got), 0);
        if (n <= 0) {
            int err = PlatformSocketError();
            if (PlatformInterrupted(err)) continue;
            return false;
        }
        got += (size_t)n;
    }
    return true;
}

void AppendU32Le(std::string& out, uint32_t v) {
    out.push_back((char)(v & 0xFF));
    out.push_back((char)((v >> 8) & 0xFF));
    out.push_back((char)((v >> 16) & 0xFF));
    out.push_back((char)((v >> 24) & 0xFF));
}

uint32_t ReadU32Le(const char* p) {
    return (uint32_t)(uint8_t)p[0] | ((uint32_t)(uint8_t)p[1] << 8) |
           ((uint32_t)(uint8_t)p[2] << 16) | ((uint32_t)(uint8_t)p[3] << 24);
}

const char* ApplyModeWire(ApplyMode m) {
    switch (m) {
        case ApplyMode::Hot: return "hot";
        case ApplyMode::StreamRestart: return "stream_restart";
        case ApplyMode::SteamVRRestart: return "steamvr_restart";
    }
    return "hot";
}

}  // namespace

bool ControlServer::Start(uint16_t port, DriverSettings* settings, const std::string& driver_version) {
    if (running_.load(std::memory_order_acquire)) return true;
    if (!settings) return false;
    settings_ = settings;
    driver_version_ = driver_version;
    port_ = port;

    listen_sock_ = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (listen_sock_ == kInvalidSocket) return false;
    int reuse = 1;
    setsockopt(listen_sock_, SOL_SOCKET, SO_REUSEADDR, (const char*)&reuse, sizeof(reuse));
    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_port = htons(port);
    addr.sin_addr.s_addr = htonl(INADDR_ANY);
    if (bind(listen_sock_, (sockaddr*)&addr, sizeof(addr)) != 0 ||
        listen(listen_sock_, 4) != 0) {
        PlatformCloseSocket(listen_sock_);
        listen_sock_ = kInvalidSocket;
        return false;
    }
    running_.store(true, std::memory_order_release);
    accept_running_.store(true, std::memory_order_release);
    accept_thread_ = std::thread(&ControlServer::AcceptLoop, this);
    return true;
}

void ControlServer::Stop() {
    if (!running_.exchange(false, std::memory_order_acq_rel)) return;
    accept_running_.store(false, std::memory_order_release);
    if (listen_sock_ != kInvalidSocket) {
        // shutdown() wakes a blocking accept(); close() alone leaves the accept
        // thread stuck on POSIX.
        PlatformShutdownSocket(listen_sock_);
        PlatformCloseSocket(listen_sock_);
    }
    if (accept_thread_.joinable()) accept_thread_.join();
    listen_sock_ = kInvalidSocket;
    std::vector<std::shared_ptr<Client>> snapshot;
    {
        std::lock_guard<std::mutex> lock(clients_mutex_);
        snapshot = clients_;
        clients_.clear();
    }
    for (const auto& c : snapshot) {
        // Single-close protocol (see Client::sock): take ownership of the fd
        // under write_mutex — the same mutex broadcast sends hold — so no
        // send can be in flight on the fd we are about to close, and no
        // broadcast can load it after the exchange. shutdown() wakes a
        // recv() blocked on it; close() alone leaves the blocked read stuck
        // on POSIX; closing from both Stop() and ClientLoop raced an
        // fd-reuse window.
        PlatformSocket s = kInvalidSocket;
        {
            std::lock_guard<std::mutex> wl(c->write_mutex);
            s = c->sock.exchange(kInvalidSocket, std::memory_order_acq_rel);
            if (s != kInvalidSocket) PlatformShutdownSocket(s);
        }
        c->taken_sock = s;
    }
    // Accept thread is already joined, so no ReapDeadClients can race these
    // joins; dead clients exited their loop already.
    for (const auto& c : snapshot) {
        if (c->thread.joinable()) c->thread.join();
        // ClientLoop may have won the exchange instead (peer disconnect);
        // only the owner of the original fd closes it.
        if (c->taken_sock != kInvalidSocket) PlatformCloseSocket(c->taken_sock);
    }
}

size_t ControlServer::client_count() {
    std::lock_guard<std::mutex> lock(clients_mutex_);
    size_t n = 0;
    for (const auto& c : clients_) n += c->dead.load(std::memory_order_acquire) ? 0 : 1;
    return n;
}

void ControlServer::AcceptLoop() {
    while (accept_running_.load(std::memory_order_acquire)) {
        sockaddr_in peer{};
        PlatformSockLen peerLen = sizeof(peer);
        PlatformSocket s = accept(listen_sock_, (sockaddr*)&peer, &peerLen);
        if (s == kInvalidSocket) {
            if (!accept_running_.load(std::memory_order_acquire)) break;
            continue;
        }
        auto client = std::make_shared<Client>();
        client->sock = s;
        // Read timeouts are enforced by RecvAll's select gating (SO_RCVTIMEO
        // would poison a Windows socket when it fires).
        {
            std::lock_guard<std::mutex> lock(clients_mutex_);
            clients_.push_back(client);
        }
        client->thread = std::thread(&ControlServer::ClientLoop, this, client.get());
        ReapDeadClients();
    }
}

// Joins and deletes dead clients. Only the accept thread runs this, so each
// Client is joined and freed by exactly one thread over its lifetime.
void ControlServer::ReapDeadClients() {
    std::vector<std::shared_ptr<Client>> dead;
    {
        std::lock_guard<std::mutex> lock(clients_mutex_);
        for (auto it = clients_.begin(); it != clients_.end();) {
            if ((*it)->dead.load(std::memory_order_acquire)) {
                dead.push_back(*it);
                it = clients_.erase(it);
            } else {
                ++it;
            }
        }
    }
    for (const auto& c : dead) {
        if (c->thread.joinable()) c->thread.join();
    }
}

bool ControlServer::ReadFrame(Client* client, std::string& payload, std::string& err) {
    char header[4];
    if (!RecvAll(client->sock, header, 4, kRecvTimeoutMs)) return false;
    uint32_t len = ReadU32Le(header);
    if (len < 2 || len > kMaxFrameBytes) {
        err = "invalid frame length";
        return false;
    }
    payload.resize(len);
    if (!RecvAll(client->sock, &payload[0], len, kRecvTimeoutMs)) {
        err = "truncated frame";
        return false;
    }
    return true;
}

bool ControlServer::SendJsonLocked(Client* client, const Json& doc) {
    std::string body = doc.Dump();
    if (body.size() > kMaxFrameBytes) return false;
    std::string frame;
    frame.reserve(body.size() + 4);
    AppendU32Le(frame, (uint32_t)body.size());
    frame += body;
    return SendAll(client->sock, frame.data(), frame.size(), kSendTimeoutMs);
}

void ControlServer::ClientLoop(Client* client) {
    while (running_.load(std::memory_order_acquire)) {
        if (client->close_requested.load(std::memory_order_acquire)) break;
        std::string payload, err;
        if (!ReadFrame(client, payload, err)) {
            break;
        }
        Dispatch(client, payload);
    }
    // Single-close protocol: whoever exchanges the fd out owns closing it.
    // Stop() may have taken it already to wake this thread — then this is a
    // no-op and Stop() closes after join; otherwise we close here. The
    // exchange+close runs under write_mutex so broadcast sends (which hold
    // the same mutex) can never operate on a closed-and-reused fd.
    {
        std::lock_guard<std::mutex> wl(client->write_mutex);
        PlatformSocket s = client->sock.exchange(kInvalidSocket, std::memory_order_acq_rel);
        if (s != kInvalidSocket) PlatformCloseSocket(s);
    }
    // Flag dead and exit; the accept thread owns joining and deletion (see
    // ReapDeadClients), so a self-deleting thread object can never race Stop().
    client->dead.store(true, std::memory_order_release);
}

void ControlServer::SendError(Client* client, const Json* reqId, const char* code,
                              const std::string& message) {
    Json doc = Json::OfObj();
    doc.Set("type", Json::OfStr("error"));
    if (reqId && reqId->IsNumber()) doc.Set("req", *reqId);
    doc.Set("code", Json::OfStr(code));
    doc.Set("message", Json::OfStr(message));
    std::lock_guard<std::mutex> lock(client->write_mutex);
    SendJsonLocked(client, doc);
}

void ControlServer::Dispatch(Client* client, const std::string& payload) {
    Json doc;
    std::string err;
    if (!Json::Parse(payload, doc, err) || !doc.IsObject()) {
        SendError(client, nullptr, "bad_message", "malformed JSON: " + err);
        return;
    }
    const Json* type = doc.Find("type");
    if (!type || !type->IsString()) {
        SendError(client, nullptr, "bad_message", "missing message type");
        return;
    }
    // Correlation field is "req" (optional, echoed in replies); "id" names the
    // setting in set requests, so the two never collide.
    const Json* reqId = doc.Find("req");
    const std::string& t = type->text;

    if (!client->handshaken) {
        if (t != "hello") {
            SendError(client, reqId, "bad_message", "expected hello before any other message");
            return;
        }
        HandleHello(client, doc, reqId);
        return;
    }
    if (t == "get_capabilities") HandleGetCapabilities(client, reqId);
    else if (t == "get_state") HandleGetState(client, reqId);
    else if (t == "set") HandleSet(client, doc, reqId);
    else if (t == "reset_defaults") HandleResetDefaults(client, reqId);
    else if (t == "set_preset") HandleSetPreset(client, doc, reqId);
    else if (t == "export_profile") HandleExportProfile(client, reqId);
    else if (t == "import_profile") HandleImportProfile(client, doc, reqId);
    else if (t == "hello") {
        // Re-hello is tolerated (a reconnecting client reuses the socket).
        HandleHello(client, doc, reqId);
    } else {
        // Unknown message types are answered, never fatal: forward
        // compatibility without a version bump.
        SendError(client, reqId, "bad_message", "unknown message type '" + t + "'");
    }
}

void ControlServer::HandleHello(Client* client, const Json& doc, const Json* reqId) {
    const Json* proto = doc.Find("protocol");
    uint32_t peerVersion = 0;
    if (proto && proto->IsNumber()) {
        double v;
        proto->AsNumber(v);
        peerVersion = (uint32_t)v;
    }
    const Json* name = doc.Find("client");
    client->client_name = (name && name->IsString()) ? name->text : "unknown";

    if (peerVersion != kProtocolVersion) {
        Json e = Json::OfObj();
        e.Set("type", Json::OfStr("error"));
        if (reqId && reqId->IsNumber()) e.Set("req", *reqId);
        e.Set("code", Json::OfStr("unsupported_version"));
        e.Set("message", Json::OfStr("driver speaks protocol " + std::to_string(kProtocolVersion) +
                                   ", client sent " + std::to_string(peerVersion)));
        Json detail = Json::OfObj();
        detail.Set("driver_protocol", Json::OfInt(kProtocolVersion));
        detail.Set("client_protocol", Json::OfInt(peerVersion));
        detail.Set("hint", Json::OfStr(peerVersion < kProtocolVersion
                                         ? "update the bridge"
                                         : "update the SteamVR driver"));
        e.Set("detail", std::move(detail));
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, e);
        // This handler runs on the client-loop thread itself: it must not
        // close the fd here (the loop would then poll an invalid fd for the
        // whole 60 s idle budget before reaping). Flag the loop instead — it
        // breaks out after Dispatch returns and closes the socket exactly
        // once through the single-close protocol in ClientLoop.
        client->close_requested.store(true, std::memory_order_release);
        return;
    }
    client->protocol_version = peerVersion;
    Json reply = Json::OfObj();
    reply.Set("type", Json::OfStr("hello_reply"));
    if (reqId && reqId->IsNumber()) reply.Set("req", *reqId);
    reply.Set("protocol", Json::OfInt(kProtocolVersion));
    reply.Set("ok", Json::OfBool(true));
    reply.Set("driver_version", Json::OfStr(driver_version_));
    reply.Set("schema_version", Json::OfInt(DriverSettings::kSchemaVersion));
    reply.Set("recovered_from_corrupt_settings", Json::OfBool(settings_->WasRecoveredFromCorrupt()));
    std::lock_guard<std::mutex> lock(client->write_mutex);
    // Serialize hello_reply before exposing the client to broadcasts.
    if (SendJsonLocked(client, reply)) client->handshaken.store(true, std::memory_order_release);
}

Json ControlServer::CapabilitiesDoc() const {
    Json doc = Json::OfObj();
    doc.Set("type", Json::OfStr("capabilities"));
    doc.Set("schema_version", Json::OfInt(DriverSettings::kSchemaVersion));
    Json arr = Json::OfArr();
    for (const auto& d : settings_->Schema()) {
        Json s = Json::OfObj();
        s.Set("id", Json::OfStr(d.id));
        s.Set("label", Json::OfStr(d.label_en));
        s.Set("label_pt_br", Json::OfStr(d.label_pt));
        s.Set("description", Json::OfStr(d.desc_en));
        s.Set("description_pt_br", Json::OfStr(d.desc_pt));
        const char* ty = d.type == SettingType::SBool ? "bool"
                         : d.type == SettingType::SInt ? "int"
                         : d.type == SettingType::SFloat ? "float"
                                                        : "enum";
        s.Set("type", Json::OfStr(ty));
        s.Set("apply_mode", Json::OfStr(ApplyModeWire(d.apply_mode)));
        s.Set("read_only", Json::OfBool(d.read_only));
        if (d.type == SettingType::SInt) {
            s.Set("min", Json::OfInt(d.min_int));
            s.Set("max", Json::OfInt(d.max_int));
            s.Set("step", Json::OfInt(d.step_int));
            s.Set("recommended", Json::OfInt(d.default_int));
        } else if (d.type == SettingType::SFloat) {
            s.Set("min", Json::OfReal(d.min_float));
            s.Set("max", Json::OfReal(d.max_float));
            s.Set("step", Json::OfReal(d.step_float));
            s.Set("recommended", Json::OfReal(d.default_float));
        } else if (d.type == SettingType::SEnum) {
            Json opts = Json::OfArr();
            for (const auto& o : d.options) {
                Json opt = Json::OfObj();
                opt.Set("value", Json::OfStr(o.value));
                opt.Set("supported", Json::OfBool(o.supported));
                if (!o.reason.empty()) opt.Set("reason", Json::OfStr(o.reason));
                opts.array.push_back(std::move(opt));
            }
            s.Set("options", std::move(opts));
            s.Set("recommended", Json::OfStr(d.default_string));
        } else {
            s.Set("recommended", Json::OfBool(d.default_bool));
        }
        if (!d.depends_on.empty()) {
            Json dep = Json::OfObj();
            dep.Set("id", Json::OfStr(d.depends_on));
            dep.Set("equals", d.depends_equal);
            s.Set("depends_on", std::move(dep));
        }
        arr.array.push_back(std::move(s));
    }
    doc.Set("settings", std::move(arr));
    return doc;
}

Json ControlServer::StateDoc() const {
    Json doc = Json::OfObj();
    doc.Set("type", Json::OfStr("state"));
    Json arr = Json::OfArr();
    for (const auto& d : settings_->Schema()) {
        Json s = Json::OfObj();
        s.Set("id", Json::OfStr(d.id));
        s.Set("requested", settings_->GetRequested(d.id));
        s.Set("effective", settings_->GetEffective(d.id));
        s.Set("pending", Json::OfBool(settings_->IsPending(d.id)));
        s.Set("apply_mode", Json::OfStr(ApplyModeWire(d.apply_mode)));
        arr.array.push_back(std::move(s));
    }
    doc.Set("settings", std::move(arr));
    doc.Set("recovered_from_corrupt_settings", Json::OfBool(settings_->WasRecoveredFromCorrupt()));
    return doc;
}

void ControlServer::HandleGetCapabilities(Client* client, const Json* reqId) {
    Json doc = CapabilitiesDoc();
    if (reqId && reqId->IsNumber()) doc.Set("req", *reqId);
    std::lock_guard<std::mutex> lock(client->write_mutex);
    SendJsonLocked(client, doc);
}

void ControlServer::HandleGetState(Client* client, const Json* reqId) {
    Json doc = StateDoc();
    if (reqId && reqId->IsNumber()) doc.Set("req", *reqId);
    std::lock_guard<std::mutex> lock(client->write_mutex);
    SendJsonLocked(client, doc);
}

void ControlServer::HandleSet(Client* client, const Json& doc, const Json* reqId) {
    const Json* id = doc.Find("id");
    const Json* value = doc.Find("value");
    if (!id || !id->IsString() || !value) {
        SendError(client, reqId, "bad_message", "set requires {id: string, value: any}");
        return;
    }
    SetOutcome out = settings_->RequestChange(id->text, *value);
    if (out.result != SetValueResult::Ok) {
        const char* code = out.result == SetValueResult::UnknownSetting ? "unknown_setting"
                           : out.result == SetValueResult::ReadOnly ? "read_only"
                           : out.result == SetValueResult::BadType ? "bad_type"
                           : out.result == SetValueResult::OutOfRange ? "out_of_range"
                           : out.result == SetValueResult::UnsupportedValue ? "unsupported_value"
                           : out.result == SetValueResult::DependencyViolation
                               ? "dependency_violation"
                               : "internal";
        SendError(client, reqId, code,
                  out.detail.empty() ? std::string("change refused") : out.detail);
        return;
    }
    Json ack = Json::OfObj();
    ack.Set("type", Json::OfStr("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", *id);
    ack.Set("requested", *value);
    ack.Set("effective", settings_->GetEffective(id->text));
    ack.Set("pending", Json::OfBool(out.pending));
    ack.Set("restart", Json::OfStr(out.restart));
    if (!out.detail.empty()) ack.Set("detail", Json::OfStr(out.detail));
    {
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, ack);
    }
    // Every connected client sees the authoritative change, not just the requester.
    BroadcastChanged(id->text, reqId);
    if (!out.restart.empty()) BroadcastRestartRequired(out.restart, id->text);
}

void ControlServer::HandleResetDefaults(Client* client, const Json* reqId) {
    SetOutcome out = settings_->ResetDefaults();
    if (out.result != SetValueResult::Ok) {
        SendError(client, reqId, "internal", out.detail.empty() ? "reset failed" : out.detail);
        return;
    }
    Json ack = Json::OfObj();
    ack.Set("type", Json::OfStr("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", Json::OfStr("*reset"));
    ack.Set("requested", Json::OfNull());
    ack.Set("effective", Json::OfNull());
    ack.Set("pending", Json::OfBool(out.pending));
    ack.Set("restart", Json::OfStr(out.restart));
    {
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, ack);
    }
    // Reset touches many settings; one full-state broadcast is cheaper and
    // cannot drift from what actually applied.
    BroadcastJson(StateDoc());
    if (!out.restart.empty()) BroadcastRestartRequired(out.restart, "*reset");
}

void ControlServer::HandleSetPreset(Client* client, const Json& doc, const Json* reqId) {
    const Json* name = doc.Find("name");
    if (!name || !name->IsString()) {
        SendError(client, reqId, "bad_message", "set_preset requires {name: string}");
        return;
    }
    SetOutcome out = settings_->ApplyPreset(name->text);
    if (out.result != SetValueResult::Ok) {
        const char* code = out.result == SetValueResult::OutOfRange ? "out_of_range" : "internal";
        SendError(client, reqId, code,
                  out.detail.empty() ? std::string("preset refused") : out.detail);
        return;
    }
    Json ack = Json::OfObj();
    ack.Set("type", Json::OfStr("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", Json::OfStr("*preset:" + name->text));
    ack.Set("pending", Json::OfBool(out.pending));
    ack.Set("restart", Json::OfStr(out.restart));
    {
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, ack);
    }
    BroadcastJson(StateDoc());
    if (!out.restart.empty()) BroadcastRestartRequired(out.restart, "*preset");
}

void ControlServer::HandleExportProfile(Client* client, const Json* reqId) {
    Json profile;
    std::string err;
    if (!Json::Parse(settings_->ExportProfile(), profile, err)) {
        SendError(client, reqId, "internal", "profile serialization failed");
        return;
    }
    Json doc = Json::OfObj();
    doc.Set("type", Json::OfStr("profile"));
    if (reqId && reqId->IsNumber()) doc.Set("req", *reqId);
    doc.Set("profile", std::move(profile));
    std::lock_guard<std::mutex> lock(client->write_mutex);
    SendJsonLocked(client, doc);
}

void ControlServer::HandleImportProfile(Client* client, const Json& doc, const Json* reqId) {
    const Json* profile = doc.Find("profile");
    if (!profile || !profile->IsObject()) {
        SendError(client, reqId, "bad_message", "import_profile requires {profile: object}");
        return;
    }
    auto outcomes = settings_->ImportProfile(profile->Dump(), true);
    bool anyRejected = false;
    std::string firstReason;
    for (const auto& o : outcomes) {
        if (o.result != SetValueResult::Ok && o.result != SetValueResult::UnknownSetting &&
            o.result != SetValueResult::ReadOnly) {
            anyRejected = true;
            if (firstReason.empty()) firstReason = o.detail;
        }
    }
    if (outcomes.size() == 1 && outcomes[0].result != SetValueResult::Ok) {
        // Whole-profile rejection (bad JSON shape, newer schema).
        const char* code = outcomes[0].result == SetValueResult::UnsupportedValue
                               ? "unsupported_value"
                               : "bad_message";
        SendError(client, reqId, code, outcomes[0].detail);
        return;
    }
    if (anyRejected) {
        SendError(client, reqId, "unsupported_value",
                  "profile contained rejected values: " + firstReason);
        return;
    }
    Json ack = Json::OfObj();
    ack.Set("type", Json::OfStr("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", Json::OfStr("*profile"));
    ack.Set("pending", Json::OfBool(false));
    ack.Set("restart", Json::OfStr(""));
    {
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, ack);
    }
    BroadcastJson(StateDoc());
}

void ControlServer::BroadcastJson(const Json& doc) {
    std::vector<std::shared_ptr<Client>> snapshot;
    {
        std::lock_guard<std::mutex> lock(clients_mutex_);
        snapshot = clients_;
    }
    for (const auto& c : snapshot) {
        if (c->dead.load(std::memory_order_acquire)) continue;
        {
            std::lock_guard<std::mutex> wl(c->write_mutex);
            // Load under write_mutex, which ClientLoop also takes when it
            // exchanges+closes the fd: the shutdown below can then never hit
            // an fd that was already closed and reused by another thread.
            PlatformSocket s = c->sock.load(std::memory_order_acquire);
            if (s == kInvalidSocket) continue;
            if (!c->handshaken) continue;  // never broadcast before hello
            if (SendJsonLocked(c.get(), doc)) continue;
            // The send failed (slow client hit its budget): wake the client's
            // blocked read so its thread exits and reaps promptly instead of
            // taxing every later broadcast for the full idle timeout.
            PlatformShutdownSocket(s);
        }
    }
}

void ControlServer::BroadcastChanged(const std::string& id, const Json* reqId) {
    Json doc = Json::OfObj();
    doc.Set("type", Json::OfStr("changed"));
    if (reqId && reqId->IsNumber()) doc.Set("req", *reqId);
    doc.Set("id", Json::OfStr(id));
    doc.Set("requested", settings_->GetRequested(id));
    doc.Set("effective", settings_->GetEffective(id));
    doc.Set("pending", Json::OfBool(settings_->IsPending(id)));
    BroadcastJson(doc);
}

void ControlServer::BroadcastRestartRequired(const std::string& level, const std::string& id) {
    Json doc = Json::OfObj();
    doc.Set("type", Json::OfStr("restart_required"));
    doc.Set("level", Json::OfStr(level));
    doc.Set("id", Json::OfStr(id));
    BroadcastJson(doc);
}

}  // namespace cbpp
