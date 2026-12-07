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
| 12 | telemetry 0x10 gyro / 0x11 hand / 0x12 rotation / 0x13 netstats / 0x14 mic status / 0x15 audio stats / 0x20 ping / 0x22 echo reply / 0x23 Camera2 intrinsics | phone → bridge | 42071 UDP | binary LE | 45/15/25/21/13/21/1/9/29 bytes | 0x23 carries width,height,fx,fy,cx,cy,skew (seven f32) for the exact downscaled camera JPEG; used by the anthropometric hand-depth estimator. 0x10 and 0x12 forwarding unchanged | IMPLEMENTED |
| 13 | sensor forward 0x10/0x12 | bridge → driver | 42074 UDP (127.0.0.1) | binary LE | raw phone datagram, same layouts (`phone.rs` `relay_raw_to_driver`) | head tracking | IMPLEMENTED |
| 14 | skeleton 0x13 (31 bones × 7 f32) | bridge → driver | 42074 UDP | binary LE | 879 bytes (11 + 31×28) | hand skeleton | IMPLEMENTED |
| 15 | camera JPEG `[u16 seq BE][jpeg]` | phone → bridge | 42072 UDP | binary | ≤60 KB | hand pipeline | IMPLEMENTED |
| 16 | MediaPipe `[u32 len][jpeg]` / reply landmarks / `[u32 0xFFFFFFFF][u8 kind][4×f32]` | bridge ↔ python | 42073 TCP | binary LE | — | live retune (detection/presence/tracking/palm-scan-interval-frames) acks 0x00 | IMPLEMENTED |
| 17 | echo probe `0x21` + nonce u64 LE | bridge → phone telemetry socket | from 42071 UDP | binary | 9 bytes, every 2 s | phone replies `0x22` + the same 8 bytes; RTT for the network monitor | IMPLEMENTED |
| 18 | mic control `CBMC` + u8 (0/1) | bridge → phone telemetry socket | from ephemeral UDP | binary | 5 bytes | user's microphone choice; re-sent on every phone hello | IMPLEMENTED |
| 19 | PC audio `CBA1` + stream id u64 + seq u32 + ts u64 + Opus | bridge → phone | 42076 UDP | binary BE | 24 B header + ≤1275 B, 20 ms stereo 48 kHz | `AudioReceiver` → `AudioTrack` | IMPLEMENTED |
| 20 | phone mic `CBUP` + stream id u64 + seq u32 + ts u64 + Opus | phone → bridge | 42077 UDP | binary BE | 24 B header + ≤1275 B, 20 ms mono 48 kHz | virtual microphone; opt-in | IMPLEMENTED |
| 21 | controller input 0x14 v1 | bridge → driver | 42074 UDP | binary LE | 80 bytes; layout below | driver receives and publishes; bridge codec/send API exists, landmark evaluator does not call it yet | PARTIAL |

## Controller snapshot v1 (UDP 42074, additive tag 0x14)

Status: **PARTIAL**. `ControllerInput.h` validates/caches received snapshots;
`HandInputComponents.h` creates and publishes their actual boolean/scalar
components. The bridge has a codec/send API (`net/controller_input.rs`), but
landmark-to-binding evaluation and the camera-loop call are not implemented.
This tag is unrelated to phone microphone status 0x14 on port 42071.

| Offset | Field | Encoding / validation |
|---|---|---|
| 0 | tag | u8 = 0x14 |
| 1 | version | u8 = 1 |
| 2 | datagram length | u16 LE = 80, exact |
| 4 | sender session | u64 LE, nonzero, stable for sender lifetime |
| 12 | sequence | u32 LE, strictly increasing per session/hand, no wrap |
| 16 | age at send | u32 LE microseconds, <350000 |
| 20 | hand | u8, 0 left / 1 right |
| 21 | flags | u8, bit 0 tracked, all other bits zero |
| 22 | reserved | u16 LE zero |
| 24 | boolean states | u32 LE, bits 0..11 below, remaining bits zero |
| 28 | scalar states | 13×IEEE f32 LE, order below; finite, normalized |

Boolean bit order: system click/touch, trigger click/touch, grip touch,
A click/touch, B click/touch, trackpad touch, thumbstick click/touch.
Scalar order: trigger value, grip value, grip force, trackpad X/Y/force,
thumbstick X/Y, thumb/index/middle/ring/pinky curl. X/Y are [-1,1]; all
others [0,1]. These mirror the leaf component tables in
`HandInputComponents.h`. There is no physical grip click or haptic output.
SteamVR grab/pinch action conversion is not a fabricated raw sensor component.

Packets are complete latest-value states. Invalid fields/versions/lengths and
out-of-order/duplicate sequences do not mutate or refresh the cache. A new
session is accepted only after 350 ms without an accepted packet from the
current session; the immediately retired session cannot reclaim it. Sender
age plus local receive age >=350 ms neutralizes actions even if skeletons
continue arriving. An explicit untracked packet neutralizes all fields.
Input never refreshes skeleton freshness. `fTimeOffset` is negative sender age
plus local arrival age, without subtracting unrelated clock epochs. This does
not measure UDP transit time; the sensor channel sender is local loopback.

The shared golden bytes are in
`driver_cardboardplusplus/tests/fixtures/controller_input_v1.hex`, consumed
by Rust and C++ tests. The driver wire test includes a v1 dispatch mirror
replaying gyro/rotation/skeleton interleaved with unknown 0x14 packets.
Existing 0x10/0x12/0x13 layouts and SHM are unchanged. The 0x13 wire root
carries the tracking-space `/pose/raw` device transform, bone 1 carries Valve's
`/pose/raw` -> `BONE_WRIST` bind transform, bones 2..25 carry parent-relative
`vr_glove` transforms, and bones 26..30 carry `/pose/raw`-relative
distal-knuckle auxiliary transforms; the SteamVR skeleton root is identity.

Input settings use existing TCP 42075 set/state/changed/profile flows:
`input.capacitive_sensing` (default false), `input.full_tracking` (true), and
`input.preset` (full_hand). All are Hot, persisted settings. Full-ownership
suppression is structural — there is no `input.app_derives_gestures` setting;
the driver never exposes a second gesture-derived input interface while
`input.full_tracking` is on, regardless of preset. Preset identity options are
full_hand, gesture_controller, glove_index, custom (neutral input styles;
app compatibility is metadata, not identity; capability states are bridge
toggles, not presets). Persisted legacy identities (vrchat_safe, vrchat,
alvr_style, opengloves, controller_only, default, alvr) migrate on driver
load. Identity is metadata in this
contract; selecting it alone does not load a binding set or change
capabilities.
The Controls tab is not yet wired to these settings. See
[INPUT_REDESIGN.md](docs/INPUT_REDESIGN.md) for remaining delivery slices.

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
