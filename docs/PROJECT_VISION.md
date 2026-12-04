# Cardboard++ Project Architecture & Vision

## The brief, once and for all

Cardboard++ is **one product with three parts**, and the **Bridge is the product** — the
pretty desktop hub that owns everything else. The SteamVR driver and the Android client
are not standalone apps; they are components of the Bridge. This document is the
product vision. The authoritative description of what is implemented today is
`ARCHITECTURE.md` (components, ports) and `PROTOCOL.md` (messages); where this
document and those disagree, the code and those documents win.

## The three parts

```
┌──────────────────────────────────────────────────────────────────────┐
│  BRIDGE  (desktop app, Rust + Slint)   = The Product                  │
│                                                                       │
│  ┌ Top bar: status, framerate, connected/not, current stream state ┐ │
│  └──────────────────────────────────────────────────────────────────┘ │
│  ┌ Side bar:                                                        ┐ │
│  │  · Stream        — resolution, bitrate, FPS, encoder, preview    │ │
│  │  · Hand Tracking — camera + MediaPipe status and tuning          │ │
│  │  · Controls      — controller mode + gesture bindings (local)    │ │
│  │  · General       — installers, theme/language, driver settings   │ │
│  └──────────────────────────────────────────────────────────────────┘ │
│                                                                       │
│  OWNS: installers, monitoring, debugging, the UI; edits settings.     │
└──────────────────────────────────────────────────────────────────────┘
                │ UDP 42070/42074, TCP 42075 settings, SHM telemetry
              ┌───────────┴───────────┐
              ▼                       ▼
┌──────────────────────┐   ┌──────────────────────────────┐
│  STEAMVR DRIVER      │   │  ANDROID CLIENT              │
│  (C++, in-process)   │   │  (cardboardplusplus-android) │
│  · creates HMD       │   │  · Cardboard SDK renderer    │
│  · encodes H264      │   │  · decodes H264 (MediaCodec) │
│  · sends UDP to phone│   │  · camera preview            │
│  · hand-tracking axis│   │  · camera JPEG → Bridge      │
│    relay → SteamVR   │   │    (MediaPipe runs there)    │
└──────────────────────┘   └──────────────────────────────┘
```

## What the Bridge does (and MUST do)

### 1. It is the pretty desktop app — the whole interface

- **Top bar** shows: connection status ("Connected/Idle/Error"), live framerate,
  whether the driver is up, whether a client is connected.
- **Side bar** has sections (current tabs: Stream, Hand Tracking, Controls, General):
  - **Stream**: edit resolution, bitrate, FPS, encoder selection.
    These settings are sent to the driver, which stores and applies them.
  - **Hand Tracking**: phone camera + hand tracking. The phone streams
    camera JPEGs to the Bridge, which runs the MediaPipe hand model in a Python
    sidecar (`bridge/crates/cardboard-bridge/mediapipe_server.py`, TCP 42073);
    on-phone inference is a future option, not the current path. The hand data is sent back to the
    SteamVR driver, which publishes two hand devices with pose and a 31-bone
    skeleton. Gesture-to-button input is implemented (CI-verified): the
    **Controls** tab evaluates bindings live, applies presets and persists
    them (see [INPUT_REDESIGN.md](INPUT_REDESIGN.md)).
  - **General**: automatic installers. The Bridge ships with the compiled driver
    and the compiled Android APK(s); from here the user can install/update the
    SteamVR driver and install the APK on the phone over ADB. It is a one-click
    installer/updater for the whole product.

### 2. It is the single place to edit settings

- Implemented today: the **driver** owns and persists the stream/encoder
  settings (`driver_settings.json`); the Bridge is the editor and edits them live
  through settings protocol v2 (TCP 42075). Bridge-only preferences (theme,
  language, hand-model tuning, controls bindings) stay in the Bridge.
- The vision that every setting is reachable from the Bridge still holds; the
  storage moved to the driver so settings survive without the Bridge running.

### 3. It is the debugging/monitoring surface

- Because the Bridge is the hub, debugging a feature (e.g. "is the stream
  connected? is hand tracking working?") is done from one place. A stream-only
  fix that leaves hand tracking broken is a debugging nightmare — therefore:

> **The stream must NOT be separable from the rest of the product.** Functionality
> is only "done" when the whole pipeline works from the Bridge. Turn a feature on
> only from the Bridge; the Bridge is the single switch and the single readout.

## Video transport (decided)

- **Keep UDP for the video stream**: the driver encodes H264 in `VideoEncoder.cpp`
  and sends it over UDP (`m_udpSocket`) to the phone (port 42069, 4-byte
  big-endian length-prefixed). This stays as-is.
- The **Bridge never sits in the video path** — video goes driver → phone
  directly. The driver additionally sends a raw Annex-B copy to localhost:42069,
  which the Bridge binds and pipes to ffmpeg purely for **preview display**
  (decoded to RGBA in a separate process; no frame copies in Rust).
- The Bridge is the **control + telemetry plane over UDP**:
  - Bridge ↔ driver discovery/control (UDP 42070: `BRIDGE_HELLO`/`BRIDGE_ACK`/
    `BRIDGE_STATS`/`BRIDGE_CFG`/`BRIDGE_PREVIEW`)
  - Phone → Bridge telemetry (UDP 42071) and camera JPEGs (UDP 42072),
    forwarded Bridge → driver as sensors (UDP 42074)
  - MediaPipe sidecar over TCP 42073, REST API on 8567
- A **local shared-memory channel** (`bridge-shm`, `protocol.rs` mirrored by
  the driver's `BridgeProtocol.h`) additionally carries driver → Bridge
  status/telemetry only. It is NOT for video frames and no new
  SHM channels should be added — new data paths go over UDP/TCP.
- The phone app decodes the UDP H264 with MediaCodec and renders. It streams
  camera JPEGs to the Bridge, which is the hand-tracking compute node
  (MediaPipe sidecar, TCP 42073).

## Hand tracking (the reason the whole thing must ship together)

- Runs on the **Bridge** using the phone's camera stream: the phone sends JPEG
  frames (UDP 42072), the Bridge forwards them to `mediapipe_server.py` (TCP
  42073) and gets back 21-landmark hands, which go to the SteamVR driver.
- Running the model **on the phone** is a future option (the phone already sends
  `0x11` hand-presence hints over telemetry); today the phone does no inference —
  its `tracking/` folder holds only `package-info.java`.
- The driver exposes the hands to SteamVR as tracked skeleton input (no
  buttons), so VR apps that read the skeleton see your hands.
- **Integration rule:** a stream that works but has no hand tracking is NOT a
  working feature. Both always activate/deactivate together, from the Bridge.

## Input: controllers and gestures (planned)

**Status: hand-input redesign implemented and CI-verified (no hardware yet);
gamepad/Touch mapping remains future work.** The concrete hand-input design is
[INPUT_REDESIGN.md](INPUT_REDESIGN.md); implemented status is in
[ARCHITECTURE.md](../ARCHITECTURE.md#9-input-capability-redesign-delivered-in-ci-hardware-pending).
The gamepad/Touch mapping below remains future work, not implemented input.

The goal is configurable VR input from two sources that work together:

- **Xbox-compatible gamepads.** A standard Xbox-style controller becomes a
  VR input source.
- **Hand gestures.** Gestures recognized from the hand-tracking pipeline
  become input events.
- **Configurable mapping to Meta Quest controllers.** Every gamepad
  button/axis and every gesture can be bound to the inputs of an emulated
  Meta Quest (Touch) controller pair in SteamVR (thumbsticks, triggers, grips,
  A/B/X/Y, menu). Bindings are edited in the Bridge **Controls** tab.
- **Controller on the phone or on the PC.** The gamepad can be connected to
  either side:
  - **Phone:** paired with the Android phone over Bluetooth; the app reads it
    and sends the input to the PC.
  - **PC:** connected to the computer (USB, Bluetooth or wireless adapter)
    and read there.
- **Gamepad and gestures at the same time.** Both sources are active
  together and merge into the same emulated controllers (for example, hands
  provide pose and finger skeleton while the gamepad provides buttons and
  sticks).

Starting point in the code today:

- The driver has fixed buttons-only, Partial and Full variants per hand,
  real boolean/scalar components, and a versioned controller-state receiver.
  Controller variants have a knuckles-compatible Cardboard++ profile; Full
  hands have a distinct identity. Bridge evaluation does not drive them yet.
- The Controls tab binding editor targets a Valve Index layout and saves to
  `gesture_bindings.json` in the Bridge data dir only; nothing is sent to the
  driver.
- No component reads gamepads; controller input has an additive sensor-channel
  packet and bridge codec, but no live binding evaluator.
  (`MT_CONTROLLER_INPUT` in the SHM layout is unused and points driver →
  Bridge, so it is not a transport for this.)

Decisions still open (settle them when implementing; record the result in
`ARCHITECTURE.md` / `PROTOCOL.md`):

- Transport for phone-side gamepad input (for example a new telemetry tag on
  UDP 42071 that the Bridge forwards on UDP 42074, like the sensors). New data
  paths go over UDP/TCP, never new shared memory.
- Where gamepad and gesture input merge (Bridge or driver), and the rule
  when both drive the same Quest input.
- Controller pose when the hands are not visible to the camera.

## Installers (General section)

- The Bridge holds the built artifacts:
  - SteamVR driver DLL (and ffmpeg/compiled deps)
  - Android APK(s)
- From **General** in the UI the user can:
  - Install/update the SteamVR driver into `SteamVR\drivers\cardboardplusplus\`
    (backup existing DLL first).
  - Install/update the APK on a connected phone (`adb install`, discovery already
    exists on both sides).
- ADB-over-Tailscale is a maintainer remote-test workflow (needs your own
  Tailscale setup; no guide yet): the phone connects via its Tailscale IP and
  `adb connect <ip>:<port>`; the PC is the host.

## Current implementation status (so agents don't re-derive it)

### bridge/ (Rust workspace)
- `crates/bridge-shm` — the shared-memory transport. `protocol.rs` defines the
  SHM layout (RegionHeader + slot ring, latest-wins). Authoritative copy for
  the SHM layout (the UDP wire contract lives in `CardboardWire.h` instead).
- `crates/bridge-core` — shared library: SHM consumer (`shm.rs`), paths, Steam
  discovery, driver install, build number (`build.rs`).
- `crates/cardboard-bridge` — the Bridge app (`cardboard-bridge-svc`) and its
  Slint UI (`ui/*.slint`). This is the product UI.

### driver_cardboardplusplus/ (C++, MSVC on Windows, CMake on Linux)
- SteamVR direct-mode driver: HmdDriver, VideoEncoder (H264 via ffmpeg), UDP,
  discovery (`CARDBOARD_CAP`, IP switch), controller/device factory.
- **Bridge producer** (`BridgeServer.h/.cpp`): creates the shared region
  (`Local\cardboard_pp_bridge` on Windows, `/cardboard_pp_bridge` on Linux) and
  publishes telemetry (the other message types are defined but unused). Layout header
  `include/BridgeProtocol.h` is the C mirror of the Rust protocol (keep in sync).
- Wire-layout sizes were verified: payloads use NATURAL alignment (not packed).

### cardboardplusplus-android/ (Java + JNI/C++ + Cardboard SDK)
- Renders VR, decodes H264 (MediaCodec), camera passthrough (Camera2), UDP client,
  discovery sender, decoder-cap reporting, PC-IP override setting.

## Non-negotiables for future agents

1. **Two locked contracts, each with one source of truth:**
   `driver_cardboardplusplus/include/CardboardWire.h` for the UDP wire
   (ports, strings, telemetry tags); `bridge/crates/bridge-shm/src/protocol.rs`
   for the SHM layout, with `driver_cardboardplusplus/include/BridgeProtocol.h`
   mirroring it byte-for-byte (natural alignment, verified sizes).
   Touch both sides of whichever contract you change.
2. **The Bridge is the product.** No driver-only, app-only, or ad-hoc feature
   mutations that bypass the Bridge. Settings, installs, monitoring, and the
   on/off switch live in the Bridge.
3. **Stream and hand tracking ship together.** A feature is done only when the
   whole chain works and is observable from the Bridge.
4. **Video stays on UDP.** Shared memory is for control/telemetry, not encoded
   frames (today). Revaluating "bridge carries video" later is allowed, but only
   as a deliberate architecture change, not a drift.
5. Keep the existing remote test workflow: ADB over Tailscale; SteamVR drivers
   install with DLL backup.

## Open questions / decisions to revisit
- Input transport and merge rules for gamepads + gestures (see "Input: controllers and gestures (planned)").
- Whether shared memory should later carry encoded frames (vs UDP only).
- Hand-tracking transport details (same UDP channel vs dedicated).
- Encoder/settings push-down protocol (driver ↔ Bridge direction).