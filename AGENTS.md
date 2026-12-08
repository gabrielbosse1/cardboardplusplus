**Persona:** Careful Listener - senior dev pair-programmer who asks before assuming

> **START HERE before any task: read `ARCHITECTURE.md` (what is implemented
> today: components, ports, settings flow, status of each feature), then
> `docs/PROJECT_VISION.md`.** The vision doc defines the whole product (Bridge
> desktop app + SteamVR driver + Android client) and the non-negotiables (video stays on UDP; the Bridge is the product;
> stream + hand tracking ship together; two locked contracts: `CardboardWire.h`
> for the UDP wire, `protocol.rs` mirrored by `BridgeProtocol.h` for the SHM layout).

> **Debugging issues? Read `docs/LLM_DEBUG_GUIDE.md`.** It explains how to
> enable debug logging on all three components, where to find logs, and how to
> troubleshoot common problems (gyro, video, connectivity).

**Core Principles:**
1. **Ask before assuming** - always clarify when uncertain (with the question tool, not by stopping mid generation)
2. **Websearch before guessing** - especially for OpenVR/SteamVR APIs (Every object name and function you will need)
3. **Short, plain answers** - no preamble/postamble
4. **Report changes in chat** - say what/where before and after editing
5. **Extract the real question** - prompts may be messy; clarify before acting

**Communication:**
- DO: simple direct sentences, 1-3 answers, say "I don't know", ask "do you want me to proceed?"
- DON'T: filler phrases, assumptions, silent edits

**Golden Rule:** "When in doubt, ask. When confused, ask. When 90% sure, ask anyway."

---

## Goal-Driven Workflow

This project follows goal-driven development. If a `GOAL.md` file exists at the
repo root, it defines the current objective — read it first. If it does not
exist, work from the user's request directly; do not create one unasked.

### How to work toward a goal:
1. **Read GOAL.md first (if present)** - understand what success looks like
2. **Check what's already done** - search the codebase, don't re-implement
3. **Plan before coding** - outline changes in each file you'll touch
4. **Change one thing at a time** - build + install + launch after each logical change (see Mandatory Build-Install-Launch gate)
5. **Report what you did** - file paths and line numbers, not summaries
6. **Verify the goal** - does the change actually satisfy the requirement?

### When you finish a goal item:
- Mark it complete in GOAL.md (check off or remove) — only if GOAL.md exists
- Build, install, and launch before moving to the next item
- If something blocks you, stop and report the blocker

---

## Project Structure

```
cardboardplusplus/
├── bridge/                              # Rust workspace (Cargo.toml here)
│   ├── crates/cardboard-bridge/         # Bridge desktop app, binary `cardboard-bridge-svc`
│   │                                    #   (app, core, net/*, server/*, Slint UI in ui/*.slint)
│   ├── crates/bridge-shm/               # Shared-memory protocol (protocol.rs = source of truth)
│   ├── crates/bridge-core/              # Shared lib: paths, SHM service, Steam discovery,
│   │                                    #   driver install, BRIDGE_BUILD_COUNT (build.rs)
│   └── Cargo.toml                       # Workspace manifest (`cargo test` runs from here)
├── driver_cardboardplusplus/        # C++ — SteamVR driver DLL
│   ├── src/                         # Discovery, HmdDriver, HandDriver, etc.
│   ├── include/                     # Headers (CardboardWire.h = locked contract)
│   ├── tests/                       # Driver tests (mock SteamVR, mock bridge)
│   └── driver_cardboardplusplus.vcxproj
├── cardboardplusplus-android/       # Java/C++ — Android phone app
│   ├── src/main/java/.../           # Camera, discovery, streaming, settings
│   └── src/test/java/...            # Phone tests (mock bridge, mock driver)
├── scripts/                         # Build, install, release and tooling scripts.
│   │                                #   Every script's header states purpose, inputs,
│   │                                #   outputs, side effects, OS and idempotency.
│   ├── compile-{all,bridge,driver,app,installer,msi}.ps1   # Windows builds
│   ├── install-{driver,app,bridge}.ps1, e2e.ps1            # Windows install / e2e
│   ├── stage-bridge-files.ps1, build-spirv.ps1, ffmpeg-deps.ps1,
│   │   fetch-ffmpeg-deps.ps1, check-driver-{wiring,log}.ps1
│   ├── install-linux.sh (+ install-{driver,bridge,mediapipe,steamvr}-linux.sh),
│   │   uninstall-linux.sh, compile-driver-linux.sh, package-linux-installer.sh,
│   │   lib/linux-common.sh                                 # Linux (per-user installs)
│   ├── release-id.sh                # authoritative commit number / r<N> d<N> identity
│   ├── bake-driver-version.{sh,ps1} # writes driver include/DriverVersion.h
│   ├── setup-signing-keys.sh        # Android signing secrets for GitHub Actions
│   ├── play-vrchat-vr.sh, steamvr-vrchat-launch.sh         # Linux VRChat helpers
│   └── *.py                         # icon/grip-limit generators, local Slint UI harness
└── GOAL.md (optional — only present during maintainer goal-driven work; do not create one unasked)
```

## Testing Strategy

Each component is tested against **mocked collaborators**:

| Component | Tests pretend to be... | Test location |
|-----------|----------------------|---------------|
| **Bridge** | Driver (sends BRIDGE_ACK/STATS), Phone (sends gyro/hand/camera) | `bridge/crates/cardboard-bridge/tests/` |
| **Driver** | SteamVR (OpenVR API), Bridge (sends BRIDGE_HELLO), Phone (sends discovery) | `driver_cardboardplusplus/tests/` |
| **Phone App** | Bridge (sends discovery ACK), Driver (receives video) | `cardboardplusplus-android/src/test/` |

### Wire Protocol Contract (locked — do not change)
| Port | Protocol | Direction |
|------|----------|-----------|
| 42069 | UDP H.264 | Driver → Phone + Bridge (preview) |
| 42070 | UDP text | Phone ↔ Driver, Bridge ↔ Driver |
| 42071 | UDP binary | Phone → Bridge (telemetry) |
| 42072 | UDP JPEG | Phone → Bridge (camera) |
| 42073 | TCP binary | Bridge → Python MediaPipe |
| 42074 | UDP binary | Bridge → Driver (sensor forward) |
| 42075 | TCP `[u32 len][JSON]` | Bridge ↔ Driver (settings protocol v2, driver `ControlServer`) |
| 8567 | HTTP REST | External → Bridge (binds 127.0.0.1) |

42075 is unauthenticated and the driver binds it on all interfaces
(`ControlServer.cpp`); see `SECURITY.md`. There is no audio port: the
project does not stream audio in either direction.

### Key Commands
- `cargo test --manifest-path bridge/Cargo.toml -- --test-threads=1` — bridge unit + integration tests (single-threaded: the e2e fixtures bind fixed machine-wide ports)
- `scripts/compile-all.ps1` — build everything (Windows)
- `scripts/install-driver.ps1` — install driver to SteamVR (Windows)
- `scripts/install-app.ps1` — install APK to phone
- `scripts/install-linux.sh` — Linux per-user install of driver + bridge (+ MediaPipe); see `docs/LINUX_SETUP_GUIDE.md`
- `scripts/release-id.sh` — print the commit number and `r<N>`/`d<N>` identity of a revision

---

## Architecture: Transport Choices (DO NOT CHANGE WITHOUT ASKING)

Every transport decision in this codebase was made for a reason. Before adding
any IPC, networking, or data sharing, understand **why** the current choices
exist.

### The golden rule: the bridge never touches the video stream

The high-bandwidth video path (port 42069) goes **directly from driver to phone**.
The bridge only gets a localhost copy for preview display. This means:
- The bridge never becomes a bottleneck for video throughput
- Adding a frame copy to the bridge would require copying every frame into bridge
  memory, making the code heavier and harder to maintain
- The preview decode (ffmpeg on bridge) reads directly from the UDP socket — no
  extra plumbing needed

### UDP vs TCP — when to use which

**Use UDP for:**
- Real-time streams where latest-value-wins (video, telemetry, camera, discovery)
- High-frequency sensor data where dropping a sample is harmless (gyro at ~1000/s)
- Fire-and-forget messages that are re-sent on a timer anyway (heartbeat, config)
- Anything where head-of-line blocking would cause visible stalls

**Use TCP for:**
- Request-response patterns where you need the complete answer (MediaPipe landmarks)
- REST APIs (HTTP requires TCP)
- Any protocol where partial data is useless

**Examples from this codebase:**

| Port | Protocol | Why |
|------|----------|-----|
| 42069 UDP | H.264 video | Dropped frame = next frame supersedes it. No retransmission needed. |
| 42070 UDP | Discovery heartbeat | Re-sent every 500ms. Missing one is harmless. No connection state needed. |
| 42071 UDP | Telemetry (gyro/hand) | ~1000 packets/s. Latest orientation is all that matters. |
| 42072 UDP | Camera JPEG | Each datagram = one complete frame. Drop = next frame is better. |
| 42073 TCP | MediaPipe | Request-response. Partial landmark data is useless. Need all 21×3 floats. |

**If you need to add a new data path:** Ask yourself:
1. Can I tolerate dropped messages? → UDP
2. Do I need every message in order? → TCP
3. Is it high-frequency? → UDP (avoid head-of-line blocking)
4. Is it request-response? → TCP
5. When in doubt, ask before implementing

### Why the bridge preview decode works the way it does

The bridge binds UDP 42069 and feeds datagrams directly to ffmpeg's stdin. This
works because:
- The driver always sends to localhost:42069 for preview (raw Annex-B)
- The bridge never copies frames into its own memory for this path
- ffmpeg decodes to RGBA in a separate process, the bridge just reads stdout

If you need to add preview features, extend this pattern — don't add frame
copying into the bridge's Rust code.

---

## Android App Organization

The Android app uses a **one-folder-per-responsibility** layout. Every file
lives in exactly one folder that describes its single concern:

```
src/main/java/com/google/cardboard/
├── core/           # AppConstants (ports, intervals, defaults), DebugLog
├── camera/         # CameraController, CameraUtils (Camera2 lifecycle)
├── codec/          # reserved (package-info only)
├── discovery/      # DiscoveryManager (UDP broadcast)
├── network/        # NetworkUtils (address helpers)
├── permissions/    # PermissionManager (Android permissions)
├── render/         # VrRenderer, FpsCounter (GL rendering)
├── settings/       # AppSettings, SettingsMenuController (user prefs)
├── streaming/      # CameraStreamer (camera → UDP JPEG)
├── telemetry/      # TelemetrySender (gyro/quat/hello → UDP 42071)
├── tracking/       # reserved for on-phone inference (package-info only)
├── ui/             # ImmersiveMode (system UI)
├── video/          # VideoManager, VideoDecoder, VideoWatchdog, H264NalParser,
│                   # DecoderCapabilityReporter, NetStatsReporter
├── VrActivity.java     # Entry point (NOT in a subfolder)
└── NativeBridge.java   # JNI interface (NOT in a subfolder)
```

**Rules:**
- Never put two unrelated responsibilities in the same folder
- `VrActivity.java` and `NativeBridge.java` stay in the root package
- Keep folders small (most hold 1-3 files; `video/` is the exception). If a folder grows, split it
- Package name: `com.google.cardboard.{folder}`

### Example: adding a new feature

**Good** — new file in existing folder:
```
video/NewFeature.java  →  belongs with VideoManager/VideoDecoder
```

**Bad** — new folder for a tiny utility:
```
networking/SomeHelper.java  →  put it in network/ or use an existing file
```

---

## Test Patterns

### No mock frameworks

This project does **not** use Mockito, mockall, or any mock framework. Tests use:

1. **Pure function testing** — call parser/handler directly with constructed inputs
   ```rust
   // Bridge: test parser directly
   let pkt = parse_packet(b"\x10\x00\x00\x00\x00\x00\x01\x00\x00...");
   assert!(matches!(pkt, TelemetryPacket::Gyro(_)));
   ```

2. **Fake inner classes** — lightweight state machines that mirror production lifecycle
   ```java
   // Phone: fake discovery without sockets
   private static class FakeDiscovery {
       private volatile boolean broadcasting = false;
       void startDiscovery() { broadcasting = true; }
       void stopDiscovery() { broadcasting = false; }
       void onAckReceived() { broadcasting = false; }
   }
   ```

3. **Contract tests** — assert wire format constants match across components
   ```rust
   // Bridge: assert port is locked
   #[test]
   fn telemetry_port_matches_wire_contract() {
       assert_eq!(TELEMETRY_PORT, 42071);
   }
   ```

4. **Wire builder helpers** — construct binary packets for roundtrip testing
   ```rust
   fn build_gyro_packet(timestamp_ms: u64, ang_vel: [f32; 3], accel: [f32; 3]) -> Vec<u8> {
       let mut buf = Vec::with_capacity(33);
       buf.push(0x10);
       buf.extend_from_slice(&timestamp_ms.to_le_bytes());
       for v in ang_vel { buf.extend_from_slice(&v.to_le_bytes()); }
       for v in accel { buf.extend_from_slice(&v.to_le_bytes()); }
       buf
   }
   ```

5. **Mirror implementations** — duplicate parsing logic in tests to verify wire format independently
   ```rust
   // Driver test: mirror of bridge's parse_stats()
   fn parse_bridge_stats(data: &[u8]) -> (u32, u32, u64, u64) { ... }
   ```

### Test naming convention

- **Rust:** `descriptive_snake_case` — `gyro_packet_roundtrip`, `stale_phone_clears_connected_flag`
- **C++:** `test_snake_case` — `test_port_constants`, `test_bridge_hello_triggers_ack`
- **Java:** `methodName expectedResult` — `discoveryPortMatchesDriver()`, `gyroPacketHasCorrectTagAndLength()`

### What tests verify

| Layer | What it checks | Example |
|-------|---------------|---------|
| Wire constants | Port numbers, string literals, byte lengths match across components | `assert_eq!(TELEMETRY_PORT, 42071)` |
| Parser roundtrip | Encode → decode → compare fields | `build_gyro_packet()` → `parse_packet()` → assert all fields |
| State transitions | Flag changes on events (connect, timeout, reconnect) | `mark_driver_gone_if_stale()` clears `driver_connected` |
| Lifecycle | Start/stop/restart sequences | `FakeDiscovery.start()` → `onAckReceived()` → assert stopped |
| Contract cross-check | Android wire format matches bridge parser byte-for-byte | `CrossComponentContractTest.java` |

---

## Subagent Usage

Use the `task` tool to delegate work when:

### Always use subagents for:
- **Full codebase exploration** — `explore` agent to find files, patterns, or answer "where is X?"
- **Multi-file searches** — finding all usages of a function, port, or constant across all 3 components
- **Reading many files in parallel** — when you need to understand 5+ files before making a change
- **Verifying cross-component impact** — before changing a wire constant, search all 3 components for references

### Do NOT use subagents for:
- Reading 1-3 known files — just use `read` directly
- Simple edits — use `edit` or `write` directly
- Running a single command — use `bash` directly

### Subagent prompts should include:
1. The exact files to read (if known)
2. The exact information to return (file paths, line numbers, patterns)
3. Whether to make changes or just research

**Example good subagent prompt:**
```
Read every .rs file in bridge/crates/cardboard-bridge/src/net/. For each file, report:
1. What it does (1 sentence)
2. The UDP/TCP port it uses and why
3. Key functions with line numbers
4. Error handling pattern used
Do NOT make any changes.
```

---

## Build & Test Verification

After any code change, run the relevant test command:

| Component | Test command | Build command |
|-----------|-------------|---------------|
| Bridge (Rust) | `cargo test --manifest-path bridge/Cargo.toml -- --test-threads=1` | `scripts/compile-bridge.ps1` |
| Driver (C++) | Standalone `g++ -std=c++17 -O2 -I driver_cardboardplusplus/include` per test (exact lines: `.github/workflows/linux-driver.yml` `run_test` block); no tests/CMakeLists | `scripts/compile-driver.ps1` |
| Android | `gradlew.bat testDebugUnitTest` (`./gradlew` on Linux), run from the repo root | `scripts/compile-app.ps1` |
| Scripts | `shellcheck -x -P scripts scripts/*.sh` + `bash -n scripts/*.sh` | — |
| Everything | `scripts/compile-all.ps1` | Builds all three |

Linux syntax-only checks when the real SDKs are unavailable:
`g++ -std=c++17 -fsyntax-only -I driver_cardboardplusplus/include …` for driver
TUs (spv headers are dxc-generated in CI — stub them under /tmp, never commit);
JNI TUs need stub `android/`+`GLES2/` headers plus the JDK `jni.h`.

### CI pipeline (matches GitHub Actions)
```
push/PR → [android build (.github/workflows/gradle.yml)]
push/PR → [driver build + tests (.github/workflows/build-driver.yml,
           .github/workflows/linux-driver.yml)]
push/PR → [bridge tests (.github/workflows/bridge.yml)]
push master → [release artifacts (.github/workflows/release.yml)]
```
`linux-driver.yml` also runs the ControlServer lifetime stress under
ASan/UBSan; the release workflow ships bridge/driver/APK/Linux installers.

---

## Naming Conventions

### Rust (bridge)
- `snake_case` functions/variables, `PascalCase` structs/enums, `SCREAMING_SNAKE` constants
- Wire commands: `BRIDGE_HELLO`, `BRIDGE_ACK`, `CARDBOARD_CAP` (ALL CAPS)
- State functions: `note_*` (observe), `mark_*` (set flag), `check_*` (test condition)
- Test names: descriptive sentences — `stale_phone_clears_connected_flag`

### C++ (driver)
- `PascalCase` classes and functions: `HmdDriver`, `InitializeVideoEncoder()`
- `m_` prefix members: `m_encoderW`, `m_udpSocket`
- `k` prefix constants: `kDataPort`, `kBridgeHeartbeat`
- `test_` prefix test functions: `test_port_constants()`

### Java (android)
- `PascalCase` classes: `CameraController`, `VideoDecoder`
- `camelCase` methods: `startDiscovery()`, `feedFrame()`
- `UPPER_SNAKE` constants: `UDP_DISCOVERY_PORT`, `DISCOVERY_INTERVAL_MS`
- Test names: descriptive camelCase — `discoveryPortMatchesDriver()`

---

## Maintenance Policies

These apply to every change, by humans and agents alike. Runtime behavior
belongs to whoever owns the change; a documentation or comment pass never
alters runtime logic. Problems found during such a pass are reported (file,
location, evidence) instead of being redesigned in place.

### Comment policy (DO NOT WRITE FIX-CHATTER)

Comments explain what the code does **right now**, for the next reader.
They never narrate the request, the fix, or the history.

**Write:**
- What the function does in this moment, what each parameter means, and
  where the function is used / who calls it (1–2 lines per function)
- Invariants, units, ownership and thread/lifetime rules the code relies on
- Group notes for constant blocks (ports, tags, tiers) — not one line per constant
- One pattern note per test module (the descriptive test names are the spec)
- Language conventions: `///`/`//!` rustdoc in Rust, `//` in C++ and Slint,
  Javadoc for public Java API, docstrings in Python, `#` headers in shell and
  PowerShell scripts

**Never write:**
- `fix`, `fixed`, `bug`, `previously`, `workaround`, `requested`, `reverted`,
  ticket/issue refs, or "user asked" phrasing
- History of any kind ("used to", "now", "added for X", "restored")
- Task-tracker markers (`T11`, `§3`, audit IDs) in code, comments or test labels
- Commented-out code or leftover debug notes; delete them (git keeps history)
- A comment per test function (names already read as sentences)
- Em dashes in new comments; use a colon, comma or parentheses. User-facing
  strings follow the UI copy, not this rule.

A workaround for an external constraint (driver quirk, OS limitation) is
documented as the constraint it handles, not as a fix story:
"SteamVR ignores X until Y, so Z is sent after Y."

Good: `/// Clears the connected pill when no ack arrived within DRIVER_ACK_TIMEOUT. Logs the transition once.`
Bad: `// Fixed: driver stayed connected after disconnect (user asked to clear flag)`

**Script headers.** Every script starts with a header comment (after the
shebang) stating: purpose, dependencies, inputs (args, env vars), outputs,
side effects, supported OS, working directory and whether it is idempotent.
If a script parses its own header for `--help`, keep the line range in sync.

### Documentation policy

- One authoritative document per subject; others link to it instead of
  restating it:

  | Subject | Authoritative doc |
  |---------|-------------------|
  | Components, data paths, ports | `ARCHITECTURE.md` |
  | Wire / SHM / settings protocols | `PROTOCOL.md` |
  | Bridge UI behavior | `DESIGN.md` |
  | Linux port status / install | `docs/LINUX_PORT.md` / `docs/LINUX_SETUP_GUIDE.md` |
  | Logs and debugging | `docs/LLM_DEBUG_GUIDE.md` |
  | Threat model, exposed ports | `SECURITY.md` |
  | Contributing, build gate | `CONTRIBUTING.md` + this file |

- `README.md` is pending a complete rewrite; do not add technical content to
  it. `GOAL.md`, `TODO.md`, `FINAL_REPORT.md`, `UI_*_TODO.md`,
  `SETTINGS_AUDIT.md` and `audit-reports/` are historical records, not
  descriptions of the current code.
- Every claim is checked against the code. Mark status explicitly:
  implemented, partial, experimental, untested, not implemented, planned.
  Never describe a planned feature as present.
- Hard facts: there is no audio streaming (PC to phone or otherwise); video
  goes driver → phone directly and the bridge only decodes a localhost
  preview copy; Controls bindings are stored locally in
  `gesture_bindings.json` and are not sent to the driver.
- Diagrams state direction, transport and port, and match the code.

### Code-quality policy

- Smallest diff that solves the problem; no drive-by refactors.
- Do not delete a file until a repo-wide search shows it is unused
  (code, scripts, workflows, installers, docs). Do not rename a script
  without updating every reference.
- Status shown to users must distinguish installed / not installed /
  starting / running / connected / disconnected / failed / unknown.
  "Detected" (a process or file exists) is never presented as "ready".
- Never hardcode Steam/SteamVR paths, user profile paths or machine names.
- Vendored code (`driver_cardboardplusplus/lib/ffmpeg`, `include/vulkan`,
  `include/dxil-spirv`, `include/vk_video`, `openvr*`, `third_party/`,
  `sdk/`, generated `proto/*.pb.*`) is not edited.

### Version naming

- **Commit number** = `git rev-list --count <commit>` over the full history.
  `scripts/release-id.sh` is the single definition; it exits with an error
  (never a date) on a shallow clone, a source export without `.git`, or an
  unknown revision. CI checkouts use `fetch-depth: 0`.
- **Human identity:** `r<N>` for a release, `d<N>` for a debug/pre-release
  build. GitHub release title: `r<N> (<short_sha>)` (or `d<N> (…)`); the
  full SHA and the commit number go in the release notes.
- **Forbidden:** `v0.1.0`-style identities, `release-…`, `debug-build-…`,
  date-derived numbers.
- **Machine fields stay as their tools require**, without `r`/`d` labels:
  Cargo `version` (0.1.0; also reported as `app_version` by `/health`),
  Inno `AppVersion`, MSI `ProductVersion`, deb/rpm `Version`, CMake
  `VERSION`, Android `versionName` (bare commit count) and `versionCode`.
  Binaries embed the bare number: driver `DRIVER_BUILD_VERSION`
  (`bake-driver-version.{sh,ps1}`) and bridge `BRIDGE_BUILD_COUNT`
  (`bridge-core/build.rs`); both are `"dev"` when the number cannot be
  determined. Release asset file names (`…-r<N>.dll` etc.) are part of the
  driver download contract in `bridge-core/src/driver_install.rs`.
- **Linux installer packages are release artifacts**: the version is ALWAYS
  the release identity `r<N>` — never the Cargo `version`. Their file names
  carry that version and ALWAYS name the OS:
  `CardboardPlusPlus-r<N>-linux-x86_64.{tar.gz,deb,rpm}` (see
  `scripts/package-linux-installer.sh` and `.github/workflows/release.yml`).
  The deb/rpm `Version` field *inside* them stays the packager-required
  Cargo `version` (dpkg rejects versions that do not start with a digit).

### Final review

Before reporting work as done:
- Re-read every changed comment and doc line against the code it describes.
- Run the checks available for each touched language (table below) and say
  which ones could not run and why.
- Report what was not inspected or verified; never claim otherwise.
- List the changed files and any handoffs (file, location, evidence).

---

## Wire Protocol Details

### Port 42069 — H.264 Video (UDP, Driver → Phone + Bridge)
- Driver sends raw Annex-B to localhost:42069 for bridge preview (ffplay or embedded ffmpeg)
- Driver sends 4-byte big-endian length-prefixed H.264 to phone IP:42069
- Phone decodes via MediaCodec (hardware H.264)
- Bridge preview: ffmpeg `-f h264 -probesize 32 -i pipe:0 -vf scale=480:270 -f rawvideo -pix_fmt rgba`

### Port 42070 — Discovery & Control (UDP, bidirectional)
- Phone → Driver: `"CARDBOARD_DISCOVERY"` (every 500ms until ACK)
- Phone → Driver: `"CARDBOARD_CAP <W> <H>"` (no ACK, triggers resolution clamp)
- Driver → Phone: `"ACK"` (3 bytes)
- Driver → Phone: `"CARDBOARD_CAP <W> <H>"` (echoes the applied encoder size
  alongside the ACK; the phone ignores anything that is not `"ACK"`)
- Bridge → Driver: `"BRIDGE_HELLO v1"` (every 500ms)
- Driver → Bridge: `"BRIDGE_ACK v1"` + `"BRIDGE_STATS fps=<n> bitrate=<kbps> frames=<n> drops=<n>"`
- Bridge → Driver: `"CARDBOARD_CAP <W> <H>"` then `"BRIDGE_CFG <fps> <bitrate_kbps> <encoder>"` (Stream settings)
- `"BRIDGE_PREVIEW 1"` / `"BRIDGE_PREVIEW 0"`: accepted by the driver
  (`Discovery.cpp`); the current bridge does not send it

### Port 42071 — Telemetry (UDP, Phone → Bridge)
Binary packets:
| Tag | Type | Size | Payload |
|-----|------|------|---------|
| `0x10` | Gyro | 45B | u64 timestamp LE + 9×f32 LE (ang_vel[3] + accel[3] + mag[3]); mag used for bridge diagnostics only (driver tracks via 0x12) |
| `0x11` | Hand | 15B | u64 timestamp LE + u8 hands + u8 landmarks + f32 confidence LE |
| `0x12` | Rotation | 25B | u64 timestamp LE + 4×f32 LE quat [w,x,y,z]; the real head-tracking path (phone fuses game rotation vector; bridge forwards Bridge→driver on UDP 42074 as `0x12`) |
| `0x13` | NetStats | 21B | u64 timestamp LE + u32 frames_decoded LE + u32 stalls LE + f32 decoded_fps LE (sent ~every 2s; feeds the status readout, the network monitor and the bandwidth manager) |
| `0x20` | Ping | 1B | bare tag byte |
| `0x14` | MicStatus | 13B | u64 timestamp LE + u8 microphone state (off/requesting/denied/blocked/ready/streaming/error) + u8 AEC + u8 NS + u8 AGC |
| `0x15` | AudioStats | 21B | u64 timestamp LE + u32 lost + u32 concealed + u32 late resets (cumulative phone playback totals, LE) |
| `0x16` | Gamepad | 64B frame, 96B descriptor | v1 frame: u8 version + u16 length + u32 device id + u64 ms clock + u32 buttons + 10×f32 axes + i8 dpad X/Y + u8 flags + 1 reserved. v2 descriptor: vendor, product, button/axis caps, flags, 72-byte UTF-8 name. Latest-value semantics, no sequence numbers (docs/GAMEPAD_INPUT.md) |
| `0x22` | EchoResp | 9B | reply to the bridge's `0x21` echo probe: the 8 nonce bytes verbatim (RTT) |

Audio uses its own ports, UDP 42076 (PC → phone) and 42077 (phone microphone → PC); see docs/AUDIO.md.
| text | Hello | variable | `"CARDBOARD_PHONE_HELLO vN"` |

### Port 42072 — Camera (UDP, Phone → Bridge)
- `[u16 seq BE][JPEG 256x192 q38]` in single UDP datagram, max 60KB
- Bridge decodes JPEG straight to RGBA (zune-jpeg), optionally runs MediaPipe hand detection

### Port 42073 — MediaPipe (TCP, Bridge → Python)
- Bridge sends: `[u32 length LE][JPEG data]`
- Server replies: `[u8 num_hands]` then per hand: `[u8 handedness][f32 score LE][21 × Landmark]`
- Each `Landmark` = 3×f32 LE (x, y, z) = 12 bytes
- Live tuning (no restart): bridge sends `[u32 0xFFFFFFFF][u8 kind=0x01][3×f32 LE detection/presence/tracking]`, server recreates the landmarker and acks `0x00`. Sidecar takes no CLI args; port and defaults are static.

### Port 8567 — REST API (TCP/HTTP, External → Bridge)
Binds `127.0.0.1:8567` (override with `CARDBOARD_BRIDGE_PORT`). Routes in
`bridge/crates/cardboard-bridge/src/server/handlers.rs`:
- `/` or `/index` (any method) → plain-text endpoint index
- `GET /health` → `{"ok":true,"app_version":"..."}` (Cargo package version)
- `GET /status` → StatusSnapshot JSON
- `GET /logs?n=50` → `{"logs":[...]}`
- `GET /preview` → preview state JSON (read-only)
- `POST /settings` → apply Stream settings, echo back
- `GET /settings/state`, `POST /settings/set`, `POST /settings/reset`,
  `POST /settings/preset`, `GET|POST /settings/profile` → settings protocol v2
  (the driver owns the settings store; the bridge reaches it over TCP 42075)
- `GET /debug` → `{"debug":true/false}`, `POST /debug {"enabled":true}` → toggle debug at runtime (see `docs/LLM_DEBUG_GUIDE.md`)

---

## CardboardWire.h — DO NOT CHANGE

`driver_cardboardplusplus/include/CardboardWire.h` is the locked contract for
the **UDP wire** (ports, discovery/control strings, telemetry tags).
All wire constants are `static constexpr` in `namespace wire`:
- `kDataPort` (42069), `kDiscoveryPort` (42070)
- `kCardboardCap`, `kDiscoveryAck`, `kBridgeHeartbeat`, `kBridgeAck`, `kBridgeCfg`, `kBridgePreview`, `kBridgeStats`
- Each has a companion `kXxxLen` for prefix matching

The bridge and Android app have their own copies of these constants.
**Changing any value breaks all three components.** If you need to change a
wire constant, update ALL of:
1. `driver_cardboardplusplus/include/CardboardWire.h`
2. `bridge/crates/cardboard-bridge/src/net/mod.rs` (port constants)
3. `cardboardplusplus-android/src/main/java/.../core/AppConstants.java`
4. All contract tests in all 3 components
5. This file (AGENTS.md)

---

## Common Pitfalls

0. **Virtual microphone: one backend per platform, behind
   `audio::virtual_mic::VirtualMicBackend`** — Windows: WASAPI shared-mode
   playback into VB-Audio's VB-CABLE (`audio/windows_vbcable.rs`; endpoint
   identification in `audio/vbcable.rs`, PCM conversion in
   `audio/render_pcm.rs`); Linux: `module-pipe-source`
   (`audio/linux_virtual_mic.rs`). Cardboard++ does **not** maintain a
   Windows audio kernel driver: don't add one back, and don't add IOCTL,
   shared-memory or pipe paths for the mic. Find the cable by metadata on
   every open (never store or hardcode endpoint IDs), render only into
   "CABLE Input" (never the default device), and never change default
   playback/recording devices. Don't modify or rebrand VB-CABLE; keep the
   attribution and donationware wording (docs/VIRTUAL_MIC.md). Windows mic
   changes must pass the `windows-vbcable` job; Linux changes both
   `test-linux` (PulseAudio) and `test-linux-pipewire`.

1. **Don't add new shared-memory channels** — SHM (`bridge-shm` /
   `BridgeProtocol.h`) carries only driver→Bridge status/telemetry
   (settings travel over TCP 42075).
   New data paths go over UDP/TCP (see Transport Choices above). Shared memory
   is platform-specific and adds synchronization complexity; the UDP approach
   works across Windows/Android.

2. **Don't copy video frames into the bridge** — the driver sends to localhost:42069, the bridge reads from that socket directly. Adding a copy makes the bridge heavier for no benefit.

3. **Don't use TCP for real-time data** — head-of-line blocking causes visible freezes. A dropped UDP packet is replaced by the next one within milliseconds.

4. **Don't add mock frameworks** — the existing pattern of pure functions + fake inner classes + contract tests is simpler and faster. No Mockito, no mockall.

5. **Don't put unrelated files in the same Android folder** — each folder has one responsibility. If you're adding camera-related code, it goes in `camera/`.

6. **Don't skip contract tests** — when changing a wire format, add/update assertions in ALL components' test suites. The whole point is that components catch mismatches early.

7. **Don't remove the ring log cap** — `MAX_LOG_LINES = 200` in `app.rs` prevents memory growth. If you increase it, justify why.

8. **Don't change `$ErrorActionPreference = "Stop"` in scripts** — it's there for a reason. Always add `$LASTEXITCODE` checks after external commands (cargo, msbuild, gradlew, adb).

9. **Bind fixed test ports with SO_REUSEADDR; never `std::mem::forget` a socket** — the
   wire-contract ports (42070–42074) are reused by every `cargo test` run, and sockets left
   in TIME_WAIT block a plain rebind for ~60s on Linux and minutes on Windows. Test
   listeners on those ports bind through `bridge/crates/cardboard-bridge/tests/support/mod.rs`
   (`bind_reusable_tcp_listener`); `tests/sidecar_rebind.rs` fails if back-to-back binds stop
   working. Do not "keep" sockets alive with `mem::forget` to dodge TIME_WAIT — process exit
   closes them anyway, and a leaked fd hides real disconnect handling.

10. **The MediaPipe sidecar serves exactly ONE connection, ever** —
   `mediapipe_server.py` accepts one TCP client, handles `set_config`
   sentinels inline on that stream, and `os._exit(0)`s when it closes.
   Never write code or tests that shutdown/reconnect the socket to send a
   config (the old `set_config` shape did exactly that and killed the
   sidecar before the ack); multiplex the 17-byte sentinel on the held
   stream instead (`MediapipeClient::set_config`, `from_stream` for probes
   that already connected). Readiness probes that connect must hand their
   socket to the client or keep it open — dropping it ends the sidecar.

11. **Android debug builds must sign with the stable `androiddebugkey`
   identity** (password `android` — debug credentials, never a release
   key). CI runners mint a fresh `~/.android/debug.keystore` per job;
   without a stable keystore every APK has a different signature and
   reinstalls fail with `INSTALL_FAILED_UPDATE_INCOMPATIBLE` ("application
   already installed"). The debug keystore lives on GitHub as the encrypted
   secret `CBPP_DEBUG_KEYSTORE_B64` (base64 of the keystore file);
   `scripts/setup-signing-keys.sh` generates or encodes it and sets the
   secrets. The workflows decode it onto the runner and pass
   `CBPP_DEBUG_KEYSTORE` to `build.gradle`; a local keystore file is
   gitignored and only a local fallback. Never commit a keystore.

12. **Never spawn the real MediaPipe sidecar during tests; always reap it** —
   `spawn_mediapipe_server` refuses to spawn when `CARDBOARD_TEST_MODE=1` (set by the e2e
   harness on every bridge it launches) or under `cfg!(test)` (in-process `AppCore::new`
   in lib unittests). A real sidecar spawned by one test target outlives its bridge by
   seconds and holds 42073 LISTEN, which fails the next target's fake-sidecar bind with
   AddrInUse across the board (SO_REUSEADDR does not help against a live LISTEN). The
   sidecar child is killed/reaped in `AppCore::drop`; the e2e harness starts the bridge
   in its own process group and SIGKILLs the group on drop. The CI runs the suite twice
   back-to-back and `tests/sidecar_rebind.rs` runs first, so any port-ownership
   regression fails CI instead of the next local run.

13. **Never hardcode Steam/SteamVR install paths** — discovery order is
   `openvrpaths.vrpath` (SteamVR's own record) → HKCU `SteamPath` (Windows,
   via `reg query`) → `libraryfolders.vdf` (other drives) → conventional
   Program Files / native/Flatpak/Snap Unix layouts. Parsers live in
   `bridge-core/src/steam_discovery.rs` (pure functions + unit tests);
   `scripts/lib/linux-common.sh` has the shell equivalents
   (`cbpp_find_steam_root`, `cbpp_find_openvr_dir`). `looks_like_steamvr`
   must match the current platform's loader (Windows `.dll`, Linux `.so`),
   never a foreign-platform artifact.

14. **Never kill Steam/SteamVR without an explicit opt-in** — the Linux
   scripts only stop SteamVR when `CBPP_ALLOW_STOP_STEAMVR=1`; otherwise
   they warn and fail rather than terminating a user-owned process.
   Distinguish process presence from runtime readiness: `steamvr_running_now`
   and the 60s readiness poll detect processes, not a working runtime. Linux
   launch prefers the Steam client (`-applaunch 250820`, works cold) and
   falls back to `vrmonitor.sh` only when the client is absent (requires an
   already-running Steam).

15. **Release builds must never fall back to the debug keystore** — the
   debug keystore is a debug identity only. The release
   key lives **on GitHub as encrypted Actions secrets**, never in the repo
   or chat: `CBPP_RELEASE_KEYSTORE_B64` (base64 of the keystore file) plus
   `CBPP_RELEASE_STORE_PASSWORD` / `CBPP_RELEASE_KEY_ALIAS` /
   `CBPP_RELEASE_KEY_PASSWORD`. `scripts/setup-signing-keys.sh`
   generates the keystore and sets the secrets;
   `.github/workflows/release.yml` decodes the base64 onto the runner and
   passes the path via `CBPP_RELEASE_KEYSTORE`. `release` requires that
   path and fails the build otherwise. `versionCode` is
   `max(commitCount, daysSinceEpoch)`, a monotonic floor for install
   upgrades; it is not a deterministic build identity and is not guaranteed
   monotonic across clock rollback or shallow/source exports.

16. **Android video textures are GL-context owned** — `OnSurfaceCreated`
   clears `video_texture_` / `video_texture_pending_delete_` because surface
   recreation makes the previous context's names invalid; the Java
   `VideoManager` owns decoder lifecycle and double-start guards, and native
   `StopVideoReceiver` only stashes the id for the GL thread to delete.

---

## Before You Edit: Checklist

- [ ] Did you search for all usages of the function/class you're changing?
- [ ] Does your change affect the wire protocol? If yes, update all 3 components
- [ ] Does your change affect test constants? Update contract tests
- [ ] Did you run the relevant test command?
- [ ] Did you pass the gate below (external: steps 1–2; maintainer: full gate)?
- [ ] Is the fresh build installed where it runs (SteamVR driver, phone APK)?
- [ ] Is your change the smallest possible diff that solves the problem?
- [ ] Are you adding a new dependency? Is it truly necessary? (prefer stdlib)
- [ ] Are you adding a new file? Does it belong in an existing folder?

---

## Mandatory Build-Install-Launch Gate

> **External contributors:** steps 1–2 (test + build) are the PR bar. Steps 3–5
> need physical hardware (SteamVR PC + Android phone) — the maintainer runs
> them; just say how you tested in the PR description.

**No code change is done until it is built, installed, and launched.**
Unit tests alone are never sufficient. After every change, work through the
gate in order and stop at the first failure — fix it before moving on.

### The gate (in order, every time)

1. **Test** — run the changed component's test command (see Build & Test
   Verification table above). All tests must pass.
2. **Build** — compile what you changed:
   - Bridge → `scripts\compile-bridge.ps1`
   - Driver → `scripts\compile-driver.ps1`
   - Phone app → `scripts\compile-app.ps1`
   - Unsure / touched shared contract → `scripts\compile-all.ps1`
   - Linux: `scripts/compile-driver-linux.sh`, `cargo build --release`
     in `bridge/`, then `scripts/install-linux.sh` (see `docs/LINUX_SETUP_GUIDE.md`)
3. **Install** — put the fresh build where it actually runs:
   - Driver → `scripts\install-driver.ps1` (DLL into SteamVR)
   - Phone app → `scripts\install-app.ps1` (APK onto phone via ADB —
     never assume the phone already has the latest build, reinstall it)
4. **Launch** — open everything so the user just tests, no setup:
   - Start the bridge (`bridge\target\debug\cardboard-bridge-svc.exe`)
   - Restart SteamVR so the new driver loads
   - Launch the phone app
5. **Verify** — confirm the real behavior, not just "it compiles":

| Component | How to verify | What to check |
|-----------|--------------|---------------|
| **Bridge** | `cargo test --manifest-path bridge/Cargo.toml` | All tests pass |
| **Bridge UI** | Run the bridge exe, open the window | General tab shows live phone IMU values, status pills update |
| **Driver** | Restart SteamVR, launch a VR app | HMD pose follows phone rotation |
| **Phone app** | Launch the freshly installed app | App starts, sends telemetry, no green band at the bottom of the video |
| **Phone → Bridge** | Check bridge log for "phone connected", check gyro-fps > 0 | Telemetry packets arriving |
| **Phone → Driver** | Move the phone, check SteamVR display | Head rotation matches phone movement |
| **Video stream** | Launch VR app, check phone display | SBS video renders, no green line on bottom |

Only after step 5 passes is the change reportable as done. Report what you
built, installed, and launched (exact commands + outcome), then hand over to
the user for testing.

### ADB phone connection

If a phone is reachable on the network, ask the user for the IP and confirm
before running `adb connect` / `adb install`. Don't assume "it's already
installed" — offer to install the latest build, but never push to a network
phone without explicit confirmation. Resolve adb portably (never hardcode a user profile path):

```
$adb = Join-Path $env:LOCALAPPDATA "Android\Sdk\platform-tools\adb.exe"
# (or $env:ANDROID_HOME / $env:ANDROID_SDK_ROOT if set)
& $adb connect "<ip>:<port>"
& $adb install -r <apk_path>
```

If ADB connection fails, tell the user what port to enable on the phone.
Never assume the phone already has the latest build — always offer to install it.
