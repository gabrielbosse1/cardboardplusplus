// Real loopback sockets: broadcast concurrently with client disconnect/reap and
// server shutdown. Run with ASan/TSan where supported; no SteamVR or GPU.
#include "ControlServer.h"
#include "Platform.h"
#include <atomic>
#include <cstdio>
#include <thread>

int main() {
    using namespace cbpp;
    if (!PlatformStartupNetworking()) return 2;
    // Ask the OS for an ephemeral port rather than depending on a fixed port.
    PlatformSocket probe = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (probe == kInvalidSocket) return 2;
    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = 0;
    if (bind(probe, (sockaddr*)&addr, sizeof(addr)) != 0) return 2;
    PlatformSockLen len = sizeof(addr);
    if (getsockname(probe, (sockaddr*)&addr, &len) != 0) return 2;
    const auto port = ntohs(addr.sin_port);
    PlatformCloseSocket(probe);
    DriverSettings settings("");
    for (int cycle = 0; cycle < 3; ++cycle) {
        ControlServer server;
        if (!server.Start(port, &settings, "stress")) return 3;
        std::atomic<bool> done{false};
        std::thread broadcaster([&] {
            Json msg = Json::OfObj();
            msg.Set("type", Json::OfStr("stress"));
            while (!done.load()) server.BroadcastJson(msg);
        });
        for (int i = 0; i < 100; ++i) {
            PlatformSocket s = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
            if (s == kInvalidSocket) return 4;
            if (connect(s, (sockaddr*)&addr, sizeof(addr)) == 0) {
                // Some clients handshake while broadcasts are in flight.
                const char hello[] = "\x1d\x00\x00\x00{\"type\":\"hello\",\"protocol\":2}";
                send(s, hello, sizeof(hello) - 1, MSG_NOSIGNAL);
            }
            PlatformShutdownSocket(s);
            PlatformCloseSocket(s);
        }
        server.Stop(); // also races an active broadcaster
        done.store(true);
        broadcaster.join();
    }
    std::puts("control lifetime stress passed");
}
