# CardboardPlusPlus — Architecture

Authoritative description of the components, data paths and ports as they are
implemented. Protocol byte layouts are in `PROTOCOL.md`; Linux port status is in
`docs/LINUX_PORT.md`. Status words used below: implemented, partial,
experimental, untested, not implemented.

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
│  │  ControlServer (TCP)  │  │
│  └───────────────────────┘  │
└──────┬──────────────┬───────┘
       │ (a)          │ (b) video, UDP 42069 (driver → phone, direct)
       ▼              ▼
┌──────────────────┐   (c)   ┌──────────────────┐
│ Bridge (Rust,    │◄────────│ Android client   │
│ Slint UI)        │         │ (Java + JNI,     │
│ cardboard-bridge │         │ Cardboard SDK)   │
└────────┬─────────┘         └──────────────────┘
         │ (d) TCP 42073 (127.0.0.1)
         ▼
┌──────────────────┐
│ Python MediaPipe │
│ sidecar          │
└──────────────────┘
```

Links:
- (a) driver ↔ bridge, all on the same PC: UDP 42070 control (bridge →
  driver `BRIDGE_HELLO`/`BRIDGE_CFG`/`CARDBOARD_CAP`, driver → bridge
  `BRIDGE_ACK`/`BRIDGE_STATS`); UDP 42074 bridge → driver sensor forward
  (rotation, gyro, hand skeleton, controller snapshots); UDP 42069 driver → bridge Annex-B preview
  copy on localhost; TCP 42075 settings protocol v2 (bridge connects to the
  driver); SHM driver → bridge telemetry ring (the bridge only reads it).
- (b) driver → phone: H.264 over UDP 42069; phone ↔ driver discovery on UDP 42070.
- (c) phone ↔ bridge: telemetry UDP 42071, camera JPEG UDP 42072, PC audio
  UDP 42076 (bridge → phone), phone microphone UDP 42077 (phone → bridge).
- (d) bridge → sidecar JPEG frames, sidecar → bridge landmarks.
- Audio runs only on the bridge ↔ phone links in (c). The SteamVR driver
  carries no audio, and the bridge never relays video to the phone.

| Component | Location | Responsibility |
|---|---|---|
| SteamVR driver | `driver_cardboardplusplus/` (C++) | Virtual HMD inside SteamVR; direct-mode swap textures; Vulkan eye compose → NV12 → FFmpeg H.264; UDP send to phone; discovery/control/sensor sockets; SHM telemetry producer |
| Bridge | `bridge/crates/cardboard-bridge/` (Rust) | Desktop control plane: Slint UI, REST :8567, driver heartbeat, phone telemetry ingest + sensor forward, camera + MediaPipe hand pipeline, preview decode, installers |
| SHM protocol | `bridge/crates/bridge-shm/src/protocol.rs` ↔ `driver_cardboardplusplus/include/BridgeProtocol.h` | Locked byte layout of the driver → bridge telemetry ring |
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
| SHM `Local\cardboard_pp_bridge` / `/cardboard_pp_bridge` | driver → bridge | 64×256-byte slot ring. The driver publishes only MT_TELEMETRY (encoder samples plus a 1 Hz status republish); the other message types in `BridgeProtocol.h` are defined but never published |
| TCP 42075 | bridge ↔ driver | settings protocol v2 (`ControlServer`): hello, schema, state, set/reset/preset/profile, `changed`/`restart_required`/`stream_stats` broadcasts. Unauthenticated, binds all interfaces |
| UDP 42070 | phone ↔ driver, bridge ↔ driver | discovery beacon/ACK, CARDBOARD_CAP clamp, BRIDGE_HELLO/ACK v1 + STATS, BRIDGE_CFG, BRIDGE_PREVIEW, KEYFRAME_REQ |
| UDP 42074 | bridge → driver | sensor forward: gyro 0x10, rotation 0x12, skeleton 0x13; controller snapshot 0x14 receiver (bridge evaluation not implemented) |
| UDP 42071 | phone ↔ bridge | telemetry tags 0x10/0x11/0x12/0x13/0x14/0x15/0x20/0x22/0x23; 0x23 is mapped Camera2 intrinsics for the JPEG hand-depth estimator; bridge → phone echo probe 0x21 and `CBMC` mic control |
| UDP 42076 | bridge → phone | PC system audio, Opus (see docs/AUDIO.md) |
| UDP 42077 | phone → bridge | phone microphone, Opus, opt-in |
| UDP 42072 | phone → bridge | camera JPEG |
| UDP 42069 | driver → phone + bridge | H.264 |
| TCP 42073 | bridge → python | MediaPipe landmarks |
| REST 8567 (127.0.0.1) | external → bridge | health/status/logs/preview/settings (+ v2 `/settings/*`)/debug |

Audio lives entirely in the bridge and the Android app (docs/AUDIO.md). The
bridge captures the default output and sends Opus to the phone's
`AudioTrack`. Phone microphone Opus is decoded in the bridge and written as
PCM into one virtual-microphone backend per platform, behind
`audio::virtual_mic::VirtualMicBackend`: on Windows, WASAPI shared-mode
playback into VB-Audio's VB-CABLE "CABLE Input" (applications record "CABLE
Output"; VB-CABLE is installed by the user, Cardboard++ ships no audio
driver); on Linux, a `module-pipe-source` on PulseAudio or pipewire-pulse.
Details and the reasons are in docs/VIRTUAL_MIC.md.

## 4. Settings flow

1. **Driver-owned store (implemented).** `DriverSettings` holds the schema,
   defaults, validation, presets and profiles and persists
   `driver_settings.json` (atomic write + `.bak`) in
   `DriverSettings::DefaultStorageDir()`: `%APPDATA%\CardboardPlusPlus` on
   Windows, `${XDG_DATA_HOME:-~/.local/share}/CardboardPlusPlus` on Linux.
   `HmdDriver::SettingsApplyHook` applies changes (encoder rebuild for
   `stream.*`/`encoder.*`, hands toggle, log level).
2. **Protocol v2 (implemented).** The bridge's `net/settings_client.rs` +
   `net/settings_service.rs` talk to `ControlServer` on TCP 42075. The UI
   renders schema-backed rows from the driver's state; REST exposes the same
   operations under `/settings/*`.
3. **Stream tab Apply.** `main.rs` `on_apply_settings` first calls
   `AppCore::apply_settings`, which sends the legacy UDP `CARDBOARD_CAP W H`
   + `BRIDGE_CFG fps kbps codec` on 42070, then, when the v2 channel is
   `ready`, sets `stream.width/height/fps/bitrate_kbps` through protocol v2.
4. **Legacy path still accepted by the driver.** UDP `BRIDGE_CFG` /
   `CARDBOARD_CAP` (discovery thread). Shared memory carries no settings.
5. **Render resolution** comes from the store via
   `cbpp::ResolveRenderGeometry` and is separate from the stream (encode)
   resolution.
6. **Not implemented:** `stream.adaptive_bitrate` is a stored preference only;
   the driver has no rate controller. The bridge's bandwidth manager (with
   bandwidth management on) steps the stream bitrate through `BRIDGE_CFG`,
   never above the user's setting; see docs/AUDIO.md. Controls-tab bindings are saved to `gesture_bindings.json`
   and never reach the driver.

## 5. Platform split (driver)

- `include/Platform.h` abstracts sockets, timing, env, parsing, shared
  memory (CreateFileMapping vs shm_open/mmap), logging format helpers.
- Windows-only: `DirectMode.cpp` (D3D11 swap sets + keyed mutex), AMF via
  `AV_HWDEVICE_TYPE_D3D11VA`, Winsock specifics. SPIR-V headers are generated
  offline by `scripts/build-spirv.ps1`. `SpirvCompiler.cpp` (runtime DXBC
  translation through the vendored dxil-spirv) is still compiled and linked
  but has no caller.
- Linux-only: `DirectModePosix.cpp` (Vulkan dma-buf swap textures registered
  through `ImportDmabuf`, external semaphores), `h264_vaapi` probing, dlopen
  Vulkan loader, chaperone path export in Activate. CMake embeds the SPIR-V at
  build time.
- Linux status: experimental; builds, loads and streams on one tested host
  without a phone (see `docs/LINUX_PORT.md`).

## 6. Encoder selection

- Candidates (`EncoderProbe.h` `CandidateEncoders`): Windows
  `h264_nvenc → h264_amf → h264_qsv`, Linux `h264_nvenc → h264_vaapi →
  h264_qsv`, with libx264 as the final software fallback.
- `cbpp::ProbeEncoders` opens each candidate at driver init; results feed the
  settings schema and resolve an explicit choice that this machine cannot
  open to a working candidate (`ResolveExplicitEncoderChoice`).
- Runtime fallback: after `kEncoderFallbackStreak` (60) consecutive
  encoder-stage failures a hardware encoder falls back to software.

## 7. Threading model (driver)

| Thread | Work |
|---|---|
| Present (SteamVR) | AcquireSyncTexture, build PendingFrame, queue to encode mutex |
| Encoding thread | compose → readback → convert → encode → UDP send (via callback) |
| Discovery thread | recv loop on 42070: cap/hello/preview/cfg/keyframe/phone beacon, phone timeout sweep |
| Sensor thread | recv loop on 42074: gyro/rotation/skeleton packets |
| ControlServer accept + one thread per client | TCP 42075 settings protocol v2: frame parse, request dispatch into `DriverSettings`, broadcasts |
| RunFrame (SteamVR frame) | GetPose publish, 1 Hz bridge status publish |

Locks: `m_encoderMutex` (encoder geometry + re-init), `m_textureMapMutex`
(Windows handle maps), `m_sensorMutex`, `m_skeletonMutex`,
`m_submitLayersMutex`, `m_targetIpMutex`; encoder idle gate
(`WaitEncoderIdle`) prevents re-init while a frame is in flight.

## 8. Not implemented

- Audio of any kind (capture, streaming, playback).
- Automatic adaptive bitrate (see §4.6).
- Gesture buttons / Controls bindings in the driver: the hand devices publish
  pose and the 31-bone skeleton only (`HandDriver.cpp`).
- Gamepad input of any kind. Planned: Xbox-compatible gamepads on the phone
  or the PC plus gestures, mapped to emulated Meta Quest controllers and
  usable together (`docs/PROJECT_VISION.md`, "Input: controllers and gestures
  (planned)").
- End-to-end latency measurement: the bridge's `latency_ms` field is never
  written by any component, so the UI shows "—".

## 9. Input capability redesign (delivered in CI, hardware pending)

The input redesign is implemented end to end on this branch: shared binding
evaluator, corrected Partial/Full skeletons, the Controls capability UI, real
preset lifecycle, and the ownership/suppression policy. What CI proves and
what only hardware can prove is listed in
[docs/INPUT_REDESIGN.md](docs/INPUT_REDESIGN.md) (status section and
maintainer checklist).

`DeviceProvider` registers three permanent variants per hand on first pose:
buttons-only (no skeleton/curls), curl controller (Partial skeleton), and
camera hand (Full skeleton). One provider-frame settings snapshot selects
one variant; outgoing devices publish disconnected/invalid poses and neutral
inputs before the incoming device publishes. The selected device remains
connected with an invalid pose during tracking loss. All disable with
`hands.enabled`. Full is the default, with gameplay synthesis suppressed.

Controller profiles identify Cardboard++ with knuckles compatibility mode;
the Full hand has an honest, separate identity and no knuckles compatibility.
Its optional non-system actions are hidden and have no supplied default app
bindings. Users must bind the new hand's pose and skeleton in their apps;
no SteamVR/VRChat runtime binding discovery has been hardware-verified.

The 0x14 receiver validates complete states with sequence/session ordering and
independent 350 ms expiry. Buttons/scalars update only on state transitions;
loss and handoff require release before another press. Full's application-owned
gesture policy suppresses both booleans and thresholdable gameplay scalars,
except system click. Controller base poses compose the measured wrist transform so rotation is not
lost when no Full skeleton is published. The Partial skeleton is generated only from curls and
fixed bind/fist transforms, not passed through as measured Full joint poses.
Full camera finger reconstruction and driver mode behavior are unchanged. Its
absolute wrist root now uses anthropometric/pinhole depth only when Camera2
intrinsics are available and landmark geometry passes quality gates; otherwise
the old nominal 0.50 m placement remains explicitly uncalibrated. See
[HAND_DEPTH_ESTIMATION.md](docs/HAND_DEPTH_ESTIMATION.md) for the complete
pipeline audit, model/uncertainty, camera-to-head limitation and validation. Full single-interface ownership is
structural: while `input.full_tracking` is on, the driver suppresses every
gesture-derived boolean and action scalar except the system click and the
finger-curl telemetry, unconditionally — no setting or preset can re-enable a
second click/grab interface. Built-in presets are neutral input styles
(`full_hand` — the shipped default/Reset fallback, `gesture_controller`,
`glove_index`); app compatibility (VRChat / ALVR / OpenGloves) is internal
metadata, not a label; capability states (controller-only, curls-only) are
the Controls toggles. The user preset library (`input_presets.json` schema
v3: CRUD, validated atomic import/export, legacy `gesture_bindings.json`
migration, v1/v2→v3 preset-identity migration without data loss) is
implemented in the bridge; `input.preset` remains identity metadata on the
driver side (legacy ids migrate on load) while the bridge owns binding
content.
