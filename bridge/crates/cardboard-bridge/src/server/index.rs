/// Plain-text endpoint guide served at GET /. Documents every REST route with
/// shapes and a curl example; the single place external callers look first.
pub const ENDPOINT_INDEX: &str = "\
Cardboard++ — REST control plane
================================

The bridge runs its control logic (driver heartbeat, phone telemetry, config
push) in a UI-independent core. This server exposes that core over plain
HTTP + JSON on 127.0.0.1. It never touches the encoded video stream (UDP 42069).

Endpoints
---------
GET  /health   {\"ok\":true,\"app_version\":\"...\"}
  GET  /status   live status snapshot (driver/phone/encoder, fps, hands, ...)
  GET  /logs?n=50  newest-first log lines
   GET  /preview   local-preview driver streaming stats (always on, no toggle)
   POST /settings push stream settings to the driver:

         curl -X POST 127.0.0.1:8567/settings \
              -H \"Content-Type: application/json\" \
              -d '{\"width\":2880,\"height\":1620,\"fps\":60,\"bitrate\":20,\"encoder\":\"gpu\"}'

        encoder: \"gpu\" (driver picks AMF/NVENC/QSV) | \"cpu\" (libx264)
        fields are optional; missing ones keep the currently applied session values.

GET  /settings/state  the driver-owned settings plane (protocol v2 over TCP 42075):
       status machine (connecting/handshaking/loading_*/ready/offline/incompatible/error),
       stale flag, restart level, and one row per driver-reported setting
       (schema metadata + requested/effective/pending).
POST /settings/set    {\"id\":\"stream.width\",\"value\":2560} -> the driver's ack
       (requested/effective/pending/restart). Refused while offline (HTTP 503).
POST /settings/reset  restore driver defaults (authoritative).
POST /settings/preset {\"name\":\"potato|balanced|quality\"} (authoritative).
GET  /settings/profile   export the driver's portable profile document.
POST /settings/profile   import a profile document ({\"profile\":{...}}).

GET  /audio    persisted audio settings + live audio state:
       {\"settings\":{\"playback_enabled\":true,\"phone_mic_enabled\":false,
        \"quality\":\"auto\",\"bandwidth_management\":true,\"network_monitor\":true,
        \"capture_endpoint\":\"\"},
        \"audio_stream_active\":bool,\"mic_stream_active\":bool,
        \"phone_mic_state\":0-6,\"virtual_mic_name\":\"...\",
        \"virtual_mic_setup_url\":\"\" (official download page of a missing
        component, e.g. VB-CABLE on Windows)}
POST /audio    merge audio settings (missing fields keep current values):
       curl -X POST 127.0.0.1:8567/audio -H \"Content-Type: application/json\" \\
            -d '{\"playback_enabled\":true,\"phone_mic_enabled\":false,\"quality\":\"auto\"}'
       quality: auto (64 kbps) | low (32) | medium (96) | high (128); anything
       else is refused with 400. capture_endpoint: an id from
       /audio/capabilities outputs, or \"\" for the system default output.
GET  /audio/capabilities  live audio capabilities: codecs, rates, channels,
       quality presets, output devices (stable ids, default flag), current
       selection + whether it is present, capture status, mic backend.
GET  /audio/vbcable       VB-CABLE setup state (Windows tutorial).
POST /audio/vbcable       {\"action\":\"download|cancel|open_installer|open_folder|
       open_website|open_sound_settings|install_finished|restart_later|
       start_over\"} (explicit user actions; nothing runs automatically).
GET  /network_metrics  continuous network monitor snapshot:
       per-direction bitrate (now/avg/peak), RTT, jitter, loss, underruns,
       headroom lower bound + confidence, chart histories.

Port: set CARDBOARD_BRIDGE_PORT to override (default 8567).
";
