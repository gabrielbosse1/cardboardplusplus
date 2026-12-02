# Cardboard++ — UI Refinement Pass: Final Report

> **Historical record.** This file documents a past work phase and is kept for
> history only; it does not describe the current code. Current behavior:
> `ARCHITECTURE.md`, `PROTOCOL.md`, `DESIGN.md`, `docs/LINUX_PORT.md`.

Branch: `arena/f51061c8-cardboardplusplus` (PR #16) · Base: `0c6fccd` · 9 commits, 37 files, +4031/−738.

## 1. Completed tasks

| Task | Delivered |
|---|---|
| T1 Toolchain + baseline | Headless Slint runtime, MCP screenshot harness, baseline audit (Controls unwired, no gesture backend, staged-vs-runtime confusion). |
| T2 Dashboard runtime state | Rust `core::active_stream_stats` (effective → applied → 0 offline) + `active-*` props; dashboard never shows configured state. |
| T3 Concise pending rows | Single `Current: <effective>` line, one pending tag (`Pending` hot / `Pending restart`), permanent apply-mode badges removed. |
| T4 Restart modal | `Restart required` modal on the steamvr-restart rising edge (Rust `thread_local`), dismiss path on the Slint side. |
| T5 Responsive layout | Wide L-shape vs single scrolling column; unconditional ScrollView; verified at 900/1044/1180 (+1600 in T13). |
| T6 Video Stream groups | §3 groups A–E with spacing-0 holders, dividers between groups only. |
| T7 Resolution control | `resolution.slint`: steppers (snap via `core::snap_dim`), aspect chips, `Custom — W×H` label, Set/Enter commit, derive-from-old, link/unlink. |
| T8 Endpoint status line | Compact integrated line in `StreamStatusCard` (driver ↔ phone, encoder name/idle, accent rules when both connected). |
| T9 Gesture backend | `gestures.rs` GestureStore (2×12 bindings, JSON persistence, corrupt→defaults, clamped), 9 FFI handlers, mirror/reset/apply flows. |
| T10 Controls single-surface | One surface + toolbar row + slim mode-2 banner; hover-token highlight fix (shared parts keep highlight). |
| T11 General single-surface | Page header (`general-title` + about line), four sections inside ONE surface with Divider/SectionHeader/DisclosureHeader; footer duplicate removed. |
| T12 Visual consistency | Type hierarchy aligned to DESIGN.md (10 sites), Controls toolbar wrap fix, 4 tabs × 2 themes + wizard screenshot walk, token audits clean. |
| T13 Multi-size + flows | 1180/1044/900(stacked)/1600 sizes, all four interaction flows green, suite extended with sections 9–11. |
| Settings-lifecycle fix (parallel) | Four root causes of "stuck pending" fixed (`6d674c9`): no-runtime-case ids returning false, unchanged-params false, preset/rate_control/gop never applied, pending cleared only for changed id — plus failed-apply detail, late-ack handling, broadcast ordering, timeout→`state()` refresh. |

## 2. State-semantics decisions

- **Dashboard = runtime, panel = configured.** `active-width/height/fps/bitrate-kbps` resolve effective → applied → 0 when offline; latency/decode come from `latency-ms`/`net-decoded-fps`.
- **Pending is a delta, not a mode.** Tags render only when `requested != effective`; the row shows one `Current: <effective>` line. Hot changes tag `Pending`, restart-flavored ones `Pending restart`.
- **Apply acks are idempotent.** "Nothing to do" is success; every schema id has a runtime case; pending clears only when the rebuild's inputs are satisfied; timeouts refresh from `state()` instead of leaving stale `pending:true`.
- **Gesture Apply is bridge-side persistence.** There is no driver gesture protocol (see §6); Apply writes JSON only, and the UI says so honestly.
- **User-facing labels ≠ schema ids.** Preset chips read `Low/Balanced/High` while keys stay `potato/balanced/quality`; friendly copy with correct identifiers underneath.
- **State color always carries text** (`Offline`, `Not installed`, `Driver offline`, `Unbound`, `Pending`); disabled controls reflect real readiness (`settings-status == "ready"`).

## 3. Responsive behavior

- **Breakpoint:** content width ≥ 780 px → wide L-shape (status + preview left, settings column right); below → single scrolling column. Window 900 px ⇒ page 716 px ⇒ stacked (correct by contract); window ≥ ~964 px ⇒ wide.
- **Verified sizes:** 1180×760 (default), 1044×700 (wide, settings x697), 900×600 (stacked), 1600×900 (wide, settings x1140) — all shots dimension-asserted; Controls (3-column + diagram, max 420 px) and General (single column) checked at 900 and wide.
- **Wizard** is its own 680×500 window (step tag, EN/PT, progress bar, Next/Skip).
- Window resize is only scriptable via `preferred-width/height` (harness `win.width` is a no-op); size edits were temporary and restored to 1180×760.

## 4. Resolution control behavior + driver limits used

- Steppers for W/H/fps/bitrate/IPD/render sizes route typed text through `core::snap_dim` (invalid → `err-number`); aspect chips (16:9 / 4:3 / 21:9 / 1:1); dropdown shows the matched preset or `Custom — W×H` (PT: `Personalizado —`); `Set` or Enter commits the focused side; non-preset values derive the other side from the old ratio (2000 → 2000×1120 verified); link/unlink toggle with dedicated SVGs.
- Driver limits (`DriverSettings.cpp`): `stream.width` 320–4096 step 16 def 1920; `stream.height` 160–4096 step 16 def 1072; `stream.fps` 1–120 def 60; `stream.bitrate_kbps` 500–100000 step 500 def 20000; `render.width_per_eye` 320–4096 step 16 def 960; `render.height_per_eye` 240–4096 step 2 def 1080; `headset.ipd` 0.050–0.080 step 0.001 def 0.064; presets `potato/balanced/quality` (1280×720@8000 / 1920×1072@16000 / 2560×1440@30000); `stream.adaptive_bitrate` depends on `stream.enabled`.

## 5. Restart modal behavior

- **Rising edge (Rust):** `restart-level == "steamvr"` && any pending && `apply_mode == "steamvr_restart"` — armed once per pending episode via `thread_local`, so dismiss can't re-open the same episode; a new qualifying pending set re-arms it.
- **Slint surface:** `restart-modal-open` + `settings-restart-level`; `hide-restart-modal()` clears the flag and fires `dismiss-restart-modal()`. Actions: `Close` / `Later` (dismiss) and `Restart SteamVR` (open SteamVR).
- Stream-restart-flavored changes use the banner path, not the modal. Verified: forced-open shows `Restart required` → Close → gone (`t13_restart_modal.png`); edge logic covered by cargo tests.

## 6. Controls backend truth + limitations

- **Truth:** `GestureStore` holds 2 hands × 12 targets, persisted to `<user_data>/gesture_bindings.json` (`input_mode`, `mirror`, `bindings`); corrupt files fall back to defaults; values clamped. Defaults: trigger=pinch@0, grip=kinds 1–4@70, A=index, B=middle, grip-force/trigger-value copy grip/trigger, targets 4–9 unbound, mode 1 + mirror on. Nine FFI handlers (`row-summary`, `row-bound`, `target-part`, `target-name`, `select/set-gesture-target`, `mirror-gestures`, `reset-gestures`, `apply-controls`) exist on `BridgeState` and in `main.rs`.
- **Limitation (by scope):** there is **no driver gesture protocol** — Apply persists bridge-side only; feeding gestures into SteamVR bindings is out of scope. Driver-side binding would need a new protocol.
- Hover highlight uses a per-row token (`hand*16+target+1`) so shared parts (Trackpad X/Y) keep one highlight; the editor overrides hover while open.

## 7. Test results (local + CI)

- **Local gates (green after every batch):** Slint compile of `app.slint` (deprecation warnings only); runtime suite **ALL PASS** — 11 modules, 18/18 relocated driver settings, 16 unified SVGs, WCAG AA in Black & White, EN + PT-BR, plus new sections: active-*/telemetry roundtrip, restart-modal surface (`hide-restart-modal()` clears + fires dismiss), EN/PT `res-custom-prefix` + `snap-dim` dispatch, 9 gesture FFI handlers on both sides, link/unlink referenced by the UI. Driver C++ tests via g++: 82 + 71 assertions (settings lifecycle incl. `req==21` echo + failed-ack detail).
- **CI (GitHub Actions):** 8/8 jobs green through T12 (`9dbc64c`): bridge (Windows + Ubuntu cargo, ~285 tests), build Debug/Release, driver, installer, test, test-linux. T13 (`b07474d`) run in flight at report time.

## 8. Known limitations

1. No local Rust toolchain (network-blocked) — Rust changes verified via CI only.
2. MCP wheel events don't reach root-level ScrollViews (test-server artifact); content below the fold was verified by temporarily enlarging the window instead. Inner column scrolls work.
3. Screenshot `read_file` delivery intermittently returns mismatched frames — programmatic checks (labels, sizes, brightness) are authoritative; on-disk files were dimension-verified.
4. Harness has no Rust: preset staging / theme / language / gestures run through Python scenario mirrors (`scenario_*.py`); `settings-rows` are seeded there because `settings_service` doesn't exist in-process.
5. Brand wordmark is 15 px (documented off-scale exception, aligned app bar ↔ wizard).
6. Micro-spacing values (2/6/10/14 px) remain as icon/label gaps; the major rhythm (4/8/12/16/24) is clean — mass-churn judged riskier than benefit.
7. Gesture Apply does not reach the driver (see §6).

## 9. Files changed

- **Rust (bridge):** `gestures.rs` (new, 408), `core.rs` (+268: restart modal, active stats, settings-lifecycle), `main.rs` (+174: FFI handlers, edge logic, casts), `app.rs`/`lib.rs`/`paths.rs` (wiring), `settings_service.rs`/`settings_client.rs` (pending fix), `settings_pending_regression.rs` (new, 386), `ui_redesign.rs` (+79).
- **Slint UI:** `stream_page.slint` (±1138: groups, status card, stacked/wide), `controls_page.slint` (±254: single-surface, hover tokens, toolbar), `resolution.slint` (new, 542), `general_page.slint` (±70: single-surface), `app.slint` (+99: RestartModal, layout), `state.slint` (+29), `widgets.slint` (±55), `hand_page.slint` (±19), `i18n.slint` (+19), `wizard.slint` (±4), `icons/link.svg` + `icons/unlink.svg` (new).
- **Driver C++ (tests/protocol only):** `driver_settings_test.cpp` (+63), `control_protocol_test.cpp` (+4), `ControlServer`/`HmdDriver`/`EncoderSetup` (ack detail + casts).
- **Tooling:** `scripts/mcp_harness.py` (+115: bs.* kwargs, --setup, --ui/--root, snap_dim/settings_edit sims), `mcp_client.py`, `shot.py`, `scenario_gestures.py`, `scenario_general.py`, `scenario_pending_rows.py`.
- **Tests/docs:** `ui_slint_runtime_test.py` (+88: sections 9–11), `UI_REFINE_TODO.md` (task log), this report.

## Addendum — T15 post-report feedback round

Four review fixes shipped after this report (see `UI_REFINE_TODO.md` T15):

1. **Resolution control modes** — the link toggle now switches between *linked*
   (preset dropdown only; W×H follow the preset) and *unlinked* (free W × H +
   Set). The aspect-chip row was removed as redundant.
2. **IPD dead space** — the settings `for` around `headset.ipd_meters` was
   missing the zero-spacing holder, so eight empty wrappers × 16px spacing =
   128px of gap before Advanced Encoder; fixed (gap now 71px, matches sibling
   sections).
3. **Camera preview aspect** — the camera viewport box now sizes itself from
   the camera frame's pixel dimensions (16:9 fallback before the first frame),
   mirroring the headset preview's stream-sized treatment.
4. **Hand page layout** — L-shape dropped for three stacked rows: status ~1/5
   (endpoints + telemetry + no-hands note), preview ~3/5 (frame aspect-fit to
   the camera stream), settings ~1/5 (one organized bar: enable/overlay/Apply
   + three confidence steppers). Empty-state copy updated EN/PT.
