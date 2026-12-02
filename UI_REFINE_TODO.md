# Cardboard++ — UI Refinement & Interaction Quality Pass (TODO)

> **Historical record.** This file documents a past work phase and is kept for
> history only; it does not describe the current code. Current behavior:
> `ARCHITECTURE.md`, `PROTOCOL.md`, `DESIGN.md`, `docs/LINUX_PORT.md`.

Focused refinement of the existing Slint UI — not a redesign. Foundation is good;
this pass fixes responsiveness, state clarity, interaction gaps, and consistency.

## Verification tooling (established, reuse throughout)

Local (all verified working this session):

```sh
# 1. Slint compile check (syntax/types/warnings)
LD_LIBRARY_PATH=/tmp/slintstubs /tmp/slintenv/bin/python -c \
  "import slint; slint.load_file('bridge/crates/cardboard-bridge/ui/app.slint'); print('OK')"

# 2. Full runtime test suite (FFI parity, i18n, contrast, 18-settings, icons)
SLINT_TEST_SERVER=1 SLINT_BACKEND=headless LD_LIBRARY_PATH=/tmp/slintstubs \
  /tmp/slintenv/bin/python bridge/crates/cardboard-bridge/tests/ui_slint_runtime_test.py

# 3. Live UI harness: instantiate app headless + MCP server (screenshots, click, hover, scroll, keys)
SLINT_MCP_PORT=65441 SLINT_TEST_SERVER=1 SLINT_BACKEND=headless LD_LIBRARY_PATH=/tmp/slintstubs \
  /tmp/slintenv/bin/python scripts/mcp_harness.py          # background
python3 scripts/mcp_client.py initialize                    # once
# then use scripts/mcp_client.py call <tool> '<json>'  (list_windows, take_screenshot,
# get_element_tree, find_elements_by_id, click_element, hover_element, scroll_element, ...)
```

- Toolchain lives in `/tmp/slintenv` (slint 1.18.1b1 + slint-dev 1.18.1b1, Python 3.11
  patches applied) with stub X libs in `/tmp/slintstubs`. If gone, rebuild per session log.
- Rust: **no local toolchain** (network-blocked). Rust changes verified via GitHub Actions
  CI — push branch, PR to master, watch `bridge.yml` (cargo test, windows + ubuntu).
- Driver C++ tests: `g++` local, only if driver touched (plan: don't touch driver).
- Window resizing for responsive tests: try `win.width = N` on the harness root; fallback =
  temporarily edit MainWindow initial size in `app.slint` and restart harness.

## Tasks — one at a time, test/inspect before marking done

### T1 — Toolchain + baseline audit ✅
- [x] Slint compile, headless runtime, MCP screenshot harness, existing test suite green.
- [x] Baseline screenshot: `baseline_stream.png` (repo root; delete before final commit).
- Audit conclusions recorded in session memory (Controls callbacks unwired; no gesture
  backend; dashboard shows staged values; restart UX = banner only; settings v2 already
  has requested/effective/pending model).

### T2 — §4 Dashboard shows runtime state, never configured state ✅
- [x] Rust `core::active_stream_stats` (effective rows → applied push → 0 offline)
      + unit test; `poll_stats` guarded sets; `state.slint` `active-*` props;
      telemetry cells bind them (measured `stream-fps`/`preview-bitrate-kbps` keep
      precedence). Verified: offline "—" screenshot, connected 1920×1072/60/25 vs
      staged 2880×1620 in panel (`t2_offline.png`, `t2_connected.png`). CI test
      runs in T13.

### T3 — §4 Concise pending/current state in setting rows (widgets.slint) ✅
- [x] SchemaSettingRow: dual Effective/Requested line → single `Current: <effective>`
      line (pending only); one tag — `Pending restart` (non-hot) / `Pending` (hot);
      permanent apply-mode badges removed; `hide-desc: bool` added (for T6);
      hand_page pending line mirrored. i18n: `pending-restart-tag`, `current-prefix`.
- [x] Verified via harness scenario (`scripts/scenario_pending_rows.py`): stream-width
      "Pending restart + Current: 1920" vs fps "Pending + Current: 60", bitrate
      tagless, read-only tag, depends-note, dashboard runtime ≠ configured
      (`t3_pending.png`); compile + runtime suite green.

### T4 — §5 Dismissible SteamVR restart-required modal ✅
- [x] `core::RestartModal` edge-detection (unit-tested: once per episode, dismiss
      suppresses repeats, pending-clear re-arms); `state.slint` `restart-modal-open`
      + `dismiss-restart-modal` + public `hide-restart-modal()`; `push_settings_snapshot`
      drives visibility; wire_callbacks records dismissal + wires `open-steamvr` for
      the main window (fixed pre-existing dead "Launch SteamVR" preview button).
- [x] `app.slint` overlay: scrim click / Esc (FocusScope) / Close / Later all dismiss;
      primary = Restart SteamVR (core note shown in modal when already running);
      stream-level restart keeps banner only. i18n `modal-restart-*` EN/PT.
- [x] Verified: harness modal screenshot, Esc dismissal keeps every Pending tag +
      Current line (`t4_modal.png`, `t4_after_esc.png`); compile + suite green;
      RestartModal unit test runs in CI (T13).

### T5 — §2 Responsive Transmission layout (stream_page.slint) ✅
- [x] Root Rectangle + `wide: root.width >= 780px` (= window ≥ 900, content = window−184):
      wide = side-by-side (left stretch 1.6 / right 1.0, panel min 300 / max 460);
      narrow = single outer-ScrollView column (status → full-width 16:9 preview →
      full-width settings panel, no inner scroll — outer scroll carries it).
      stream_page.slint restructured into local components (StreamStatusCard /
      PreviewFrame / StreamPreviewSection / StreamSettingsColumn / StreamSettingsPanel),
      669 lines, zero content duplication.
- [x] Preview aspect: stacked `height: width*9/16`; wide = inner box
      `min(area.w, area.h*16/9) × 9/16` centered (box ≥ 432px at every wide width,
      so the ~360×202 floor holds); frame keeps viewport-bg + border (image
      contain-letterboxes inside the frame = viewport bg).
- [x] Status strip: `min-height: content preferred` + `vertical-stretch: 0.2` (wide
      only) → grows with tall windows, content vertically centered; stacked = preferred.
- [x] Tests: 1180 (`t5_wide.png`), 1044 (temp preferred-width edit → shot, reverted),
      900 stacked (`t5_stacked.png` + scrolled `t5_stacked_scrolled.png` — full-width
      rows/tags/scroll verified); no overlap/clipping/NaN; compile + suite green.
- **Slint gotcha discovered**: a `Rectangle`'s preferred-height ignores `if`-conditional
  children (collapses to 0) while `VerticalLayout` counts them → the stacked settings
  panel vanished. Fix: keep the panel's ScrollView unconditional and bind
  `preferred-height: settings-col.preferred-height`. Any future Rectangle-in-layout
  with conditional content must bind preferred explicitly.
- **Harness gotcha**: window size is fixed by `preferred-width/height` in app.slint
  (Python `win.width = …` is a silent no-op; no resize MCP tool) — responsive tests
  temporarily edit preferred-width, then revert. Screenshot immediately after harness
  start can race the first layout pass (missing content) — sleep ~1.5s first.

### T6 — §3 Transmission settings grouping & descriptions ✅
- [x] Video Stream grouped: A enable → B resolution (T7 stepper slots here) →
      C fps/bitrate → D adaptive+decoder caps → E actions; 16px group gaps,
      dividers between groups only (incl. before actions in schema mode).
      Each group's `for` lives in a spacing-0 holder — iterations become children
      of the holder, so empty matches add 0px (a `for` directly in a spaced
      layout gives every empty iteration the parent spacing — was a 500px+ gap).
- [x] `hide-desc: true` on stream.enabled/width/height/fps/bitrate; adaptive keeps
      description + depends note; decoder caps + render/IPD keep descriptions.
- [x] Quality presets on top; runtime suite 18/18 green; screenshots
      `t6_top.png`, `t6_scrolled.png`, `t6_final.png` (712 lines).

### T7 — §6 Unified resolution control (new `resolution.slint`)
- [x] `ResolutionControl`: preset dropdown (custom-built themed button + PopupWindow)
      + custom W/H entry + aspect-link toggle (new `icons/link.svg`, `icons/unlink.svg`,
      24×24/1.75px per icon system) + validation. (539 lines; popup renders below the
      button with check on current preset — item *click* not reachable by MCP: the
      popup is a separate window and synthetic clicks resolve in the main window;
      apply-preset shares the commit path verified via Set.)
- [x] Bounds from the SettingsRowModel min/max/step fields (driver truth):
      stream 320–4096/16 & 160–4096/16; render 320–4096/16 & 240–4096/2.
      Grid snap `min + round((v-min)/step)*step`, clamp to range, simple error text
      for non-numeric input ("Enter a number"). Never invent limits.
      (snap-dim in core.rs + unit test; runtime: 3000→3008 snap, "abc" → red
      "Enter a number" line, draft left untouched.)
- [x] Presets passed per usage (on-grid filtered): stream SBS 1280×720, 1920×1072
      (driver default), 2560×1440, 3840×2160; render per-eye 960×1080, 1280×1440,
      1920×2160. Unmatched value ⇒ dropdown shows `Custom — W×H`.
      (Verified: `Custom — 3008×1440`, `Custom — 2000×1504`.)
- [x] Link semantics: linked ⇒ editing one side derives the other from the *current*
      ratio, snapped to that side's grid; unlink ⇒ independent. Aspect chips (linked
      only): 16:9, 4:3, 21:9, 1:1 — set height from width (grid-snapped).
      (Derivation uses the OLD pair captured before settings-edit — deriving after
      the edit is self-referential and no-ops; runtime: W 3000→3008 ⇒ H 1696;
      chip 4:3 ⇒ 2256; Enter ⇒ 1504. Toggle verified via a11y label both ways,
      chips show/hide.)
- [x] Replace separate width/height rows in Video Stream AND render pair in Optics;
      `settings-edit` per side (two calls, existing pipeline). Keep Link test / Apply.
      (Both call sites in the element tree; optics = same component, presets differ.)
- [x] Test: harness — pick preset, custom entry, link toggle, off-grid typing, out-of-
      range clamping (unit-tested), pending tag appears; screenshots
      (`t7_final_control.png`, `t7_b_popup.png`, `t7_m_error.png`,
      `t7_k3_unlink.png`); runtime suite green (11 modules, 18/18, 16 SVGs).
      Enter commit works with `eventType: PressAndRelease`, text `"\n"`.

### T8 — §7 Compact integrated connection status (stream_page top)
- [x] Replace endpoint flow (dot+label+StateTag, arrow icon, dot+label+StateTag) with
      one integrated line: `● SteamVR Driver — state text —— encoder/idle label ——
      Phone — state/IP text — ●`, connecting rule colored by link state (accent when
      both ends live, dim when down), no badges/tags/boxes/arrow image.
- [x] State always carried by text (a11y: color not alone).
- [x] Test: screenshots for offline / driver-only / both-connected states (drive via
      BridgeState props in harness) — `t8_offline.png` (red Offline, dim rules),
      `t8_driver_only.png` (Connected green, dim rules), `t8_both.png` (accent rules,
      `h264_nvenc`, Phone IP). `arrow-right.svg` kept — still used by hand_page.

### T9 — §8 Controls backend: wire gesture callbacks + persistence (Rust)
- [x] New `src/gestures.rs`: `GestureStore` — 2 hands × 12 targets × (4 AND conds +
      1 alt), kinds −1..4 (off/pinch/index/middle/ring/pinky), sensible defaults
      (trigger=pinch, grip=4-finger, A=index, B=middle, grip-force/trigger-val mirror
      grip/trigger, rest unbound), `summary()` → "Pinch" / "Index ≥ 70% + …" /
      "unbound" (UI maps sentinel to i18n), `target_part()` per `TARGET_PART`
      (0→1,1→2,2→3,3→4,4→5,5→6,6→5,7→5,8→6,9→6,10→2,11→1), `target_name()`,
      JSON load/save `<user_data>/gesture_bindings.json` (mirror + input_mode +
      bindings), unit tests. — 7 tests green in CI (bridge/test/test-linux all pass).
- [x] `AppState` (app.rs): add `gestures: GestureStore`, load on startup
      (`AppCore::new` → `GestureStore::load()`).
- [x] `main.rs` wire_callbacks: `row-summary`, `row-bound`, `target-part`,
      `target-name`, `select-gesture-target` (fill sel-* + editor-open=true),
      `set-gesture-target` (write sel-hand/sel-target's binding, gen++, applied=false),
      `mirror-gestures` (flag + copy left→right), `reset-gestures` (defaults),
      `apply-controls` (read input-mode/mirror from UI, persist JSON, applied=true).
- [x] Seed UI `input-mode` / `gesture-mirror` from store at startup
      (`seed_staged_ui`, controls-applied=true).
- [x] NOTE: no driver gesture protocol exists — out of scope; Apply = bridge-side
      persistence (report honestly).
- [x] Test: cargo unit tests run in CI (all 8 jobs green on `e4e295a`);
      FFI parity test `gesture_callbacks_are_declared_and_wired` in ui_redesign.rs;
      harness (`--setup=scripts/scenario_gestures.py`): click Grip row → GestureEditor
      opens with stored conds, click Pinch → push → summary "Index ≥ 70% + …" →
      "Pinch + …" + dirty, mirror OFF→ON copies left→right (right Grip → "Pinch + …"),
      Reset → defaults + dirty, Apply → clean label; screenshots `t9_editor.png`,
      `t9_mirror.png`, `t9_final.png`.

### T10 — §8 Controls layout + hover highlight restoration (controls_page.slint)
- [x] Hover: replace `moved`-based hovered-hand/hovered-part with unique `hover-token`
      (hand*16+target+1; `changed has-hover` set/clear with own-token check) — fixes
      enter-without-move and shared-part (trackpad-x/y) collisions; parent derives
      active part via `target-part`. Works both hands; editor-open still overrides
      with sel-*.
- [x] Layout: flatten to one surface — toolbar row (Input mode segmented + compact
      desc + Mirror + Reset to defaults + Apply), then 3-column main: bindings |
      **centerpiece controller diagram** (taller ~560px, stretch priority, max ~420) |
      bindings. Skeletal note (mode 2) as slim inline banner, not a card.
- [x] Keep GestureEditor popover + all editing paths working (close buttons,
      backdrop, reset paths in app.slint) — verified open/close via IconButton.
- [x] Test: harness — hover Trackpad X → Y keeps part-5 highlight (shared-part
      fix, `t10_hover_ty.png`), Grip hover fires on enter (`t10_hover_grip.png`),
      click row → editor opens, close → gone; mode 2 shows slim banner with all
      3 strings + "Gesture Overrides" (`t10_mode2_v3.png`); diagram measured
      420×560; single-surface toolbar (`t10_fresh_0247.png`); suite green
      (18/18) + COMPILE OK.

### T11 — §9 General Settings redesign (general_page.slint)
- [x] Page header using existing (unused) `I18n.general-title` + about line.
- [x] Single surface with internal sections (Appearance & Language / Setup /
      Driver Profile / Diagnostics) separated by Dividers + SectionHeaders — no
      per-section card borders (anti nested-card/excessive-border slop).
- [x] Preserve every setting/control/action (theme, language, path, launch, VR,
      reinstall, log level, profile export/import/reset, diagnostics disclosure).
- [x] Test: harness — all 6 action buttons + 4 segments present & clickable,
      theme (Black/White) and language (EN/PT-BR) switch live with label proof,
      diagnostics disclosure opens (log level row + phone address + IMU mono
      box + event log verified, `t11_tall.png`), screenshots both themes
      (`t11_white.png` / `t11_pt.png`); suite 18/18 + COMPILE OK;
      1 `radius-lg` (surface only).

### T12 — §10 Visual consistency pass (all pages)
- [x] Walk screenshots of every tab (stream/hands/controls/general + wizard) in both
      themes: spacing rhythm 4/8/12/16/24, radii 8/6/4, type hierarchy, no pill-in-
      pill / nested cards / gratuitous gradients, every state color paired with text,
      focus rings + accessible-* on custom controls.
      — 4 tabs × 2 themes verified (labels + brightness + 1180×760 dims per shot,
      `t12b_*`), wizard via new `--ui/--root` harness args (`t12_wizard_win.png`,
      680×500): step tag, EN/PT, progress bar, 18px title. Radii: only
      circle-geometry (dots/knobs/4px bars) off-scale; no nested radius-lg; no
      gradients; no ALL-CAPS; no Unicode symbols (≥/… in gesture summaries remain
      the spec exception); every state color carries text (Offline, Not installed,
      Driver offline, Unbound); focus rings present on all interactive custom
      controls (ActionButton/SegmentOption/Disclosure/IconButton/Switch/steppers).
- [x] Fix findings; re-run suite after each fix batch.
      — Batch 1 type hierarchy (10 sites): SectionHeader 14→13/600, TelemetryCell
      14→13/700 mono, restart-modal title 16/600→18/700, wizard step title
      20→18/700, preview/cam/editor headings 14→13/600, wizard brand 14→15 to
      match app bar (15/700 wordmark = brand exception, only off-scale size left).
      Batch 2 Controls toolbar: mode desc was squeezed to ~115px (5-line wrap) and
      Mirror label to 6 lines — desc moved to its own full-width caption row
      (926px), Mirror VL min-width 150 (`t12b_controls_black.png` pre-fix →
      programmatic post-fix proof). Suite 18/18 + COMPILE OK after each batch.

### T13 — §12 Multi-size + flow testing
- [x] Harness screenshots: 1180×760, ~1044×700, ~900×600 (stacked), wide ~1600 —
      stream page responsive check; controls + general at 900 and wide.
      — sizes via temporary preferred-width/height edits (restored 1180×760):
      1044 wide two-col (preview x200 / settings x697), 900 = stacked by
      contract (page width 716 < 780 breakpoint — correct), 1600 wide
      (settings x1140); controls+general labels OK at 900 and wide;
      shots `t13_*_1044/900/wide.png` (dims asserted 1044×700 / 900×600 /
      1600×900).
- [x] Flows: resolution preset→custom→link→pending; restart modal show/dismiss/
      re-arm; controls hover→select→edit→apply; general theme/language/profile.
      — resolution: quality preset stages 1280/720/8000 + Pending tags
      (settings-rows seeded in scenario_general), custom field-commit → Set →
      "Custom — 2000×1120" (aspect derive from old), Test link present,
      `Current:` readouts live. Restart modal: shown via restart-modal-open
      ("Restart required" + Restart SteamVR) → Close → gone (`t13_restart_modal.png`);
      re-arm/rising-edge = Rust thread_local (cargo tests). Controls: row click →
      editor opens (IconButton 0→3, title "Left hand · Trackpad X") → close →
      mode switch → "Apply controls (unsaved changes)" → Apply → "Apply controls
      to driver". General: theme Black↔White (brightness 21↔244), language
      EN↔PT-BR labels; profile buttons honest-disabled offline.
- [x] `ui_slint_runtime_test.py` extended: active-* props, restart-modal props/
      callback, resolution control strings, gesture FFI parity (new main.rs on_*
      handlers exist on BridgeState), link/unlink icons in SVG contract.
      — sections 9–11: active-*/latency/net-decoded roundtrip; restart-modal-open
      + settings-restart-level + hide-restart-modal() clears flag & fires
      dismiss; EN/PT res-custom-prefix + snap-dim dispatch; 9 gesture handlers
      on BridgeState AND main.rs; link/unlink referenced in .slint.
- [x] Full suite green locally; push branch; PR to master; CI green (bridge.yml both
      OSes + linux-driver.yml untouched).
      — local: COMPILE OK + suite ALL PASS after each batch; CI 8/8 PASS as of
      T12 (`9dbc64c`); T13 push re-checked after.

### T14 — §14 Final report
- [x] 9 numbered points: (1) completed tasks, (2) state-semantics decisions,
      (3) responsive behavior, (4) resolution control behavior + driver limits used,
      (5) restart modal behavior, (6) Controls backend truth + limitations,
      (7) test results (local + CI), (8) known limitations, (9) files changed.
      — written to `FINAL_REPORT.md` (repo root); evidence `t*.png` shots
      deleted from the workspace before this final commit.

### T15 — Post-report feedback round (resolution/IPD/camera/hand layout)
- [x] Resolution control: two stacked mechanisms felt wrong — now mode-based
      behind the link toggle: LINKED = preset dropdown only (pair follows the
      preset), UNLINKED = free W × H + Set. Aspect chips removed (duplicated
      the dropdown). Verified: linked shows both dropdowns and no W×H fields;
      unlink swaps the stream control to `Stream width/height` fields with the
      dropdown gone; relink restores. Both controls (stream + render) share
      `ResolutionControlInner`.
- [x] IPD dead space (128px): the `headset.ipd_meters` `for` sat bare in the
      `spacing: 16px` group — eight empty iteration wrappers each punched a
      16px hole. Added the T6 zero-spacing holder; dropdown→IPD gap now 71px
      (was 265) at 1400px window.
- [x] Camera preview sized to the camera stream: frame box derives its aspect
      from `camera-frame.width/height` (16:9 empty-state fallback), same
      centered-letterbox treatment as the headset preview.
- [x] Hand page restructured (no L-shape): status row ~1/5 (endpoint chain +
      telemetry + no-hands note), preview ~3/5 (bigger), settings bar ~1/5
      (line A: Tracking header · enable+pending · overlay · Apply; line B:
      three confidence steppers) with internal ScrollView. Row math at 760:
      status 139px / preview ≈375px / settings 139px. Empty-state copy
      "on the right" → "below" (EN+PT).
- [x] Gates: COMPILE OK + suite ALL PASS after each edit batch; evidence
      shots `t17_*` pixel-verified on disk (nav selection + column diff).

## Hard rules (from spec)
- Refine only — no design-system/identity change; keep palette, tokens, voice.
- One task at a time; test before marking done; implement, don't just plan.
- No driver/encoding/protocol changes; backend edits only for UI state semantics
  (allowed: dashboard active-*, restart-modal state, gesture store persistence).
- Dismissing restart modal never discards pending settings or blocks the app.
- Dashboard never shows configured-but-unapplied values as runtime.
- Resolution limits come from DriverSettings.cpp schema — never invented.
- Preserve all existing functionality (controller editing, persistence, all settings).
- google_calendar app is off — must ask user to enable before any use.
