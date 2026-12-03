# Protocol — every message in CardboardPlusPlus

Authoritative list of the messages the code implements. Statuses:
**IMPLEMENTED** / **PARTIAL** (one side only) / **UNUSED** (defined, never
sent). There are no audio messages: the project does not stream audio.

## Locked UDP plane (CardboardWire.h ↔ net/mod.rs ↔ AppConstants.java)

| # | Message | Dir | Port | Encoding | Payload | Behavior | Status |
|---|---|---|---|---|---|---|---|
| 1 | Video (Annex-B H.264) | driver → phone | 42069 UDP | 4-byte BE length + bytes | Access unit, chunked at 1400 B | phone reassembles | IMPLEMENTED |
| 2 | Video preview copy | driver → bridge | 42069 UDP (localhost) | raw Annex-B datagrams | same | bridge pipes to ffmpeg | IMPLEMENTED |
| 3 | `CARDBOARD_DISCOVERY` / `CARDBOARD_PHONE_HELLO vN` | phone → driver | 42070 UDP | text | beacon every 500 ms | driver ACKs `ACK` + echoes `CARDBOARD_CAP W H` (applied encode size) | IMPLEMENTED |
| 4 | `ACK` | driver → phone | 42070 UDP | text, 3 bytes | — | discovery ack | IMPLEMENTED |
| 5 | `CARDBOARD_CAP W H` | phone → driver | 42070 UDP | text | decoder max size | clamp-only (scales down, never up); also echoed to phone | IMPLEMENTED |
| 6 | `BRIDGE_HELLO v1` | bridge → driver | 42070 UDP | text | every 500 ms | liveness | IMPLEMENTED |
| 7 | `BRIDGE_ACK v1 [version]` | driver → bridge | 42070 UDP | text | build count | flips connected pill; no capability/state payload | IMPLEMENTED (v1) |
| 8 | `BRIDGE_STATS fps= bitrate= frames= drops=` | driver → bridge | 42070 UDP | text | counters, on hello | preview readout | IMPLEMENTED |
| 9 | `BRIDGE_CFG fps kbps codec` | bridge → driver | 42070 UDP | text | e.g. `60 8000 h264_nvenc` | encoder re-init; **no ack, no geometry** | IMPLEMENTED (v1) |
| 10 | `BRIDGE_PREVIEW 1|0` | bridge → driver | 42070 UDP | text | — | localhost copy toggle | PARTIAL (driver parses it in `Discovery.cpp`; the current bridge never sends it) |
| 11 | `KEYFRAME_REQ` | phone → driver | 42070 UDP | text | — | arms IDR | IMPLEMENTED |
| 12 | telemetry 0x10 gyro / 0x11 hand / 0x12 rotation / 0x13 netstats / 0x20 ping | phone → bridge | 42071 UDP | binary LE | 45/15/25/21/1 bytes | bridge ingest; 0x13 provides passive decoder health, not link capacity; 0x10 (45 B) and 0x12 (25 B) datagrams from any sender are forwarded unparsed to the driver (row 13) | IMPLEMENTED |
| 13 | sensor forward 0x10/0x12 | bridge → driver | 42074 UDP (127.0.0.1) | binary LE | raw phone datagram, same layouts (`phone.rs` `relay_raw_to_driver`) | head tracking | IMPLEMENTED |
| 14 | skeleton 0x13 (31 bones × 7 f32) | bridge → driver | 42074 UDP | binary LE | 871 bytes | hand skeleton | IMPLEMENTED |
| 15 | camera JPEG `[u16 seq BE][jpeg]` | phone → bridge | 42072 UDP | binary | ≤60 KB | hand pipeline | IMPLEMENTED |
| 16 | MediaPipe `[u32 len][jpeg]` / reply landmarks / `[u32 0xFFFFFFFF][u8 kind][3×f32]` | bridge ↔ python | 42073 TCP | binary LE | — | live retune acks 0x00 | IMPLEMENTED |

The Bridge keeps up to 30 recent 0x13 reports (approximately one minute) for
its decoder FPS graph and stall count. It ignores duplicate/out-of-order
reports for that history and hides stale data after six seconds. The phone's
FPS and stall reports cannot establish available network capacity, one-way
latency, or packet loss, and do not change the driver bitrate. The old manual
ten-second bitrate recommendation has been removed. Legacy `link_test_*`
status fields remain for compatibility and no longer produce recommendations.

## SHM ring (`BridgeProtocol.h` ↔ protocol.rs, v1)

One driver → bridge ring (`Local\cardboard_pp_bridge` on Windows,
`/cardboard_pp_bridge` on Linux). There is no bridge → driver shared memory;
settings travel over TCP 42075 (protocol v2).

| Message | Dir | Region | Payload | Status |
|---|---|---|---|---|
| MT_TELEMETRY (6) | driver → bridge | 64×256 slots | PayloadTelemetry (encode timing/dups) | IMPLEMENTED |
| MT_TEXTURE_SET_CREATED / FRAME_SUBMITTED / CAP_REPORTED / POSE / CONTROLLER_INPUT | driver → bridge | telemetry ring | defined in both mirrors | UNUSED (defined, never published) |

## REST :8567 (bridge)

| Route | Method | Body/Reply | Status |
|---|---|---|---|
| `/`, `/index` | any | plain-text endpoint index | IMPLEMENTED |
| `/health` | GET | `{ok, app_version}` (Cargo package version) | IMPLEMENTED |
| `/status` | GET | StatusSnapshot JSON | IMPLEMENTED |
| `/logs?n=` | GET | newest-first lines | IMPLEMENTED |
| `/preview` | GET | driver stream stats from `BRIDGE_STATS` | IMPLEMENTED (no POST route) |
| `/settings` | POST | partial JSON; merges against bridge-side session values; pushes UDP CAP+CFG; echoes; **no ack from driver** | IMPLEMENTED (legacy v1 semantics) |
| `/settings/state` | GET | driver state via protocol v2 | IMPLEMENTED |
| `/settings/set` | POST | `{id, value}` → v2 `set` | IMPLEMENTED |
| `/settings/reset` | POST | v2 `reset_defaults` | IMPLEMENTED |
| `/settings/preset` | POST | `{name}` → v2 `set_preset` | IMPLEMENTED |
| `/settings/profile` | GET / POST | v2 `export_profile` / `import_profile` (POST body: the profile document, or `{"profile": …}`) | IMPLEMENTED |
| `/debug` | GET/POST | verbose flag | IMPLEMENTED |

## Protocol v2 (implemented)

Reliable control channel: **TCP 42075**, driver listens on all interfaces
(`INADDR_ANY`, no authentication; see `SECURITY.md`); the bridge (and other
clients) connect. One JSON document per
message, framed as `[u32 LE length][utf-8 JSON]`. Requests carry the optional correlation field `req`
(u64) echoed in replies; `id` inside `set` names the setting, per spec. UDP 42070 keeps
the legacy heartbeat + phone beacons (locked contract untouched).

Implementation status: both sides are implemented.
Driver side: `driver_cardboardplusplus/tests/control_protocol_test.cpp` (71
checks: handshake, version mismatch, schema/state/set/preset/profile/reset
flows, broadcasts, malformed/truncated/oversized frames, unknown types/fields,
concurrent clients, disconnects).
Bridge side: `bridge/crates/cardboard-bridge/src/net/settings_client.rs` +
`settings_service.rs` (handshake with version-compat gate, strict schema
parsing with unknown-field tolerance, req correlation with broadcast backlog,
reconnect state machine, stale handling, presets/profiles/reset; unit +
scripted-driver integration tests). The two suites encode the same wire
contract from each side. Frame rule: length outside [2, 1 MiB] disconnects
the client. Frames arriving before `hello_reply` are tolerated and dropped.

Handshake is mandatory: the first message from either side is `hello`.

| Message | Dir | Purpose | Fields (summary) |
|---|---|---|---|
| `hello` | both | version/identity negotiation | `protocol` (2), `client` ("bridge"/"test"/…), `version` strings, `features` |
| `hello_reply` | both | accepts or refuses | `protocol`, `ok`, `reason` |
| `error` | both | actionable failure | `code`, `message`, `detail` |
| `get_capabilities` / `capabilities` | client → driver → client | settings schema | settings[] with id/label/description/type/options[min/max/step]/recommended/apply_mode/depends_on + supported/reason per option |
| `get_state` / `state` | client → driver → client | effective values | per-setting `requested`/`effective`/`pending`/`restart` |
| `set` / `ack` | client → driver → client | change one setting | ack: `id`, `value`, `effective`, `pending`, `restart` |
| `changed` | driver → all clients | broadcast after ack | `id`, `value`, `effective` |
| `restart_required` | driver → all clients | restart notice | `level` (stream/steamvr), `settings` |
| `reset_defaults` / `ack` | client → driver | restore recommended values | — |
| `export_profile` / `import_profile` | client → driver | portable profile JSON | versioned, validated |
| `set_preset` / `ack` | client → driver | potato/balanced/quality | — |
| `stream_stats` | driver → clients | periodic counters | fps/bitrate/frames/drops/encode us |

Error codes: `bad_message`, `unsupported_version`, `unknown_setting`,
`bad_type`, `out_of_range`, `unsupported_value`, `dependency_violation`,
`read_only`, `busy`, `internal`.

Limits: message length ≤ 1 MiB, unknown fields ignored, unknown message
types answered with `error {code:"bad_message"}` and never crash the driver.


## Experimental PC audio downlink — UDP 42076

Bridge sends one 20 ms stereo Opus packet per datagram to the connected phone.
The header is `CBA1` (4 bytes), stream ID (u64 BE), sequence (u32 BE),
and 48 kHz sample timestamp (u64 BE, `sequence * 960`); at most 1275 payload
bytes follow. Each capture restart picks a new stream ID. The Android app
only accepts datagrams from the discovery-acknowledged PC, bounds its jitter
buffer, uses Opus PLC for missing frames and retires previous stream IDs.
This channel is not authenticated or encrypted; use only on a trusted network.
Linux capture uses the default PulseAudio-compatible sink monitor; Windows uses
WASAPI loopback. The playback switch is persisted by the Bridge. Phone
microphone uplink and shared bandwidth control are not yet implemented;
physical-device, Windows hardware and PipeWire validation is outstanding.
