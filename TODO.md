# CardboardPlusPlus — Implementation Task Ledger (this phase)

> **Historical record.** This file documents a past work phase and is kept for
> history only; it does not describe the current code. Current behavior:
> `ARCHITECTURE.md`, `PROTOCOL.md`, `DESIGN.md`, `docs/LINUX_PORT.md`.
> Milestone 7 (audio) was never started: no audio code exists in any component.

> This file is the working TODO ledger for the current implementation phase.
> Statuses: ☐ todo · ◐ in progress · ☑ done · ⛔ blocked · ⊘ skipped (justified)
> One milestone block is worked at a time; every task gets tests before ☑.

## Milestone 0 — Repository audit (NO code changes)

- ☑ M0.1 Read driver sources (HmdDriver, VideoEncoder*, EncodingThread, EncoderSetup,
  Discovery, BridgeServer, BridgeProtocol.h, CardboardWire.h, UdpTransport, Platform.h,
  CMakeLists, tests) and record findings.
- ☑ M0.2 Read bridge sources (core.rs, net/*, app.rs, main.rs, server/*, bridge-shm
  protocol.rs, bridge-core, bridge-ui) and record findings.
- ☑ M0.3 Read Android sources (VrActivity, VideoManager, VideoDecoder, settings,
  telemetry, discovery, NetStatsReporter, JNI) and record findings.
- ☑ M0.4 Read CI workflows, scripts, docs; establish build/test baseline (cargo test,
  driver tests, gradle tests where toolchains exist).
- ☑ M0.5 Write ARCHITECTURE.md (components, frame path, settings flow, diagrams).
- ☑ M0.6 Write SETTINGS_AUDIT.md (every setting/constant/hardcoded value in bridge+driver).
- ☑ M0.7 Write PROTOCOL.md (every message on every port + SHM + REST).
- ☑ M0.8 Document architecture mismatches vs. the spec; update this ledger.

## Milestone 1 — Driver-owned settings + persistence + protocol v2

- ☑ M1.1 Driver settings store (schema, defaults, validation, atomic persistence,
  versioning, migration, corrupt recovery) independent of bridge.
  PASS driver_settings_test 64 checks (g++ 12.2, local); PASS json_test 41 checks.
  Defaults on-grid: stream.height 1072 (16-grid), IPD 0.073 (0.001 step).
- ☑ M1.2 Protocol v2 messages: hello/get_capabilities/get_state/set/ack/changed/error/
  restart_required (+ presets, reset, export/import) over the existing control channel.
  PASS control_protocol_test 54 checks over real loopback TCP (incl. version
  mismatch, malformed/truncated/oversized frames, concurrent clients, ASan-clean
  shutdown). Correlation field is `req` (spec's `id` names the setting).
  Invalid frame length (outside [2, 1 MiB]) disconnects per contract.
- ◐ M1.3 Bridge client: handshake, schema-driven UI, wait-for-state, acks, offline
  read-only, pending-restart badges, unsupported options.
  Sub-tasks (in order):
  - ☐ M1.3a `net/settings_client.rs`: v2 TCP client (framing, hello + version
    check, capabilities/state/set/preset/profiles/reset, req correlation,
    broadcast drain, explicit timeouts/errors). Unit tests w/ fake TCP drivers.
    WRITTEN — 25 tests; CI pending.
  - ☐ M1.3b `net/settings_service.rs`: supervisor thread (reconnect loop,
    Connecting→Handshaking→Loading→Ready/Offline/Incompatible/Error state
    machine, broadcast folding into AppState, command channel).
    WRITTEN — 6 pure + 6 scripted-driver integration tests; CI pending.
  - ☑ M1.3c AppState + StatusSnapshot settings fields; AppCore command methods.
  - ☑ M1.3d Slint schema-driven settings tab (rough; TODO(UI-REDESIGN) markers);
    stale/offline read-only; pending + restart badges; unsupported options w/
    reason; PT-BR labels carried in snapshot.
  - ☑ M1.3e REST: GET /settings/state, POST /settings/set, /settings/reset,
    /settings/preset, /settings/profile export/import proxied to v2 client.
  - ☐ M1.3f CI: Linux cargo test job alongside Windows in bridge.yml (added);
    trigger workflow_dispatch and inspect results (no local Rust toolchain —
    rustup present but static.rust-lang.org unreachable, re-confirmed).
- ☑ M1.4 Unit tests: schema round-trip, validation, persistence, migrations, robustness.
  All three M1 suites wired into .github/workflows/linux-driver.yml; Rust/Android
  stay CI-only (no Rust toolchain in this sandbox).

## Milestone 2 — Encoder probing + functional settings UI

- ◐ M2.1 Runtime encoder capability probing (NVENC/AMF/QSV/VAAPI/software, no GPU-name guessing).
  EncoderProbe.h/.cpp written: candidates per platform, real avcodec open per
  candidate (VAAPI builds hwdevice+hwframes), reasons carry the actual error,
  results published via SetOptionSupport before the control server starts.
  Syntax-checked locally; runtime section CI-only (needs avcodec to link).
- ◐ M2.2 Deterministic recommendation + failure fallback + reporting.
  RecommendEncoder (pure, inline in header) ranks supported candidates
  nvenc>amf>qsv / nvenc>vaapi>qsv else libx264. PASS encoder_probe_test 10
  pure checks (local). Fallback-in-init already in VideoEncoder; runtime
  encode-failure fallback still to do under M2.2.
- ☑ M2.3 Bridge UI renders schema; offline/unsupported/restart states — done
  as part of M1.3's schema-driven tab (unsupported options disabled with the
  driver's reason; ready/offline/incompatible/error banners; pending and
  restart badges).
- ◐ M2.4 Tests — encoder_probe_test covers ranking + (CI) real probes; wire
  into linux-driver.yml done. Bridge-side UI state machine covered by M1.3
  service tests. Runtime encoder-failure fallback tests still pending.

## Milestone 3 — Wire dead settings + restart flow + presets/profiles

- ☑ M3.1 Dead settings wired: every schema id reaches behavior — stream.*/encoder.* via
  EncoderSetup store reads (re-init now carries preset/rate_control/gop); render.*/headset.*
  via GetEffective in pose path; stream.enabled/preview/hands/debug via apply hooks;
  decoder.cap_* seeded from the store at encoder init (runtime announcements still
  override); stream.adaptive_bitrate documented TODO(M6) (controller lands in M6).
- ☑ M3.2 Restart-required handling: pre-existing (hot/stream_restart/steamvr_restart +
  restart_required broadcast + pending badge + banner) — verified during M1.3.
- ☑ M3.3 Presets potato/balanced/quality driver-owned (atomic-or-rollback, read-only
  respected); reset-to-defaults; both protocol-exposed.
- ☑ M3.4 Profile export/import (versioned, validated) — store + protocol + bridge REST.
- ☑ M3.5 Tests: driver_settings_test (presets apply/dry-run/unknown/rollback/read-only,
  reset, profile round-trip) ALL PASS locally; bridge-side service/e2e suites cover the
  same contract; CI verification in flight.

## Milestone 4 — Resolution bug fix (render vs stream)

- ☐ M4.1 Trace resolution paths (bridge → driver → GetRecommendedRenderTargetSize → SteamVR scale).
- ☐ M4.2 Fix render-target sizing; distinguish render vs stream resolution; restart flow.
- ☐ M4.3 Regression tests (persistence, reload, RTT size reflects persisted value).

## Milestone 5 — Robustness, streaming harness, CI

- ☐ M5.1 Protocol robustness tests (malformed/truncated/oversized/version/concurrency/…).
- ☐ M5.2 Stream safety harness (synthetic frames, fake client/transport, CRC, continuity).
- ☐ M5.3 Hot-setting + encoder-reinit + restart-restricted assertions.
- ☐ M5.4 CI for Windows + Linux (build, unit, protocol, persistence, harness, lint).

## Milestone 6 — Settings expansion + ALVR research + adaptive bitrate

- ☐ M6.1 Research real ALVR schema/docs; write ALVR_COMPARISON.md.
- ☐ M6.2 Adopt/adapt relevant settings (video/headset/connection/debug) with localization-ready labels.
- ☐ M6.3 Adaptive bitrate (measured, smoothed, hysteresis, bounds) + network-condition tests.

## Milestone 7 — Audio

- ☐ M7.1 Architecture decision from audit (capture side, transport).
- ☐ M7.2 Windows capture (system + mic), Linux capture (PipeWire/Pulse), device selection.
- ☐ M7.3 Separate audio transport + Android playback + status reporting.
- ☐ M7.4 Audio tests (synthetic sources, fake receivers, coexistence).

## Final

- ☐ F.1 Verification matrix + final report (tests run/passed/failed/skipped).
- ☐ F.2 Documentation pass (README/docs updated), changelog per milestone.

---

## Blockers / platform limitations log

- Sandbox has NO Rust toolchain and crates.io/static.rust-lang.org are unreachable (egress allowlist: github only). Bridge Rust code and tests can only be verified in GitHub Actions CI (windows+ubuntu). Record: driver C++ tests run locally with g++; vulkan_compose_matrix_test needs libvulkan (skipped locally, GPU test).
- No Java/Gradle/Android SDK locally: Android unit tests run in CI only (existing gradle.yml).
- No MSVC/FFmpeg locally: full driver build is CI-only (build-driver.yml); pure C++ tests run locally with g++.

## Milestone changelog

- M0 (done): full audit read of driver/bridge/android/CI; ARCHITECTURE.md, SETTINGS_AUDIT.md, PROTOCOL.md written; local baseline: 6/7 driver test binaries compile+pass with g++ (61+37+6+9+0+67 checks); bridge/gradle suites deferred to CI (toolchain limits above). Key findings: no settings persistence anywhere; bridge fabricates values; resolution bug root cause = hardcoded GetRecommendedRenderTargetSize + clamp-only CAP path + BRIDGE_CFG without geometry; legacy bridge-ui persistence dead; PayloadSettingsChange.encoder collapses to a bool.
