# Settings audit — driver and bridge (2026-11-28)

> **Historical record.** This file documents a past work phase and is kept for
> history only; it does not describe the current code. Current behavior:
> `ARCHITECTURE.md`, `PROTOCOL.md`, `DESIGN.md`, `docs/LINUX_PORT.md`.
> Audio devices mentioned below were never implemented; there is no audio in the project.

Every setting-like value in the driver and bridge: where it lives, who reads
it, what it actually does, and where ownership should land under the
driver-owned model. Statuses:

- **WIRED** — reaches real behavior at runtime.
- **PARTIAL** — reaches behavior only in one path/platform or only via
  fallback.
- **DEAD** — read nowhere or effect provably absent (verified by reading all
  call sites).
- **HARDCODED** — not a setting at all today; constant in code.

"Future owner" is `D` (driver) / `B` (bridge) / `P` (phone) per the
driver-is-source-of-truth rule.

## Driver (`driver_cardboardplusplus/`)

| Setting | Location | Current value | Reader | Actual effect | Status | Future owner |
|---|---|---|---|---|---|---|
| Stream encode width/height (SBS) | `HmdDriver.h m_encoderW/H`; `EncoderSetup.cpp` | 1920×1080 | `ApplyEncoderSettings`, `VideoEncoder::Initialize` | Encode size only; **not** render size; only scaled **down** by phone cap | WIRED (push-only, unpersisted) | D `stream.width/height` |
| Stream FPS | `m_encoderFps` | 60 | `VideoEncoder::Initialize`, BRIDGE_STATS | Encoder time base + stats line | WIRED (push-only, unpersisted) | D `stream.fps` |
| Stream bitrate | `m_encoderBitrate` | 20 000 000 | `VideoEncoder::Initialize` (rc min/max/buffer) | CBR rate control target | WIRED (push-only, unpersisted) | D `stream.bitrate_kbps` |
| Encoder choice | `m_encoderChoice`, BRIDGE_CFG word | "cpu" | `VideoEncoder::InitializeFFmpeg` candidate list | Picks explicit codec or gpu/cpu candidate list | WIRED (bridge hardcodes the option list) | D `encoder.name` (+ capability report) |
| Phone decoder cap | `m_pendingCapW/H` via `CARDBOARD_CAP` | unset | `ClampEncoderToCap` | Scales stream down to fit phone decoder; never up | WIRED | P reports, D stores `decoder.cap` |
| Stream enabled | `m_streamEnabled` via SHM `stream_enabled` | 1 | `DirectMode.cpp:276` present path | False skips Present → no frames queued (stream stops) | WIRED (SHM path only; no UDP/protocol-v2 equivalent) | D `stream.enabled` |
| Preview copy enabled | `m_previewEnabled` via `BRIDGE_PREVIEW` | true | `SendFannedOut` | Toggles localhost Annex-B copy | WIRED | B intent → D `preview.enabled` |
| Keyframe request | `KEYFRAME_REQ` → `RequestKeyframe` | — | `SendFrameToEncoder` | Arms one-shot IDR | WIRED | unchanged (transport-level) |
| GOP length | `VideoEncoderFFmpeg.cpp gop_size` | 10 | encoder init | IDR cadence (also heartbeat re-encodes) | HARDCODED | D `encoder.gop` |
| Rate control | rc_min=rc_max=bitrate, `rc_buffer_size=bitrate/6`, per-encoder `rc` opts | CBR | encoder init | CBR with capped VBV | HARDCODED | D `encoder.rate_control` |
| x264 preset/tune/profile | `av_opt_set` ultrafast/zerolatency/baseline | — | encoder init | Speed/latency tradeoff | HARDCODED | D `encoder.preset`/`encoder.profile` |
| NVENC/AMF/QSV/VAAPI preset/profile/usage | `av_opt_set` fast/veryfast, baseline, ultralowlatency, cbr | — | encoder init | Speed/latency tradeoff | HARDCODED | D `encoder.preset` |
| **Render target size** | `HmdDriver::GetRecommendedRenderTargetSize` | 960×1080 hardcoded | SteamVR compositor | Per-eye render size for VR apps; **ignores every setting** → the reported resolution bug | DEAD-wrt-settings | D `render.width_per_eye/height_per_eye` (steamvr_restart) |
| Window bounds / eye viewports | `GetWindowBounds`, `GetEyeOutputViewport` | 1920×1080, 960-wide halves | SteamVR | Tiling of the SBS frame | HARDCODED | derive from `render.*` |
| Projection (FOV) | `GetProjectionRaw` | −1..1 (~90°) | SteamVR | Frustum handed to apps | HARDCODED | D `headset.fov` (adopt/adapt decision pending) |
| Distortion | `ComputeDistortion` | identity pass-through | SteamVR | Phone does lens correction | HARDCODED (correct for Cardboard) | keep |
| IPD | `Prop_UserIpdMeters_Float` | 0.064 | SteamVR apps | Reported IPD; not adjustable | HARDCODED | D `headset.ipd_meters` (P→D propagate, restart) |
| Display frequency | `Prop_DisplayFrequency_Float` | 60 | SteamVR | Reported refresh | HARDCODED | D `stream.fps` mirror |
| Vsync→photons | `Prop_SecondsFromVsyncToPhotons_Float` | 0.011 | SteamVR | Latency hint | HARDCODED | keep constant |
| Eye-to-head offsets | `Activate` eye matrices | ±0.032 m | SteamVR | Inter-eye translation | HARDCODED | derive from IPD/2 |
| UDP chunk size | `UdpSend.h kUdpChunkBytes` | 1400 | `SendFannedOut` | Datagram fragmentation avoidance | HARDCODED (correct) | keep constant |
| UDP drops → IDR resync | `HmdDriver.cpp m_udpConsecutiveDrops` | threshold in SendFannedOut | SendFannedOut | Re-arms IDR after burst loss | WIRED (internal) | keep internal |
| Phone timeout | `Discovery.cpp kPhoneTimeoutMs` | 5000 | discovery sweep | Clears data target | HARDCODED | keep constant (document) |
| Sensor/skeleton staleness | `GetPose`/`GetSkeletonHand` | 2000 / 1500 ms | pose publish | Validity gating | HARDCODED | keep constant |
| Idle heartbeat cadence | `EncodingThreadFunc` wait_for 100 ms | 100 ms (Win only) | encoding thread | Keeps stream decodable when idle | HARDCODED | keep constant |
| Telemetry summary interval | `VideoEncoder m_summaryInterval` | 120 frames | `FinishEncode` | Log + SHM telemetry cadence | HARDCODED | keep constant |
| Vulkan compose toggle | env `CARDBOARD_VULKAN_COMPOSE=0` | on | VulkanCompose | Emergency D3D fallback (Windows) | WIRED (env) | keep env escape hatch |
| Driver debug logging | env `CARDBOARD_DEBUG=1` | off | `DebugLog.h` | Verbose driver log | WIRED (env) | D `debug.log_level` |
| Direct mode disable | compile define `DRIVER_NO_DIRECT_MODE` | off | Activate/GetComponent | Disables direct mode | build flag | keep build flag |

## Bridge (`bridge/crates/…`)

| Setting | Location | Current value | Reader | Actual effect | Status | Future owner |
|---|---|---|---|---|---|---|
| Stream width/height/fps/bitrate/encoder (UI state) | `ui/app.slint video-width/height/fps/bitrate/encoder-index`; `AppState.applied_*` | 2880×1620@60, 20 Mbps, gpu | `apply_settings` → UDP push | Bridge-side defaults shown **before any driver state** (fabricated values); Apply pushes CAP+CFG | PARTIAL (no ack, no persistence, fake defaults) | D state; B renders schema only |
| Encoder option list | `net/mod.rs EncoderChoice` (Auto/Amf/Nvenc/Qsv/Libx264/Gpu/Cpu) | hardcoded | Stream tab picker, BRIDGE_CFG | Bridge guesses hardware support | HARDCODED (violates driver-owns-capabilities) | D capabilities |
| Bitrate tier ladder | `AppState::BITRATE_TIERS_MBPS` | [4,8,12,20] | link test verdict | Manual test recommendation only | PARTIAL | D bounds + B controller |
| Link test duration | `AppCore::LINK_TEST_SECS` | 10 s | link test | — | HARDCODED | B internal |
| Hand tracking enabled | `AppState.hand_enabled` | true | camera detect loop | Stops MediaPipe detect loop | WIRED (session-only) | D `hands.enabled` (bridge is the inference host) |
| Hand overlay | `AppState.hand_overlay` | true | hand_overlay draw | Toggles skeleton painting | WIRED (session-only) | B `debug`-adjacent, session |
| MediaPipe thresholds ×3 | `hand_min_detection/presence/tracking` | 50 (1–100) | sidecar live retune (0xFF command) | Landmarker confidence gates | WIRED (session-only, not persisted) | B session prefs (bridge-owned feature) |
| Legacy UI persistence | `bridge-ui` `bridge.json` (width/height/fps/bitrate/encoder/stream_enabled + install paths) | defaults in code | bridge-ui only | Persists **bridge-side** copies of driver settings; legacy binary | DEAD for the product path (service ignores it) | remove bridge-side settings persistence |
| PC IP override (phone) | Android `AppSettings.pc_ip` | "" | phone telemetry/camera | Phone-side connect target | WIRED (phone-owned) | P |
| Phone debug logging | Android `AppSettings.debug_logging` | off | DebugLog | Verbose phone log | WIRED (phone-owned) | P |
| Heartbeat cadence | `net/driver.rs HEARTBEAT_INTERVAL` | 500 ms | heartbeat loop | — | HARDCODED | keep constant |
| Driver ack timeout | `DRIVER_ACK_TIMEOUT` | 5 s | staleness check | Offline pill | HARDCODED | keep constant |
| Ring log cap | `MAX_LOG_LINES` | 200 | push_log | Memory bound | HARDCODED | keep constant |
| REST body cap | `server/handlers.rs MAX_BODY_BYTES` | 64 KiB | POST handlers | Abuse bound | HARDCODED | keep constant |
| Preview decode | `core.rs` ffmpeg args (probesize 32, scale 480×270, rgba) | — | preview child | Bridge-side preview only | HARDCODED | keep constant |
| Camera capture size/quality (phone→bridge) | Android `CAMERA_STREAM_W/H/JPEG_QUALITY` | 256×192 q38 | CameraStreamer | Bridge hand pipeline input | HARDCODED (phone-owned) | P |
| Camera min size | Android `DEFAULT_CAMERA_W/H` | 640×480 | CameraController | — | HARDCODED | P |

## Findings that drive the implementation plan

1. **No persistence anywhere in the driver.** Every driver value resets on
   SteamVR restart; the bridge keeps the only copy, in UI state
   (service) / bridge.json (legacy binary). → Driver-owned JSON store.
2. **Bridge fabricates values.** `AppState::default` 2880×1620@60/20M are
   shown as if they were real stream settings; nothing validates them against
   driver capability. → UI must wait for `get_state`.
3. **Bridge hardcodes encoder options + GPU guesses** (`EncoderChoice`),
   violating driver-owned capability discovery. → `get_capabilities`.
4. **Resolution bug root cause confirmed:** bridge resolution lands in
   `CARDBOARD_CAP` (a *clamp* that only scales down, applied to the encoder)
   and `BRIDGE_CFG` (which doesn't carry geometry at all); the encoder size it
   reaches is stream-only, and `GetRecommendedRenderTargetSize` is hardcoded,
   so neither SteamVR render size nor stream size follow bridge changes.
   SteamVR's own render-scale multiplies the hardcoded 960×1080. See
   `ARCHITECTURE.md` §4 and PROTOCOL.md.
5. **Dead**: legacy `bridge-ui` persistence (product path ignores it);
   `PayloadSettingsChange.encoder` numeric field is mapped as bool
   (`settings.encoder != 0` → gpu/cpu), so the legacy UI's enum never reaches
   the driver as a codec name.
6. **Duplicate settings**: stream geometry/bitrate/encoder exist in 4 places
   (Slint UI, AppState defaults, SHM struct, UDP BRIDGE_CFG) with different
   defaults and no reconciliation.
7. **Settings that need platform-specific behavior**: encoder candidates
   (AMF/QSV vs VAAPI), audio devices (WASAPI vs Pulse/ALSA), config paths.
