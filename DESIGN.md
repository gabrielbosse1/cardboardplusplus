# CardboardPlusPlus — Desktop UI Design System (`DESIGN.md`)

This document defines the visual language, token architecture, layout rules, icon system, localization contract, and accessibility standards for the CardboardPlusPlus desktop control application (`bridge/crates/cardboard-bridge/ui/*.slint`).

---

## 1. Design Direction & Product Identity

CardboardPlusPlus is an **Operate-mode** desktop VR utility: users open it to verify link health, inspect the headset/camera feed, tune streaming or hand-tracking parameters, map controller gestures, and get back into VR.

- **Character:** Precision optical & studio monitor utility — calm, direct, scannable, hardware-honest.
- **Brand anchors preserved:**
  - The owner's handmade application icon (`ui/icons/logo.png` and `ui/icons/app.ico`) is preserved byte-for-byte without modification.
  - The optical link blue (`#0A84FF` in Black theme, contrast-tuned `#0066DC` in White theme) and cool neutral slate undertones carry the existing product identity forward with full WCAG AA contrast.
- **Signature spatial composition:** The **L-shaped preview arrangement** on **Stream** and **Hand Tracking**:
  - **Bottom-left:** Live headset stereo preview (or phone camera feed) anchored in the lower-left workspace zone.
  - **Top-left (above preview):** Compact live link telemetry strip (driver ↔ phone state, FPS, bitrate, latency, stalls — tabular inline readouts separated by hairline rules, never nested metric cards).
  - **Right pane (beside preview & telemetry):** Clean, sectioned configuration controls with progressive disclosure (**Basic** visible by default, **Advanced** collapsible).

---

## 2. Centralized Design Tokens & Dual Themes

All colors live exclusively in the Slint `Theme` global (`ui/tokens.slint`, re-exported by `ui/app.slint`) and switch reactively from `Theme.is-light` (`BridgeState.theme-name == "white"`). Hardcoded hex colors in components are forbidden except for the optical video frame canvas (`Theme.viewport-bg`) and intentional white-on-accent ink (`Theme.on-accent`).

| Token | Role | Black Theme (`"black"`) | White Theme (`"white"`) | Contrast Notes |
|---|---|---|---|---|
| `bg` | Window canvas | `#0B0C0E` | `#F5F6F8` | Primary workspace ground |
| `rail-bg` | Left navigation rail & top bar | `#101216` | `#EBEEF3` | Subtle shell separation without heavy cards |
| `surface` | Primary elevated panel / popover | `#15181E` | `#FFFFFF` | Used sparingly for genuine spatial zones |
| `surface-subtle` | Recessed group / strip ground | `#111419` | `#F0F2F6` | Subtle grouping without double borders |
| `control-bg` | Interactive input / button fill | `#1C2028` | `#FFFFFF` | Standard control resting surface |
| `control-hover` | Control hover state | `#252A34` | `#E8ECF2` | Clear pointer feedback |
| `control-active` | Control pressed / active segment | `#2E3542` | `#DCE2EC` | Tactile active state |
| `control-disabled` | Disabled control fill | `#14171C` | `#EDF0F4` | Non-interactive surface |
| `viewport-bg` | Video / camera monitor well | `#07080A` | `#0E1014` | Optical dark monitor well in both themes |
| `border` | Hairline section & row divider | `#242933` | `#DCE0E8` | 1px structural separation |
| `border-strong` | Control / input outline | `#343B48` | `#C2C8D4` | ≥ 3:1 boundary clarity where needed |
| `focus-ring` | Keyboard focus indicator | `#3898FF` | `#005FCC` | ≥ 3:1 against both `bg` and `surface` |
| `text-primary` | Primary labels, values, headings | `#F2F4F8` | `#111318` | 17.4:1 (Black) / 16.8:1 (White) |
| `text-secondary` | Descriptions, secondary labels | `#9CA4B4` | `#464E5E` | 7.3:1 (Black) / 8.0:1 (White) — WCAG AA |
| `text-muted` | Disabled labels, units, hints | `#6E7787` | `#687082` | ≥ 4.5:1 (White) / ≥ 4.0:1 (Black) |
| `accent` | Primary action & active state | `#0A84FF` | `#0066DC` | Tuned per theme for ≥ 4.5:1 with `on-accent` |
| `accent-hover` | Primary action hover | `#2994FF` | `#0055B8` | Distinct interactive feedback |
| `accent-subtle` | Selected row / active nav tint | `#0A84FF24` | `#0066DC17` | Soft tint paired with border or weight |
| `on-accent` | Text/icon on `accent` fill | `#FFFFFF` | `#FFFFFF` | ≥ 4.5:1 on White theme `#0066DC` |
| `ok` / `ok-subtle` | Connected / healthy state | `#2AC769` / `#2AC76922` | `#15803D` / `#15803D18` | Paired with text/shape, never color alone |
| `warn` / `warn-subtle` | Pending restart / degraded / stale | `#F5A623` / `#F5A62322` | `#B45309` / `#B4530918` | Readable inline banners, never neon blocks |
| `err` / `err-subtle` | Error / disconnected state | `#F04438` / `#F0443822` | `#DC2626` / `#DC262618` | Clear recovery messaging |

---

## 3. Typography & Hierarchy

- **UI Family:** System platform sans-serif (clean rendering across Windows and Linux).
- **Data / Telemetry Family:** `"Consolas"` / platform monospace, strictly for live numerical readouts, IP addresses, sensor vectors, and log lines.
- **Type Scale:**
  - `title` — `18px`, weight `700`: Page or wizard step title.
  - `section` — `13px`, weight `600`: Section header above a `1px` hairline rule (no ALL-CAPS eyebrow kickers).
  - `body` — `13px`, weight `500` (labels) / `400` (prose): Standard setting row label and body copy.
  - `caption` — `12px`, weight `400`: Concise setting description, inline state note, or secondary readout.
  - `micro` — `11px`, weight `600`: Status tags (`Pending`, `SteamVR restart`), units (`Mbps`, `fps`, `mm`).

---

## 4. Spacing, Radii & Anti-Slop Rules

- **Spacing scale (4px base):** `4px` (tight label/caption pair), `8px` (sibling controls), `12px` (setting row padding), `16px` (pane padding / group gap), `24px` (section separation).
- **Border radii (deliberate hierarchy, never nested pills):**
  - `8px`: Primary viewport frame, floating popover (`GestureEditor`), alert banner.
  - `6px`: Buttons, segmented control outer frame, inputs, dropdowns, navigation rail items.
  - `4px`: Inner active segment inside a `6px` segmented control (`6px - 2px` inset), compact status tag.
  - `9px` (on `18px` tall track): Standard switch toggle only.
- **Explicitly banned patterns:**
  - No card-inside-card or pill-inside-pill.
  - No wrapping individual settings in cards — settings sit in clean rows separated by subtle `1px` rules (`Theme.border`).
  - No ALL-CAPS eyebrow kickers (`STATS`, `OPTIONS`, `CONTROL PLANE`).
  - No one-sided accent bars inside rounded pills.
  - No stretched icon placeholders inside video viewports.
  - No raw protocol ports (`UDP 42069`, `TCP 42075`) or internal schema IDs (`encoder.rate_control`) in normal user-facing settings.
  - No Unicode text symbols (`→`, `✓`, `✗`, `✕`, `<`, `>`) substituting for UI icons.

---

## 5. Icon System

- **Application Icon (Exempt & Untouched):** `ui/icons/logo.png` and `ui/icons/app.ico` are handmade by the project owner and must never be modified.
- **UI Icon Set (`ui/icons/*.svg`):**
  - Unified `24×24` viewBox, `1.75px` stroke width, round caps and joins, monochrome `#FFFFFF` source colorized dynamically via Slint `Image.colorize` using `Theme.text-primary` / `Theme.text-secondary` / `Theme.accent`.
  - Navigation icons: `stream.svg` (headset/display stream), `hand.svg` (hand tracking), `controls.svg` (VR controller), `general.svg` (sliders/preferences), `diagnostics.svg` (telemetry pulse).
  - Utility icons: `check.svg`, `close.svg`, `chevron-down.svg`, `chevron-right.svg`, `chevron-left.svg`, `plus.svg`, `minus.svg`, `alert.svg`, `arrow-right.svg`.
  - Icons appear only where they aid recognition or affordance (navigation rail, steppers, disclosure chevrons, close buttons, status cues) — never as decorative tiles above section headings.

---

## 6. Navigation & Information Architecture (4 Tabs)

The obsolete **Driver Settings** tab is removed completely. Its 18 schema settings, 3 presets, reset, and profile export/import live in their natural task tabs:

1. **Stream (`tab 0`):**
   - **Left L-arm (top):** Compact Link Pipeline Strip (`SteamVR Driver` → `Phone Headset`, live resolution, target/decoded FPS, bitrate, latency, stalls).
   - **Bottom-left (anchor):** Live 16:9 Headset Preview with inline `preview.enabled` toggle and clear live / disabled / waiting / offline empty states.
   - **Right column:**
     - Driver status / pending-restart strip (when applicable).
     - **Presets:** `Potato` / `Balanced` / `Quality` (`settings-preset`).
     - **Video Stream (Basic):** `stream.enabled`, Resolution (`stream.width` × `stream.height`), Frame rate (`stream.fps`), Bitrate (`stream.bitrate_kbps` / Mbps + `Test Link`), `stream.adaptive_bitrate` (stored but has no effect: no adaptive bitrate is implemented), phone decoder cap readout (`decoder.cap_width` × `decoder.cap_height`), and `Apply`.
     - **Headset & Optics:** Per-eye render resolution (`render.width_per_eye` × `render.height_per_eye`) and IPD (`headset.ipd_meters`), clearly badged `SteamVR restart`.
     - **Advanced (collapsible):** Encoder backend (`encoder.name` with per-GPU support & unavailable reasons), Encoder preset (`encoder.preset`), Rate control (`encoder.rate_control`), Keyframe interval / GOP (`encoder.gop`).
2. **Hand Tracking (`tab 1`):**
   - **Left L-arm (top):** Compact Camera → Tracking status strip (Camera FPS, Hands detected, Hand FPS, Tracking state).
   - **Bottom-left (anchor):** Live Phone Camera Preview with inline skeleton overlay toggle (`hand-overlay`) and honest disabled / waiting / active empty states.
   - **Right column:** Unified `Enable hand tracking` (`hands.enabled` + bridge `hand-enabled`), confidence thresholds (`Detection`, `Presence`, `Tracking`), and `Apply`.
3. **Controls (`tab 2`):**
   - Input Mode segmented selector (`Controller`, `Hybrid`, `Full Finger Tracking`), Valve Index (Knuckles) left/right binding columns + interactive controller highlight diagram (or Skeletal Output matrix in Full Finger mode), Mirror Mode, Reset to defaults, anchored `GestureEditor` popover, and `Save controls`.
   - Scope (implemented): bindings are saved to `gesture_bindings.json` in the Bridge data dir only. No protocol sends them to the driver and the driver exposes no gesture buttons; an info banner (`controls-local-note`) states this in the UI.
4. **General (`tab 3`):**
   - **Appearance & Language:** Theme (`Black` / `White`) and Language (`English` / `Português (Brasil)`), applied live across all windows/surfaces and persisted in `<user_data_dir>/ui_preferences.json`.
   - **Setup & Maintenance:** SteamVR driver installer, phone app setup shortcut, guided setup wizard launcher, and Driver Profile actions (`Export profile`, `Import profile`, `Reset driver defaults`).
   - **Diagnostics (collapsible):** Driver log level (`debug.log_level`: `Normal` / `Verbose`), Phone telemetry address & live IMU readout, and Bridge ring log.

---

## 7. Localization & Accessibility

- **Languages:** Full **English (`en`)** and natural **Português (Brasil) (`pt-BR`)** via the centralized `I18n` Slint global plus driver-supplied `label_pt_br` / `description_pt_br` fields for schema rows. Technical identifiers (`h264_nvenc`, `CBR`, `VBR`, `IPD`) remain untranslated.
- **Persistence:** Stored atomically in `<user_data_dir>/ui_preferences.json` and restored before any window (`WizardWindow` or `MainWindow`) is shown.
- **Accessibility:**
  - WCAG AA contrast (≥ 4.5:1 normal text, ≥ 3:1 large text & active UI boundaries) verified in both Black and White themes.
  - Keyboard `FocusScope` + visible `2px` `Theme.focus-ring` on custom interactive controls (tabs, buttons, toggles, segmented buttons, steppers).
  - Semantic `accessible-role` and localized `accessible-label` / `accessible-checked` / `accessible-value` attributes on custom Slint controls.
  - Non-color state cues (every status dot or state color is paired with explicit localized text).

## Controls refinement — extracted incumbent contract

Operate mode; refine, do not replace the application identity. The Controls
surface reuses `ToggleRow`, `Dropdown`, `StepperRow`, `ActionButton`,
`SectionHeader`, `InlineBanner`, and the existing Knuckles image layers. No
new palette, font, icon style, gradients or unrelated-tab changes.

- Preserve the 18/20px page inset, 16px panel inset, 14px section spacing,
  36px binding rows, 12/13px typography, and `Theme` semantic state tokens.
- Capabilities precede bindings. Bindings are a locked informational row,
  never a disabled switch that suggests they can be turned off.
- Both capabilities off means buttons/axes only. Full takes skeletal ownership;
  capacitive curls remain an independent observation capability.
- The 25 leaves per hand share a collision-free `hand*32+target+1` hover token.
  Diagram clicks cycle the corresponding leaves; keyboard-accessible rows
  are the equivalent path for every diagram hotspot.
- Green row feedback/bars and the existing highlight layers show live values.
  Missing tracking clears the preview; offline settings and persistence errors
  are explicit, not silently represented as applied.
- Response options use progressive disclosure in a scrollable, bounded editor.
  EN/PT and both themes must be rendered at 1180×760 and 900×600 in CI.

Impeccable source: pbakaus/impeccable, manual SKILL.md flow. The launcher
could not fetch its engine from the sandbox's blocked release-assets host;
context/document/extract and critique/audit/polish/harden/adapt/clarify are
performed from the skill references against the incumbent sources and CI
renders, not claimed as an executed detector pass.

## Controls refinement — structural Full-ownership affordance (v2)

Operate-mode refinement of the same incumbent world; no new tokens, colors or
patterns were introduced. Contract additions:

- Presets are neutral input styles (Full hand tracking — shipped default,
  Gesture controller, Glove / Index compatible; localized labels, raw ids for
  user presets). Capability states live in the toggles, never the preset
  menu. App compatibility (VRChat / ALVR / OpenGloves) stays in the docs, not
  in labels.
- Full single-interface ownership is structural. While Full hand tracking is
  on, every gesture-derived binding row (all targets except System click/touch
  and the five curl telemetry rows) renders as a real disabled state:
  `Theme.control-disabled` surface, disabled text tokens, no live bar, chevron
  replaced by the drawn `icons/info.svg` in `Theme.accent`. Rows stay visible
  and remain accessible-enabled (their remaining action is the explanation).
- The blue info icon opens `InputInfoTip`, a non-blocking popover in the
  Gesture Editor's popover language (popover-bg/border/radius-lg, 380px,
  word-wrapped, clamped to the window). Hover opens it unpinned (it closes
  when the pointer leaves the trigger); click or keyboard Space/Enter pins it;
  Escape, another trigger, or a capabilities change dismisses it. The tooltip
  copy names the problem and the recovery, EN + PT.
- The bindings section header carries the same icon while Full is on, so the
  explanation is reachable without hunting a grayed row.
- Re-enabling (Full off) restores rows immediately; stored bindings are never
  cleared by capability changes, so no data loss is possible.

Impeccable pass (manual reference flow, launcher engine blocked as above):
critique/audit/polish/harden were applied to the changed surface only —
P0 fixed (locked rows must not be accessibility-disabled: the explanation is
their remaining action), P1 fixed (unpinned tips re-anchor when moving between
row icons; the editor closes when the edited row becomes locked). Contrast
relies on the existing AA-verified text tokens; the icon is drawn SVG in the
alert.svg stroke language, never a Unicode glyph; evidence via the CI render
harness at both shipped sizes, EN/PT, both themes, tooltip-open included.

## Controls copy pass — neutral preset identities (v3)

Refinement of the same surface; no token, layout or component changes:

- Preset identities renamed to neutral, behavior-describing ids:
  `full_hand`, `gesture_controller`, `glove_index` (library schema v3; every
  legacy app-named identity and retired "— built-in" display suffix migrates
  without data loss).
- The preset menu shows localized behavior names only; code-defined entries
  are marked with the drawn `icons/lock.svg` (alert/info stroke language),
  never a "— built-in" text suffix. The shipped default/Reset fallback is
  `full_hand` (documented in INPUT_REDESIGN.md).
- The ownership tooltip is app-agnostic: it names the problem (duplicate
  input) and the recovery (turn off Full hand tracking), EN + PT. A muted
  hint line under the preset row describes the three input styles in
  behavior terms.
- Copy-floor check applied: controls name their action, errors and empty
  states name problem and recovery, no marketing vocabulary in user-facing
  strings (enforced by a banned-word assertion over the Controls i18n
  values in the Slint runtime test).
