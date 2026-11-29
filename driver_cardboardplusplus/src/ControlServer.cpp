#include "ControlServer.h"
#include <chrono>
#include <cstring>

namespace cbpp {
namespace {

constexpr uint32_t kRecvTimeoutMs = 60000;   // idle client reaping
constexpr uint32_t kSendTimeoutMs = 2000;    // slow-client bound per send

bool SendAll(PlatformSocket sock, const char* data, size_t len, uint32_t timeout_ms) {
    struct timeval tv;
    tv.tv_sec = timeout_ms / 1000;
    tv.tv_usec = (timeout_ms % 1000) * 1000;
    setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, (const char*)&tv, sizeof(tv));
    size_t sent = 0;
    while (sent < len) {
        int n = send(sock, data + sent, (int)(len - sent), 0);
        if (n <= 0) {
            int err = PlatformSocketError();
            if (PlatformInterrupted(err)) continue;
            return false;
        }
        sent += (size_t)n;
    }
    return true;
}

bool RecvAll(PlatformSocket sock, char* data, size_t len) {
    size_t got = 0;
    while (got < len) {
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
        listen_sock_ = kInvalidSocket;
    }
    if (accept_thread_.joinable()) accept_thread_.join();
    std::vector<Client*> snapshot;
    {
        std::lock_guard<std::mutex> lock(clients_mutex_);
        snapshot = clients_;
        clients_.clear();
    }
    for (Client* c : snapshot) {
        // shutdown() wakes a recv() blocked on another thread; close() alone
        // leaves the blocked read stuck on POSIX.
        if (c->sock != kInvalidSocket) PlatformShutdownSocket(c->sock);
        PlatformCloseSocket(c->sock);
        c->sock = kInvalidSocket;
    }
    // Accept thread is already joined, so no ReapDeadClients can race these
    // joins; dead clients exited their loop already.
    for (Client* c : snapshot) {
        if (c->thread.joinable()) c->thread.join();
        delete c;
    }
}

size_t ControlServer::client_count() {
    std::lock_guard<std::mutex> lock(clients_mutex_);
    size_t n = 0;
    for (Client* c : clients_) n += c->dead.load(std::memory_order_acquire) ? 0 : 1;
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
        auto* client = new Client();
        client->sock = s;
        {
            uint32_t ms = kRecvTimeoutMs;
            struct timeval tv;
            tv.tv_sec = ms / 1000;
            tv.tv_usec = (ms % 1000) * 1000;
            setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, (const char*)&tv, sizeof(tv));
        }
        {
            std::lock_guard<std::mutex> lock(clients_mutex_);
            clients_.push_back(client);
        }
        client->thread = std::thread(&ControlServer::ClientLoop, this, client);
        ReapDeadClients();
    }
}

// Joins and deletes dead clients. Only the accept thread runs this, so each
// Client is joined and freed by exactly one thread over its lifetime.
void ControlServer::ReapDeadClients() {
    std::vector<Client*> dead;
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
    for (Client* c : dead) {
        if (c->thread.joinable()) c->thread.join();
        delete c;
    }
}

bool ControlServer::ReadFrame(Client* client, std::string& payload, std::string& err) {
    char header[4];
    if (!RecvAll(client->sock, header, 4)) return false;
    uint32_t len = ReadU32Le(header);
    if (len < 2 || len > kMaxFrameBytes) {
        err = "invalid frame length";
        return false;
    }
    payload.resize(len);
    if (!RecvAll(client->sock, &payload[0], len)) {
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
        std::string payload, err;
        if (!ReadFrame(client, payload, err)) {
            break;
        }
        Dispatch(client, payload);
    }
    PlatformCloseSocket(client->sock);
    client->sock = kInvalidSocket;
    // Flag dead and exit; the accept thread owns joining and deletion (see
    // ReapDeadClients), so a self-deleting thread object can never race Stop().
    client->dead.store(true, std::memory_order_release);
}

void ControlServer::SendError(Client* client, const Json* reqId, const char* code,
                              const std::string& message) {
    Json doc = Json::Obj();
    doc.Set("type", Json::Str("error"));
    if (reqId && reqId->IsNumber()) doc.Set("req", *reqId);
    doc.Set("code", Json::Str(code));
    doc.Set("message", Json::Str(message));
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
        Json e = Json::Obj();
        e.Set("type", Json::Str("error"));
        if (reqId && reqId->IsNumber()) e.Set("req", *reqId);
        e.Set("code", Json::Str("unsupported_version"));
        e.Set("message", Json::Str("driver speaks protocol " + std::to_string(kProtocolVersion) +
                                   ", client sent " + std::to_string(peerVersion)));
        Json detail = Json::Obj();
        detail.Set("driver_protocol", Json::Int(kProtocolVersion));
        detail.Set("client_protocol", Json::Int(peerVersion));
        detail.Set("hint", Json::Str(peerVersion < kProtocolVersion
                                         ? "update the bridge"
                                         : "update the SteamVR driver"));
        e.Set("detail", std::move(detail));
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, e);
        // Wake the client loop out of its blocked recv so it can flag itself
        // dead and be reaped.
        if (client->sock != kInvalidSocket) PlatformShutdownSocket(client->sock);
        PlatformCloseSocket(client->sock);
        client->sock = kInvalidSocket;
        return;
    }
    client->handshaken = true;
    client->protocol_version = peerVersion;
    Json reply = Json::Obj();
    reply.Set("type", Json::Str("hello_reply"));
    if (reqId && reqId->IsNumber()) reply.Set("req", *reqId);
    reply.Set("protocol", Json::Int(kProtocolVersion));
    reply.Set("ok", Json::Bool(true));
    reply.Set("driver_version", Json::Str(driver_version_));
    reply.Set("schema_version", Json::Int(DriverSettings::kSchemaVersion));
    reply.Set("recovered_from_corrupt_settings", Json::Bool(settings_->WasRecoveredFromCorrupt()));
    std::lock_guard<std::mutex> lock(client->write_mutex);
    SendJsonLocked(client, reply);
}

Json ControlServer::CapabilitiesDoc() const {
    Json doc = Json::Obj();
    doc.Set("type", Json::Str("capabilities"));
    doc.Set("schema_version", Json::Int(DriverSettings::kSchemaVersion));
    Json arr = Json::Arr();
    for (const auto& d : settings_->Schema()) {
        Json s = Json::Obj();
        s.Set("id", Json::Str(d.id));
        s.Set("label", Json::Str(d.label_en));
        s.Set("label_pt_br", Json::Str(d.label_pt));
        s.Set("description", Json::Str(d.desc_en));
        s.Set("description_pt_br", Json::Str(d.desc_pt));
        const char* ty = d.type == SettingType::Bool ? "bool"
                         : d.type == SettingType::Int ? "int"
                         : d.type == SettingType::Float ? "float"
                                                        : "enum";
        s.Set("type", Json::Str(ty));
        s.Set("apply_mode", Json::Str(ApplyModeWire(d.apply_mode)));
        s.Set("read_only", Json::Bool(d.read_only));
        if (d.type == SettingType::Int) {
            s.Set("min", Json::Int(d.min_int));
            s.Set("max", Json::Int(d.max_int));
            s.Set("step", Json::Int(d.step_int));
            s.Set("recommended", Json::Int(d.default_int));
        } else if (d.type == SettingType::Float) {
            s.Set("min", Json::Real(d.min_float));
            s.Set("max", Json::Real(d.max_float));
            s.Set("step", Json::Real(d.step_float));
            s.Set("recommended", Json::Real(d.default_float));
        } else if (d.type == SettingType::Enum) {
            Json opts = Json::Arr();
            for (const auto& o : d.options) {
                Json opt = Json::Obj();
                opt.Set("value", Json::Str(o.value));
                opt.Set("supported", Json::Bool(o.supported));
                if (!o.reason.empty()) opt.Set("reason", Json::Str(o.reason));
                opts.array.push_back(std::move(opt));
            }
            s.Set("options", std::move(opts));
            s.Set("recommended", Json::Str(d.default_string));
        } else {
            s.Set("recommended", Json::Bool(d.default_bool));
        }
        if (!d.depends_on.empty()) {
            Json dep = Json::Obj();
            dep.Set("id", Json::Str(d.depends_on));
            dep.Set("equals", d.depends_equal);
            s.Set("depends_on", std::move(dep));
        }
        arr.array.push_back(std::move(s));
    }
    doc.Set("settings", std::move(arr));
    return doc;
}

Json ControlServer::StateDoc() const {
    Json doc = Json::Obj();
    doc.Set("type", Json::Str("state"));
    Json arr = Json::Arr();
    for (const auto& d : settings_->Schema()) {
        Json s = Json::Obj();
        s.Set("id", Json::Str(d.id));
        s.Set("requested", settings_->GetRequested(d.id));
        s.Set("effective", settings_->GetEffective(d.id));
        s.Set("pending", Json::Bool(settings_->IsPending(d.id)));
        s.Set("apply_mode", Json::Str(ApplyModeWire(d.apply_mode)));
        arr.array.push_back(std::move(s));
    }
    doc.Set("settings", std::move(arr));
    doc.Set("recovered_from_corrupt_settings", Json::Bool(settings_->WasRecoveredFromCorrupt()));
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
    Json ack = Json::Obj();
    ack.Set("type", Json::Str("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", *id);
    ack.Set("requested", *value);
    ack.Set("effective", settings_->GetEffective(id->text));
    ack.Set("pending", Json::Bool(out.pending));
    ack.Set("restart", Json::Str(out.restart));
    {
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, ack);
    }
    // Every connected client sees the authoritative change, not just the requester.
    BroadcastChanged(id->text);
    if (!out.restart.empty()) BroadcastRestartRequired(out.restart, id->text);
}

void ControlServer::HandleResetDefaults(Client* client, const Json* reqId) {
    SetOutcome out = settings_->ResetDefaults();
    if (out.result != SetValueResult::Ok) {
        SendError(client, reqId, "internal", out.detail.empty() ? "reset failed" : out.detail);
        return;
    }
    Json ack = Json::Obj();
    ack.Set("type", Json::Str("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", Json::Str("*reset"));
    ack.Set("requested", Json::Null());
    ack.Set("effective", Json::Null());
    ack.Set("pending", Json::Bool(out.pending));
    ack.Set("restart", Json::Str(out.restart));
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
    Json ack = Json::Obj();
    ack.Set("type", Json::Str("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", Json::Str("*preset:" + name->text));
    ack.Set("pending", Json::Bool(out.pending));
    ack.Set("restart", Json::Str(out.restart));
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
    Json doc = Json::Obj();
    doc.Set("type", Json::Str("profile"));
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
    Json ack = Json::Obj();
    ack.Set("type", Json::Str("ack"));
    if (reqId && reqId->IsNumber()) ack.Set("req", *reqId);
    ack.Set("id", Json::Str("*profile"));
    ack.Set("pending", Json::Bool(false));
    ack.Set("restart", Json::Str(""));
    {
        std::lock_guard<std::mutex> lock(client->write_mutex);
        SendJsonLocked(client, ack);
    }
    BroadcastJson(StateDoc());
}

void ControlServer::BroadcastJson(const Json& doc) {
    std::vector<Client*> snapshot;
    {
        std::lock_guard<std::mutex> lock(clients_mutex_);
        snapshot = clients_;
    }
    for (Client* c : snapshot) {
        if (c->dead.load(std::memory_order_acquire)) continue;
        std::lock_guard<std::mutex> wl(c->write_mutex);
        if (c->sock == kInvalidSocket) continue;
        if (!c->handshaken) continue;  // never broadcast before hello
        SendJsonLocked(c, doc);
    }
}

void ControlServer::BroadcastChanged(const std::string& id) {
    Json doc = Json::Obj();
    doc.Set("type", Json::Str("changed"));
    doc.Set("id", Json::Str(id));
    doc.Set("requested", settings_->GetRequested(id));
    doc.Set("effective", settings_->GetEffective(id));
    doc.Set("pending", Json::Bool(settings_->IsPending(id)));
    BroadcastJson(doc);
}

void ControlServer::BroadcastRestartRequired(const std::string& level, const std::string& id) {
    Json doc = Json::Obj();
    doc.Set("type", Json::Str("restart_required"));
    doc.Set("level", Json::Str(level));
    doc.Set("id", Json::Str(id));
    BroadcastJson(doc);
}

}  // namespace cbpp
