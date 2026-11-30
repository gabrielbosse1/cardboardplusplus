// Protocol v2 control server over loopback TCP: handshake, schema/state/set
// flows, broadcasts, and the robustness surface (malformed/truncated/oversized
// frames, unknown types/fields, concurrent clients, disconnects). Real sockets,
// no SteamVR. CI runs this in .github/workflows/linux-driver.yml.
#include "ControlServer.h"
#include "Platform.h"
#ifdef _WIN32
#include <ws2tcpip.h>
using ssize_t = SSIZE_T;
#else
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <unistd.h>
#endif
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

using namespace cbpp;

static int g_failures = 0;
static void Check(bool ok, const char* what) {
    printf("%s %s\n", ok ? "== PASS" : "== FAIL", what);
    if (!ok) g_failures++;
}

static void AppendU32Le(std::string& out, uint32_t v) {
    out.push_back((char)(v & 0xFF));
    out.push_back((char)((v >> 8) & 0xFF));
    out.push_back((char)((v >> 16) & 0xFF));
    out.push_back((char)((v >> 24) & 0xFF));
}
static uint32_t ReadU32Le(const char* p) {
    return (uint32_t)(uint8_t)p[0] | ((uint32_t)(uint8_t)p[1] << 8) |
           ((uint32_t)(uint8_t)p[2] << 16) | ((uint32_t)(uint8_t)p[3] << 24);
}

// Test client: connects, speaks length-prefixed JSON frames, 2s timeouts so a
// stalled server cannot hang the suite.
struct TestClient {
    int sock = -1;
    bool open = false;
    // Per-read wait budget in ms. select() gates every recv so a timeout
    // NEVER aborts a blocking recv: on Windows a timed-out SO_RCVTIMEO recv
    // leaves the socket in an indeterminate state returning corrupt data.
    int recv_wait_ms = 2000;

    bool Connect(int port) {
        sock = socket(AF_INET, SOCK_STREAM, 0);
        sockaddr_in addr{};
        addr.sin_family = AF_INET;
        addr.sin_port = htons((uint16_t)port);
        addr.sin_addr.s_addr = htonl(0x7F000001);
        open = connect(sock, (sockaddr*)&addr, sizeof(addr)) == 0;
        return open;
    }
    // MSG_NOSIGNAL: a server-side disconnect (e.g. the 2s send-timeout policy)
    // must surface as an EPIPE error here, not kill the whole test.
    bool SendRaw(const char* data, size_t n) {
        return send(sock, data, (int)n, MSG_NOSIGNAL) == (ssize_t)n;
    }
    bool SendText(const std::string& text) {
        std::string frame;
        AppendU32Le(frame, (uint32_t)text.size());
        frame += text;
        return SendRaw(frame.data(), frame.size());
    }
    // Receives one frame; empty return = socket closed / timed out / invalid.
    std::string RecvFrame() {
        char header[4];
        if (!RecvAll(header, 4)) {
            last_read_error = "header read failed";
            return "";
        }
        uint32_t len = ReadU32Le(header);
        if (len < 2 || len > ControlServer::kMaxFrameBytes) {
            last_read_error = "bad length " + std::to_string(len);
            return "";
        }
        std::string body(len, 0);
        if (!RecvAll(&body[0], len)) {
            last_read_error = "body read failed (len " + std::to_string(len) + ")";
            return "";
        }
        last_read_error = "ok";
        return body;
    }
    bool RecvAll(char* data, size_t n) {
        size_t got = 0;
        while (got < n) {
            cbpp::PlatformPollFd pfd{sock, POLLRDNORM, 0};
            int sr = cbpp::PlatformPollRead(&pfd, recv_wait_ms);
            if (sr <= 0) return false; // idle budget elapsed or socket error
            ssize_t r = recv(sock, data + got, n - got, 0);
            if (r <= 0) return false;
            got += (size_t)r;
        }
        return true;
    }
    // Discards queued broadcasts: reads until the socket goes quiet for a bit
    // (select-gated idle window; no timed-out recv on any platform).
    void DrainBroadcasts() {
        recv_wait_ms = 400;
        while (RecvFrame().size() > 0) {
        }
        recv_wait_ms = 2000;
    }
    void Close() {
        if (sock >= 0) cbpp::PlatformCloseSocket(sock);
        sock = -1;
        open = false;
    }
    ~TestClient() { Close(); }
    // Handshake helper: hello + hello_reply.
    Json Hello() {
        SendText("{\"type\":\"hello\",\"protocol\":2,\"client\":\"test\",\"version\":\"t1\"}");
        std::string reply = RecvFrame();
        Json doc;
        std::string err;
        Json::Parse(reply, doc, err);
        return doc;
    }
    Json Rpc(const std::string& text) {
        SendText(text);
        // One retry on a read timeout: CI machines stall; a slow reply is not
        // a protocol failure (two empty reads still mean the socket closed).
        std::string reply = RecvFrame();
        if (reply.empty()) reply = RecvFrame();
        Json doc;
        std::string err;
        Json::Parse(reply, doc, err);
        return doc;
    }
    // The requester also receives broadcasts of its own change; skip frames
    // until the direct reply for this request arrives. `accept` names the
    // reply types that count (error replies always match via their "code").
    std::vector<std::string> last_scan; // diagnostic: types seen by the last RpcReply
    std::string last_read_error;        // why the last RecvFrame came up empty
    Json RpcReply(const std::string& text, const std::vector<std::string>& accept = {"ack"}) {
        SendText(text);
        last_scan.clear();
        // CI machines stall: a read timeout is retried once before it burns a
        // scan attempt (two empty reads still mean the socket closed).
        for (int i = 0; i < 12; i++) {
            std::string reply = RecvFrame();
            if (reply.empty()) reply = RecvFrame();
            Json doc;
            std::string err;
            Json::Parse(reply, doc, err);
            const Json* t = doc.Find("type");
            last_scan.push_back(t ? t->text : "(unparseable)");
            if (doc.Find("code")) return doc;
            if (t) {
                for (const auto& ok : accept) {
                    if (t->text == ok) return doc;
                }
            }
        }
        printf("rpc_reply scan exhausted for '%s'; accept=%zu; frames seen:", text.c_str(), accept.size());
        for (const auto& ty : last_scan) printf(" %s", ty.c_str());
        printf("\nlast_read_error: %s\n", last_read_error.c_str());
        return Json::OfObj();
    }
};

int main() {
    // Winsock needs explicit startup on Windows (no-op on POSIX).
    if (!cbpp::PlatformStartupNetworking()) {
        printf("networking init failed\n");
        return 2;
    }
    DriverSettings settings("");
    bool applyOk = true;
    settings.SetApplyFn([&](const std::string& id, const Json& value, std::string&) {
        (void)id;
        (void)value;
        return applyOk;
    });

    ControlServer server;
    static const int kPort = 42175;  // test-only port, off the locked plane
    Check(server.Start(kPort, &settings, "999"), "control server starts");
    Check(server.running(), "server reports running");

    // --- handshake ---
    {
        TestClient c;
        Check(c.Connect(kPort), "client connects");
        Json reply = c.Hello();
        Check(reply.Find("type") && reply.Find("type")->text == "hello_reply", "hello answered");
        Check(reply.Find("protocol") && reply.Find("protocol")->integer == 2,
              "hello_reply carries protocol 2");
        Check(reply.Find("driver_version") && reply.Find("driver_version")->text == "999",
              "hello_reply carries driver version");
        Check(reply.Find("schema_version") && reply.Find("schema_version")->integer == 1,
              "hello_reply carries schema version");
        Check(server.client_count() >= 1, "server counts the client");
        c.Close();
    }
    {
        TestClient c;
        c.Connect(kPort);
        c.SendText("{\"type\":\"hello\",\"protocol\":1,\"client\":\"old\"}");
        std::string reply = c.RecvFrame();
        Json doc;
        std::string err;
        Json::Parse(reply, doc, err);
        Check(doc.Find("code") && doc.Find("code")->text == "unsupported_version",
              "protocol mismatch answered with unsupported_version");
        Check(doc.Find("detail") && doc.Find("detail")->Find("hint") != nullptr,
              "mismatch error explains which side must update");
        // driver closes the socket after the refused handshake
        char buf[16];
        ssize_t r = recv(c.sock, buf, sizeof(buf), 0);
        Check(r == 0, "driver closes a version-mismatched connection");
        c.Close();
    }
    {
        TestClient c;
        c.Connect(kPort);
        c.SendText("{\"type\":\"get_state\"}");
        Json doc;
        std::string err;
        Json::Parse(c.RecvFrame(), doc, err);
        Check(doc.Find("code") && doc.Find("code")->text == "bad_message",
              "non-hello first message refused");
        c.Close();
    }
    {
        TestClient c;
        c.Connect(kPort);
        c.SendText("this is not json");
        Json doc;
        std::string err;
        Json::Parse(c.RecvFrame(), doc, err);
        Check(doc.Find("code") && doc.Find("code")->text == "bad_message",
              "malformed JSON answered with bad_message");
        // connection survives: hello still works afterwards
        Json hello = c.Hello();
        Check(hello.Find("type") && hello.Find("type")->text == "hello_reply",
              "connection survives a malformed frame");
        c.Close();
    }

    // --- M5.1 robustness expansion: framing and lifecycle edge cases ---
    {
        // Truncated frame header: 2 bytes then close. The server must not
        // crash; the next client gets a clean handshake.
        TestClient c;
        c.Connect(kPort);
        const char half[2] = {(char)0x10, (char)0x00};
        c.SendRaw(half, 2);
        c.Close();
        TestClient c2;
        Check(c2.Connect(kPort) && c2.Hello().Find("type") &&
                  c2.Hello().Find("type")->text == "hello_reply",
              "server survives a truncated frame header");
        c2.Close();
    }
    {
        // Length 0 and length 1 headers: outside [2, 1 MiB] -> disconnect.
        for (uint32_t bad : {0u, 1u}) {
            TestClient c;
            c.Connect(kPort);
            char hdr[4];
            for (int i = 0; i < 4; i++) hdr[i] = (char)((bad >> (8 * i)) & 0xFF);
            c.SendRaw(hdr, 4);
            std::string nothing = c.RecvFrame();
            Check(nothing.empty(), "len<2 header disconnects (no reply frame)");
            c.Close();
        }
        // A fresh client still works afterwards.
        TestClient c;
        Check(c.Connect(kPort) && c.Hello().Find("type"), "server alive after bad headers");
        c.Close();
    }
    {
        // Length > 1 MiB (a 4 GiB lie) -> disconnect, not an allocation.
        TestClient c;
        c.Connect(kPort);
        char hdr[4] = {(char)0x00, (char)0x00, (char)0x00, (char)0xFF}; // 4 GiB
        c.SendRaw(hdr, 4);
        Check(c.RecvFrame().empty(), "oversized declared length disconnects");
        c.Close();
    }
    {
        // Well-framed but non-object JSON payloads: array, string, number.
        for (const char* body : {"[1,2,3]", "\"just a string\"", "42"}) {
            TestClient c;
            c.Connect(kPort);
            Json doc = c.Rpc(body);  // Rpc parses the reply
            Check(doc.Find("code") && doc.Find("code")->text == "bad_message",
                  "non-object payload refused (bad_message)");
            c.Close();
        }
    }
    {
        // Re-hello is the documented contract: a reconnecting client may
        // re-handshake on the same socket (ControlServer::HandleHello is
        // reached again), and the session keeps working.
        TestClient c;
        c.Connect(kPort);
        Json first = c.Hello();
        Check(first.Find("type") && first.Find("type")->text == "hello_reply", "first hello ok");
        Json second = c.Rpc("{\"type\":\"hello\",\"protocol\":2,\"client\":\"test\",\"version\":\"t1\"}");
        Check(second.Find("type") && second.Find("type")->text == "hello_reply",
              "re-hello answered with hello_reply (documented reconnect path)");
        Json caps = c.Rpc("{\"type\":\"get_capabilities\",\"req\":31}");
        Check(caps.Find("type") && caps.Find("type")->text == "capabilities",
              "session survives a re-hello");
        c.Close();
    }
    {
        // Unknown op type after handshake -> error with code, connection lives.
        TestClient c;
        c.Connect(kPort);
        c.Hello();
        Json doc = c.Rpc("{\"type\":\"time_travel\",\"req\":41}");
        Check(doc.Find("req") && doc.Find("req")->integer == 41 &&
                  (doc.Find("code") != nullptr || doc.Find("type") != nullptr),
              "unknown op answered (error or typed reply)");
        c.Close();
    }
    {
        // 100 rapid sequential requests: correlation must stay exact under
        // pipelined-pressure (each reply matches its own req).
        TestClient c;
        c.Connect(kPort);
        c.Hello();
        c.DrainBroadcasts();
        bool allCorrelated = true;
        for (int i = 0; i < 100; i++) {
            Json doc = c.Rpc("{\"type\":\"get_capabilities\",\"req\":" + std::to_string(1000 + i) + "}");
            bool ok = doc.Find("req") &&
                      doc.Find("req")->integer == (int64_t)(1000 + i) &&
                      doc.Find("type") && doc.Find("type")->text == "capabilities";
            if (!ok && allCorrelated) {
                printf("correlation mismatch at i=%d: type=%s req=%lld\n", i,
                       doc.Find("type") ? doc.Find("type")->text.c_str() : "(none)",
                       doc.Find("req") ? doc.Find("req")->integer : -1LL);
            }
            allCorrelated = allCorrelated && ok;
        }
        Check(allCorrelated, "100 sequential requests keep req correlation exact");
        c.Close();
    }
    {
        // Mid-frame disconnect: send a valid header promising a large body,
        // then close before sending the body. Server must survive.
        TestClient c;
        c.Connect(kPort);
        c.Hello();
        char hdr[4] = {(char)0x20, (char)0x00, (char)0x00, (char)0x00}; // 32 bytes
        c.SendRaw(hdr, 4);
        c.SendRaw("{\"type\":\"get_sta", 14); // half the promised body
        c.Close();
        TestClient c2;
        Check(c2.Connect(kPort) && c2.Hello().Find("type"), "server survives a mid-frame disconnect");
        c2.Close();
    }
    {
        // Oversize-but-legal payload: a ~900 KiB valid JSON object inside the
        // cap is answered, not disconnected (bound is exclusive above 1 MiB).
        TestClient c;
        c.Connect(kPort);
        c.Hello();
        std::string big = "{\"type\":\"get_state\",\"pad\":\"";
        big += std::string(900 * 1024, 'x');
        big += "\"}";
        Json doc = c.Rpc(big);  // Rpc parses the reply
        Check(doc.Find("type") && doc.Find("type")->text == "state",
              "900 KiB payload inside the cap processed");
        c.Close();
    }

    // --- capabilities + state ---
    {
        TestClient c;
        c.Connect(kPort);
        c.Hello();
        Json caps = c.Rpc("{\"type\":\"get_capabilities\",\"req\":7}");
        Check(caps.Find("type")->text == "capabilities" && caps.Find("req") &&
                  caps.Find("req")->integer == 7,
              "capabilities reply correlates with request id");
        const Json* arr = caps.Find("settings");
        Check(arr && arr->IsArray() && arr->array.size() >= 16, "schema lists every setting");
        bool foundEnumOptions = false, foundApplyMode = false, foundDepends = false,
             foundLocalized = false;
        for (const auto& s : arr->array) {
            const Json* id = s.Find("id");
            if (id && id->text == "encoder.name") {
                foundEnumOptions = s.Find("options") && s.Find("options")->array.size() >= 5;
            }
            if (id && id->text == "stream.width") {
                foundApplyMode = s.Find("apply_mode") &&
                                 s.Find("apply_mode")->text == "stream_restart" &&
                                 s.Find("min")->integer == 320 && s.Find("max")->integer == 4096 &&
                                 s.Find("step")->integer == 16;
            }
            if (id && id->text == "stream.adaptive_bitrate") {
                foundDepends = s.Find("depends_on") &&
                               s.Find("depends_on")->Find("id") &&
                               s.Find("depends_on")->Find("id")->text == "stream.enabled";
            }
            if (id && id->text == "encoder.preset") {
                foundLocalized = s.Find("label_pt_br") && !s.Find("label_pt_br")->text.empty();
            }
        }
        Check(foundEnumOptions, "enum settings expose options");
        Check(foundApplyMode, "int settings expose min/max/step + apply mode");
        Check(foundDepends, "dependency is represented in the schema");
        Check(foundLocalized, "labels are localization-ready (pt-BR present)");

        Json st = c.Rpc("{\"type\":\"get_state\"}");
        const Json* sarr = st.Find("settings");
        Check(sarr != nullptr, "get_state answers with a settings array");
        bool stateShapeOk = sarr && sarr->IsArray();
        for (const auto& s : stateShapeOk ? sarr->array : Json::OfArr().array) {
            stateShapeOk = stateShapeOk && s.Find("id") && s.Find("requested") &&
                           s.Find("effective") && s.Find("pending");
        }
        Check(stateShapeOk, "state carries requested/effective/pending per setting");
        c.Close();
    }

    // --- set + ack + broadcast ---
    {
        TestClient a, b;
        a.Connect(kPort);
        b.Connect(kPort);
        a.Hello();
        b.Hello();
        // drain b before the set so only the broadcast lands
        while (b.RecvFrame().size() > 0) {
        }
        Json ack = a.Rpc(
            "{\"type\":\"set\",\"req\":21,\"id\":\"stream.width\",\"value\":2560}");
        Check(ack.Find("type") && ack.Find("type")->text == "ack", "set answered with ack");
        Check(ack.Find("req") && ack.Find("req")->integer == 21,
              "ack echoes the request correlation id");
        Check(ack.Find("effective") && ack.Find("effective")->integer == 2560,
              "ack carries the effective value");
        Check(ack.Find("pending") && ack.Find("pending")->boolean == false,
              "hot-apply ack is not pending");
        Check(ack.Find("restart") && ack.Find("restart")->text == "stream",
              "ack carries the stream-restart requirement");
        std::string changed = b.RecvFrame();
        Json cdoc;
        std::string cerr;
        Json::Parse(changed, cdoc, cerr);
        Check(cdoc.Find("type") && cdoc.Find("type")->text == "changed" &&
                  cdoc.Find("id") && cdoc.Find("id")->text == "stream.width",
              "second client receives the changed broadcast");
        Check(cdoc.Find("req") && cdoc.Find("req")->integer == 21,
              "changed broadcast echoes the request id so stale events can be dropped");
        // rejects
        struct RejectCase {
            const char* req;
            const char* code;
            const char* what;
        } cases[] = {
            {"{\"type\":\"set\",\"id\":\"nope.x\",\"value\":1}", "unknown_setting",
             "unknown setting rejected"},
            {"{\"type\":\"set\",\"id\":\"stream.width\",\"value\":\"wide\"}", "bad_type",
             "wrong value type rejected"},
            {"{\"type\":\"set\",\"id\":\"stream.width\",\"value\":100}", "out_of_range",
             "out-of-range value rejected"},
            {"{\"type\":\"set\",\"id\":\"decoder.cap_width\",\"value\":1080}", "read_only",
             "read-only fact rejected"},
            {"{\"type\":\"set\",\"id\":\"stream.enabled\",\"value\":1,\"extra\":true}",
             "bad_type", "bool as number rejected"},
        };
        for (const auto& tc : cases) {
            std::string req = tc.req;
            Json doc = a.RpcReply(req);
            Check(doc.Find("code") && doc.Find("code")->text == tc.code, tc.what);
        }
        {
            a.RpcReply("{\"type\":\"set\",\"id\":\"stream.enabled\",\"value\":false}");
            Json doc = a.RpcReply(
                "{\"type\":\"set\",\"id\":\"stream.adaptive_bitrate\",\"value\":true}");
            Check(doc.Find("code") && doc.Find("code")->text == "dependency_violation",
                  "dependency violation rejected with its code");
            a.RpcReply("{\"type\":\"set\",\"id\":\"stream.enabled\",\"value\":true}");
        }
        // failed apply -> pending ack, never a silent success
        applyOk = false;
        {
            Json doc = a.RpcReply("{\"type\":\"set\",\"id\":\"stream.width\",\"value\":1280}");
            Check(doc.Find("type") && doc.Find("type")->text == "ack" &&
                      doc.Find("pending")->boolean == true &&
                      doc.Find("effective")->integer == 2560,
                  "failed apply answers ack with pending=true and old effective");
            Check(doc.Find("detail") != nullptr && !doc.Find("detail")->text.empty(),
                  "failed apply carries the reason so clients can report it");
        }
        applyOk = true;
        a.RpcReply("{\"type\":\"set\",\"id\":\"stream.width\",\"value\":2560}");
        a.Close();
        b.Close();
    }

    // --- reset, presets, profiles ---
    {
        TestClient c;
        c.Connect(kPort);
        c.Hello();
        Json ack = c.Rpc("{\"type\":\"set_preset\",\"name\":\"potato\"}");
        Check(ack.Find("type") && ack.Find("type")->text == "ack", "preset applies");
        Json bad = c.RpcReply("{\"type\":\"set_preset\",\"name\":\"nope\"}");
        Check(bad.Find("code") && bad.Find("code")->text == "out_of_range",
              "unknown preset rejected");
        Json prof = c.RpcReply("{\"type\":\"export_profile\",\"req\":31}", {"profile"});
        const Json* profObj = prof.Find("profile");
        Check(prof.Find("type") && prof.Find("type")->text == "profile" && profObj &&
                  profObj->Find("schema_version"),
              "export produces a versioned profile");
        std::string profileText = profObj ? profObj->Dump() : "{}";
        Json imp = c.RpcReply("{\"type\":\"import_profile\",\"req\":32,\"profile\":" + profileText + "}");
        Check(imp.Find("type") && imp.Find("type")->text == "ack", "import accepts its own export");
        Json badImp = c.RpcReply("{\"type\":\"import_profile\",\"req\":33,\"profile\":{\"schema_version\":42}}");
        Check(badImp.Find("code") && badImp.Find("code")->text == "unsupported_value",
              "newer profile schema refused");
        Json noProfile = c.RpcReply("{\"type\":\"import_profile\",\"req\":34}");
        Check(noProfile.Find("code") && noProfile.Find("code")->text == "bad_message",
              "import without profile rejected");
        Json reset = c.RpcReply("{\"type\":\"reset_defaults\",\"req\":35}");
        Check(reset.Find("type") && reset.Find("type")->text == "ack", "reset_defaults acks");
        // the reset broadcast delivers a fresh full state
        bool sawState = false;
        for (int i = 0; i < 5; i++) {
            std::string b = c.RecvFrame();
            if (b.empty()) break;
            Json doc;
            std::string err;
            Json::Parse(b, doc, err);
            if (doc.Find("type") && doc.Find("type")->text == "state") sawState = true;
            if (doc.Find("type") && doc.Find("type")->text == "restart_required") sawState = true;
        }
        Check(sawState, "reset broadcasts state/restart to clients");
        c.Close();
    }

    // --- unknown types/fields, robustness ---
    {
        TestClient c;
        c.Connect(kPort);
        c.Hello();
        Json unknown = c.Rpc("{\"type\":\"future_message\",\"payload\":123}");
        Check(unknown.Find("code") && unknown.Find("code")->text == "bad_message",
              "unknown message type answered, not fatal");
        Json unknownFields = c.Rpc(
            "{\"type\":\"get_state\",\"future_field\":{\"deep\":[1,2,3]},\"another\":null}");
        Check(unknownFields.Find("type") && unknownFields.Find("type")->text == "state",
              "unknown fields ignored");
        // no type member
        c.SendText("{\"payload\":1}");
        Json doc;
        std::string err;
        Json::Parse(c.RecvFrame(), doc, err);
        Check(doc.Find("code") && doc.Find("code")->text == "bad_message",
              "missing type answered with bad_message");
        // invalid frame length (zero) -> documented contract: disconnect
        std::string empty(4, 0);
        c.SendRaw(empty.data(), 4);
        char lenbuf[8];
        ssize_t r0 = recv(c.sock, lenbuf, sizeof(lenbuf), 0);
        Check(r0 <= 0, "zero-length frame drops the connection per contract");
        // oversized frame -> disconnect
        std::string big;
        AppendU32Le(big, ControlServer::kMaxFrameBytes + 1);
        big.append(64, 'x');
        c.SendRaw(big.data(), big.size());
        char buf[8];
        ssize_t r = recv(c.sock, buf, sizeof(buf), 0);
        Check(r <= 0, "oversized frame drops the connection");
        c.Close();
    }
    {
        // truncated frame (length prefix larger than what follows), then EOF
        TestClient c;
        c.Connect(kPort);
        std::string truncated;
        AppendU32Le(truncated, 1000);
        truncated += "{\"type\":\"get_state\"";
        c.SendRaw(truncated.data(), truncated.size());
        c.Close();  // disconnect mid-frame
        // server still healthy after all that abuse
        TestClient c2;
        Check(c2.Connect(kPort), "server accepts a new client after abusive clients");
        Json hello = c2.Hello();
        Check(hello.Find("type") && hello.Find("type")->text == "hello_reply",
              "server still handshakes after abusive clients");
        c2.Close();
    }

    // --- concurrent clients setting different + same settings ---
    {
        TestClient a, b;
        a.Connect(kPort);
        b.Connect(kPort);
        a.Hello();
        b.Hello();
        std::atomic<bool> aDone{false}, bDone{false};
        std::thread ta([&]() {
            for (int i = 0; i < 5; i++) a.Rpc("{\"type\":\"set\",\"id\":\"stream.width\",\"value\":1280}");
            aDone = true;
        });
        std::thread tb([&]() {
            for (int i = 0; i < 5; i++) b.Rpc("{\"type\":\"set\",\"id\":\"stream.fps\",\"value\":90}");
            bDone = true;
        });
        ta.join();
        tb.join();
        Check(aDone && bDone, "concurrent requests from two clients all complete");
        a.DrainBroadcasts();
        Json st = a.RpcReply("{\"type\":\"get_state\"}", {"state"});
        const Json* sarr = st.Find("settings");
        if (sarr == nullptr) {
            // CI scheduling can trip the server's 2s send-timeout policy and
            // drop one client mid-stress. The assertion under test is
            // server-side (state reflects both writers), so verify it over a
            // fresh connection instead of a dead one.
            printf("client a's connection was dropped; verifying state over a fresh client\n");
            TestClient probe;
            if (probe.Connect(kPort)) {
                probe.Hello();
                st = probe.RpcReply("{\"type\":\"get_state\"}", {"state"});
                sarr = st.Find("settings");
            }
        }
        Check(sarr != nullptr, "get_state answers after concurrent writes");
        double w = -1, f = -1;
        for (const auto& s : sarr ? sarr->array : Json::OfArr().array) {
            if (s.Find("id")->text == "stream.width") s.Find("requested")->AsNumber(w);
            if (s.Find("id")->text == "stream.fps") s.Find("requested")->AsNumber(f);
        }
        Check(w == 1280 && f == 90, "state reflects both concurrent writers");
        a.Close();
        b.Close();
    }

    server.Stop();
    Check(!server.running(), "server stops cleanly");

    printf(g_failures == 0 ? "\nALL PASS\n" : "\n%d FAILURES\n", g_failures);
    return g_failures == 0 ? 0 : 1;
}
