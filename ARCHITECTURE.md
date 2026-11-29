# CardboardPlusPlus — Architecture (audit of the actual repository, 2026-11-28)

This document describes the codebase **as it is** at the start of the
implementation phase (branch `arena/121ef27d-cardboardplusplus`, base
`8d3f96e6`), not an idealized design. Differences from the phase-1
specification are listed in "Specification mismatches" at the bottom.

## 1. Components and ownership

```
┌────────────────────────────┐
│ SteamVR (vrserver.exe /    │  in-process
│ vrserver.sh)               │
│  ┌──────────────────────┐  │
│  │ SteamVR driver        │  │  C++ DLL / .so  (driver_cardboardplusplus/)
│  │  HmdDriver            │  │  - ITrackedDeviceServerDriver, IVRDisplayComponent,
│  │  DeviceProvider       │  │    IVRDriverDirectModeComponent
│  │  HandDriver           │  │
│  │  VulkanContext /      │  │
│  │  VulkanCompose        │  │
│  │  VideoEncoder(FFmpeg) │  │
│  │  Discovery/Sensor/UDP │  │
│  │  BridgeServer (SHM)   │  │
│  └───────┬───────────────┘  │
└──────────┼──────────────────┘
     SHM  │ UDP 42069/42070/42074      UDP 42071/42072        TCP 42073
┌─────────▼────────────────┐   ┌───────────────────┐   ┌──────────────┐
│ Bridge (Rust, Slint UI)  │   │ Android client    │   │ Python       │
│ cardboard-bridge service │◄──│ (Java + JNI)      │   │ MediaPipe    │
│ + legacy bridge-ui bin   │   │ Cardboard SDK     │   │ sidecar      │
└──────────────────────────┘   └───────────────────┘   └──────────────┘
```

| Component | Location | Responsibility |
|---|---|---|
| SteamVR driver | `driver_cardboardplusplus/` (C++) | Virtual HMD inside SteamVR; direct-mode swap textures; Vulkan eye compose → NV12 → FFmpeg H.264; UDP send to phone; discovery/control/sensor sockets; SHM telemetry producer |
| Bridge | `bridge/crates/cardboard-bridge/` (Rust) | Desktop control plane: Slint UI, REST :8567, driver heartbeat, phone telemetry ingest + sensor forward, camera + MediaPipe hand pipeline, preview decode, installers |
| Legacy bridge UI | `bridge/crates/bridge-ui/` (Rust) | Standalone Slint binary; persists `bridge.json`, pushes settings over the SHM command ring. Marked "legacy control surface" in its own header comment |
| SHM protocol | `bridge/crates/bridge-shm/src/protocol.rs` ↔ `driver/include/BridgeProtocol.h` | Locked byte layout of the telemetry ring + command ring |
| Android client | `cardboardplusplus-android/` (Java + JNI C++) | Cardboard SDK renderer, MediaCodec decode of UDP H.264, discovery/telemetry/camera uplink, decoder-cap + net-stats reports |
| MediaPipe sidecar | `bridge/crates/cardboard-bridge/mediapipe_server.py` | Hand landmarks over TCP 42073 |
| Build scripts | `scripts/` | Windows .ps1 + Linux .sh build/install |

## 2. Frame path (video)

```
SteamVR app
  → compositor renders into driver-provided swap textures (DirectMode:
    D3D11 shared textures on Windows, Vulkan dma-buf images on Linux)
  → HmdDriver::SubmitLayer collects per-eye layers + UV bounds
  → Present(): acquires sync texture/semaphore, copies layer textures
    (Windows private keyed-mutex copies; Linux dma-buf import), queues
    PendingFrame to the encoding thread
  → EncodePendingFrame: VulkanCompose::Compose SBS (blit layers into one
    SBS target) → NV12 compute pass → host-visible buffer
  → VideoEncoder: ConvertFrame (GPU NV12 pointer, or sws BGRA→NV12
    fallback) → avcodec_send_frame (hardware candidates or libx264)
  → ReceiveEncodedPackets: h264_mp4toannexb BSF + cached SPS/PPS prepend
  → OnEncodedPacket (HmdDriver): SendFannedOut
      - chunked (1400 B) length-prefixed H.264 → phone:42069
      - raw Annex-B → localhost:42069 (bridge preview binds this port)
  → Android VideoReceiver reassembles datagrams (4-byte BE length header)
  → VideoDecoder (MediaCodec) → SurfaceTexture (zero-copy GL)
  → VrRenderer: Cardboard SDK lens distortion, side-by-side sampling
```

Idle behavior: when SteamVR stops presenting, the Windows encoding thread
re-encodes the last NV12 every 100 ms (`HeartbeatEncode`) so late joiners get
an IDR; Linux blocks on the condition variable.

## 3. Control/telemetry paths

| Channel | Direction | Contents today |
|---|---|---|
| SHM `Local\cardboard_pp_bridge` / `/cardboard_pp_bridge` | driver → bridge | 64×256-byte slot ring: telemetry (MT_TELEMETRY), pose, cap |
| SHM `..._cmd` | bridge → driver | 8×256-byte command ring: `PayloadSettingsChange` (width/height/fps/bitrate_kbps/encoder/stream_enabled/seq), polled in RunFrame |
| UDP 42070 | phone ↔ driver, bridge ↔ driver | discovery beacon/ACK, CARDBOARD_CAP clamp, BRIDGE_HELLO/ACK v1 + STATS, BRIDGE_CFG, BRIDGE_PREVIEW, KEYFRAME_REQ |
| UDP 42074 | bridge → driver | sensor forward: gyro 0x10, rotation 0x12, skeleton 0x13 |
| UDP 42071 | phone → bridge | telemetry tags 0x10/0x11/0x12/0x13/0x20 |
| UDP 42072 | phone → bridge | camera JPEG |
| UDP 42069 | driver → phone + bridge | H.264 |
| TCP 42073 | bridge → python | MediaPipe landmarks |
| REST 8567 | external → bridge | health/status/logs/preview/settings/debug |

## 4. Settings flow today (pre-protocol-v2)

1. Bridge UI (Slint `ui/app.slint` Stream tab) holds `video-width/height/fps/
   bitrate/encoder-index` **as UI state with bridge-side defaults**
   (2880×1620@60, 20 Mbps in `AppState::default`).
2. Apply → `AppCore::apply_settings` → `net::driver::send_config` → two UDP
   datagrams: `CARDBOARD_CAP W H` (clamp) and `BRIDGE_CFG fps kbps codec`.
   Nothing is acknowledged; the bridge just records what it *sent*.
3. Driver discovery thread parses them: `ApplyHardwareCap` (stores
   m_pendingCap, only ever scales **down**) and `ApplyBridgeCfg`
   (fps/bitrate/codec; encoder geometry kept) → `ApplyEncoderSettings`
   validates via `EncoderSettings.h` and re-creates the FFmpeg encoder if
   values changed.
4. The legacy `bridge-ui` binary additionally pushes a
   `PayloadSettingsChange` struct over the SHM command ring; the driver polls
   it in `RunFrame` and applies the same fields (plus stream_enabled).
5. Nothing persists: driver defaults are hardcoded in
   `InitializeVideoEncoder` (1920×1080@60, 20 Mbps, "cpu"); every restart
   resets. The bridge re-sends its UI state on Apply only.
6. Render resolution is **not** connected to any of this:
   `GetRecommendedRenderTargetSize` returns the hardcoded 960×1080 half-SBS
   size; `GetWindowBounds`/`GetEyeOutputViewport` are hardcoded 1920×1080.
   Stream (encode) resolution is a separate concept handled by the encoder.

## 5. Platform split (driver)

- `include/Platform.h` abstracts sockets, timing, env, parsing, shared
  memory (CreateFileMapping vs shm_open/mmap), logging format helpers.
- Windows-only: DirectMode.cpp (D3D11 swap sets + keyed mutex),
  DxbcToSpv.cpp + vendored dxil-spirv (runtime HLSL→SPIR-V), AMF via
  AV_HWDEVICE_TYPE_D3D11VA, Winsock specifics.
- Linux-only: DirectModePosix.cpp (Vulkan dma-buf swap textures +
  external semaphores), h264_vaapi encoder probing via /dev/dri/renderD*,
  dlopen Vulkan loader, chaperone path export in Activate.
- The Linux build has **never been compiled** per `docs/LINUX_PORT.md`;
  CMakeLists lists portable sources only.

## 6. Encoder selection today

`VideoEncoder::InitializeFFmpeg` tries a candidate list:
- Windows: `h264_amf → h264_nvenc → h264_qsv → libx264` (when useGpu) or
  `libx264` (CPU).
- Linux: `h264_vaapi → h264_nvenc → h264_qsv → libx264`.
- An explicit codec name (BRIDGE_CFG) short-circuits to that single
  candidate; failure of `avcodec_find_encoder_by_name`/`avcodec_open2`
  falls through to the next candidate, ending in libx264 as the final
  fallback.
- "Availability" = FFmpeg registration + successful `avcodec_open2`; there
  is no pre-flight capability probe, no live fallback after init, and the
  chosen encoder is not reported to the bridge except through logs.

## 7. Threading model (driver)

| Thread | Work |
|---|---|
| Present (SteamVR) | AcquireSyncTexture, build PendingFrame, queue to encode mutex |
| Encoding thread | compose → readback → convert → encode → UDP send (via callback) |
| Discovery thread | recv loop on 42070: cap/hello/preview/cfg/keyframe/phone beacon, phone timeout sweep |
| Sensor thread | recv loop on 42074: gyro/rotation/skeleton packets |
| RunFrame (SteamVR frame) | GetPose publish, SHM cmd poll, 1 Hz bridge status publish |

Locks: `m_encoderMutex` (encoder geometry + re-init), `m_textureMapMutex`
(Windows handle maps), `m_sensorMutex`, `m_skeletonMutex`,
`m_submitLayersMutex`, `m_targetIpMutex`; encoder idle gate
(`WaitEncoderIdle`) prevents re-init while a frame is in flight.

## 8. Specification mismatches (spec vs. reality)

| Spec assumption | Reality | Consequence for this phase |
|---|---|---|
| "Settings system" exists somewhere | There is no settings system: 4 uncoordinated push paths (UDP BRIDGE_CFG, UDP CARDBOARD_CAP, SHM cmd ring, hardcoded defaults) | Protocol v2 + driver-owned store must replace/unify these; UDP 42070 and SHM paths stay for video-plane traffic |
| Driver owns settings, persists independently | `docs/PROJECT_VISION.md` says the **bridge owns all settings**; today the bridge does (UI state + legacy bridge.json) | Spec is explicit and later; this phase moves ownership/persistence into the driver and documents the vision-doc change. Bridge becomes schema client |
| Protocol with handshake/schema | UDP text prefixes only, no versioning, no schema, no acks | New `hello`/`get_capabilities`/`get_state`/`set` messages over a new TCP control channel (see PROTOCOL.md), keeping UDP 42070 for the legacy heartbeat/beacons |
| Encoder probing exists | Candidate-list + open-failure fallback only | Real probe = try actual initialization + a frame-encode smoke test at driver init, cached results reported via capabilities |
| ABR exists | Manual 10 s "link test" only (tier ladder, no automation) | Implement controller in the bridge (it owns phone decode stats) acting through driver-validated `set` messages |
| Audio exists | No audio anywhere | Audio capture lands in the **driver** (WASAPI loopback + mic on Windows, Pulse/ALSA on Linux) → phone directly over a new UDP port, mirroring the video rule "real-time media never crosses the bridge"; status reported via protocol v2 |
| Both OSes first-class | Windows verified live; Linux code never compiled | Keep Linux compiling (CMake), driver tests run on both; CI covers both |
