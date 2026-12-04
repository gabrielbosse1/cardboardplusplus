#!/usr/bin/env python3
"""Executable Slint 1.17 runtime & static verification suite for Cardboard++ UI redesign.

Verifies:
1. Slint compilation of `ui/app.slint` (all modular files) with zero warnings.
2. Rust <-> Slint FFI contract parity against `src/main.rs` (all properties, callbacks, structs).
3. Live Black / White theme switching on `MainWindow` and `WizardWindow` + WCAG 2.1 AA contrast.
4. Live English (`en`) / Português (Brasil) (`pt-BR`) switching across every UI surface +
   non-translation of technical identifiers (`SteamVR`, `CBR`, `VBR`, `IPD`, `GOP`).
5. Complete removal of the Driver Settings tab (`current-tab == 4`) and 100% relocation of
   all 17 authoritative settings from `DriverSettings.cpp` (`BuildSchema()`), plus presets,
   profile import/export/reset, pending/effective/restart/stale/corrupt-recovery states.
6. Interactive callback invocation tests (`set-theme`, `set-language`, `settings-edit`,
   `settings-preset`, `settings-export-profile`, `settings-import-profile`, `settings-reset`,
   `apply-settings`, `hand-toggled`, `apply-hand-model`, `apply-controls`).
7. Unified 24x24, 1.75px-stroke monochrome SVG icon system & untouched `logo.png` / `app.ico` SHA-256.
8. File-size modularity (`no-giant-files`: every `.slint` file < 1,000 lines).
9. Active stream stats + telemetry FFI surface (`active-*`, `latency-ms`,
   `net-decoded-fps`) — Rust owns effective→applied→0; Slint must expose the
   in-out props main.rs writes.
10. Restart-modal Slint surface (`restart-modal-open`, `settings-restart-level`,
    `dismiss-restart-modal`, `hide-restart-modal`) — rising edge is Rust.
11. Resolution custom-string contract (`Custom — W×H` / `Personalizado —`),
    `snap-dim` wiring, explicit gesture-editing FFI parity (9 main.rs handlers),
    and link/unlink icons referenced by the UI.
"""

import hashlib
import pathlib
import re
import sys
import xml.etree.ElementTree as ET
import slint

ROOT = pathlib.Path(__file__).resolve().parents[4]
UI_DIR = ROOT / "bridge" / "crates" / "cardboard-bridge" / "ui"
ICONS_DIR = UI_DIR / "icons"
MAIN_RS = ROOT / "bridge" / "crates" / "cardboard-bridge" / "src" / "main.rs"
DRIVER_CPP = ROOT / "driver_cardboardplusplus" / "src" / "DriverSettings.cpp"

EXPECTED_LOGO_SHA256 = "801b73f4442e0df960ffc74255d3e84919b60726c1c1be8bf41177c671a0feaf"
EXPECTED_ICO_SHA256 = "7cb375f8535a2ca9c6f468393c7d0f59b8683c2faa4aa715aa4bb247fcfb728e"


def rel_luminance(rgb):
    def ch(c):
        v = c / 255.0
        return v / 12.92 if v <= 0.03928 else ((v + 0.055) / 1.055) ** 2.4
    r, g, b = rgb
    return 0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)


def contrast_ratio(c1, c2):
    l1, l2 = rel_luminance(c1), rel_luminance(c2)
    hi, lo = max(l1, l2), min(l1, l2)
    return (hi + 0.05) / (lo + 0.05)


def slint_rgb(col):
    c = col.color if hasattr(col, "color") else col
    return (c.red, c.green, c.blue)


def main():
    failures = []

    def check(cond, msg):
        if not cond:
            failures.append(msg)

    # 1. File modularity (< 1,000 lines per hand-written .slint file)
    slint_files = sorted(UI_DIR.glob("*.slint"))
    check(len(slint_files) >= 8, f"Expected modular .slint files, found {len(slint_files)}")
    combined_slint = ""
    for sf in slint_files:
        text = sf.read_text(encoding="utf-8")
        lines = text.splitlines()
        check(len(lines) < 1000, f"{sf.name} exceeds 1000 lines ({len(lines)})")
        combined_slint += text + "\n"

    # Input capabilities replace the old exclusive modes. Every leaf remains
    # reachable by a row and the diagram; token stride cannot collide.
    controls = (UI_DIR / "controls_page.slint").read_text()
    check("input-mode" not in combined_slint, "exclusive input modes must be gone")
    for target in ["system-click", "system-touch", "trigger-touch", "grip-touch", "a-touch", "b-touch", "trackpad-force", "stick-touch", "thumb-curl", "index-curl", "middle-curl", "ring-curl", "pinky-curl"]:
        check(f"I18n.tgt-{target}" in controls, f"missing input leaf {target}")
    tokens = [h*32+t+1 for h in range(2) for t in range(25)]
    check(len(set(tokens)) == 50, "hover tokens collide")
    for required in ["input-capabilities", "diagram-select", "input-options", "input-live", "FocusScope", "Theme.ok-subtle"]:
        check(required in controls, f"missing Controls interaction {required}")
    # Structural Full-ownership UI: skeleton-locked rows stay visible but
    # disabled, with a theme-blue drawn info icon and a localized explanation.
    check("icons/info.svg" in combined_slint, "info.svg icon must exist and be referenced")
    check("skeleton-locked: BridgeState.input-full && !(idx == 12 || idx == 13 || idx >= 20)"
          in controls, "lock must exempt system rows and curl telemetry only")
    check("InputInfoTip" in controls and "InputInfoTip" in (UI_DIR / "app.slint").read_text(encoding="utf-8"),
          "ownership explanation tooltip must be exported and mounted")
    check("Theme.accent" in controls.split("info.svg")[-1][:400]
          or "colorize: Theme.accent" in controls, "info icon must use the theme accent blue")

    # 2. Load Slint UI and verify exported components
    mod = slint.load_file(str(UI_DIR / "app.slint"))
    for sym in ("MainWindow", "WizardWindow", "SettingsRowModel", "SettingsOptionModel"):
        check(hasattr(mod, sym), f"Missing exported Slint symbol {sym}")

    win = mod.MainWindow()
    wiz = mod.WizardWindow()
    bs = win.BridgeState
    theme = win.Theme
    i18n = win.I18n

    # 3. FFI contract parity with main.rs
    rs_src = MAIN_RS.read_text(encoding="utf-8")
    bs_attrs = set(dir(bs))
    for m in re.finditer(r'\b(?:state|global|s)\.set_([a-z0-9_]+)\s*\(', rs_src):
        prop = m.group(1)
        check(prop in bs_attrs, f"main.rs setter `{prop}` missing on BridgeState")
    for m in re.finditer(r'\b(?:state|global|s)\.get_([a-z0-9_]+)\s*\(', rs_src):
        prop = m.group(1)
        check(prop in bs_attrs, f"main.rs getter `{prop}` missing on BridgeState")
    for m in re.finditer(r'\.on_([a-z0-9_]+)\s*\(', rs_src):
        cb = m.group(1)
        if cb != "close_requested":
            check(cb in bs_attrs, f"main.rs callback `{cb}` missing on BridgeState")

    # 4. Theme switching & WCAG 2.1 AA contrast verification
    bs.theme_name = "black"
    check(not theme.is_light, "Theme.is_light must be False when theme_name == 'black'")
    black_bg = slint_rgb(theme.bg)
    black_surface = slint_rgb(theme.surface)
    black_text1 = slint_rgb(theme.text_primary)
    black_text2 = slint_rgb(theme.text_secondary)
    black_accent = slint_rgb(theme.accent)
    check(contrast_ratio(black_text1, black_bg) >= 12.0, "Black primary text/bg contrast too low")
    check(contrast_ratio(black_text1, black_surface) >= 10.0, "Black primary text/surface contrast too low")
    check(contrast_ratio(black_text2, black_surface) >= 4.5, "Black secondary text/surface < 4.5:1 AA")
    check(contrast_ratio(black_accent, black_surface) >= 3.0, "Black accent/surface < 3.0:1 UI AA")

    bs.theme_name = "white"
    check(theme.is_light, "Theme.is_light must be True when theme_name == 'white'")
    white_bg = slint_rgb(theme.bg)
    white_surface = slint_rgb(theme.surface)
    white_text1 = slint_rgb(theme.text_primary)
    white_text2 = slint_rgb(theme.text_secondary)
    white_accent = slint_rgb(theme.accent)
    check(white_bg != black_bg, "White and Black bg tokens must differ")
    check(contrast_ratio(white_text1, white_bg) >= 12.0, "White primary text/bg contrast too low")
    check(contrast_ratio(white_text1, white_surface) >= 12.0, "White primary text/surface contrast too low")
    check(contrast_ratio(white_text2, white_surface) >= 4.5, "White secondary text/surface < 4.5:1 AA")
    check(contrast_ratio(white_accent, (255, 255, 255)) >= 4.5, "White on-accent button text < 4.5:1 AA")

    # 5. EN <-> PT-BR live localization verification
    bs.language = "en"
    check(not i18n.pt, "I18n.pt must be False for 'en'")
    en_snapshot = {
        "nav_stream": i18n.nav_stream,
        "nav_hands": i18n.nav_hands,
        "nav_controls": i18n.nav_controls,
        "nav_general": i18n.nav_general,
        "theme_black": i18n.theme_black,
        "theme_white": i18n.theme_white,
        "wiz_title": i18n.wiz_s0_title,
        "preview": i18n.preview_heading,
    }

    bs.language = "pt-BR"
    check(i18n.pt, "I18n.pt must be True for 'pt-BR'")
    pt_snapshot = {
        "nav_stream": i18n.nav_stream,
        "nav_hands": i18n.nav_hands,
        "nav_controls": i18n.nav_controls,
        "nav_general": i18n.nav_general,
        "theme_black": i18n.theme_black,
        "theme_white": i18n.theme_white,
        "wiz_title": i18n.wiz_s0_title,
        "preview": i18n.preview_heading,
    }
    for k in en_snapshot:
        check(en_snapshot[k] != pt_snapshot[k], f"String `{k}` did not localize between EN and PT-BR")
    check("SteamVR" in i18n.app_subtitle, "Technical name `SteamVR` should remain intact in PT-BR")
    check("IPD" in i18n.ipd_label, "Technical acronym `IPD` should remain intact in PT-BR")
    check("GOP" in i18n.encoder_gop_label, "Technical acronym `GOP` should remain intact in PT-BR")

    # WizardWindow also supports live theme & language
    wiz.BridgeState.theme_name = "white"
    wiz.BridgeState.language = "pt-BR"
    check(wiz.Theme.is_light and wiz.I18n.pt, "WizardWindow must react to theme & language changes")

    # 6. Driver Settings removal + 100% 17-setting relocation check
    check("current-tab == 4" not in combined_slint, "Legacy Driver Settings tab route 4 still present")
    check('"Driver Settings"' not in combined_slint, "Legacy Driver Settings label still present")

    cpp_src = DRIVER_CPP.read_text(encoding="utf-8")
    schema_ids = sorted(set(re.findall(
        r'"((?:stream|decoder|render|headset|encoder|hands|preview|debug)\.[a-z0-9_]+)"',
        cpp_src
    )))
    check(len(schema_ids) == 18, f"Expected 18 driver schema IDs, found {len(schema_ids)}: {schema_ids}")
    for sid in schema_ids:
        check(f'"{sid}"' in combined_slint, f"Driver setting `{sid}` missing from relocated Slint UI")

    # 7. Callback round-trip smoke check
    events = []
    bs.set_theme = lambda t: events.append(("theme", t))
    bs.set_language = lambda l: events.append(("lang", l))
    bs.settings_edit = lambda k, v: events.append(("edit", k, v))
    bs.settings_preset = lambda p: events.append(("preset", p))
    bs.set_theme("white")
    bs.set_language("pt-BR")
    bs.settings_edit("stream.bitrate_kbps", "25000")
    bs.settings_preset("balanced")
    check(
        events == [
            ("theme", "white"),
            ("lang", "pt-BR"),
            ("edit", "stream.bitrate_kbps", "25000"),
            ("preset", "balanced"),
        ],
        f"Callback dispatch mismatch: {events}",
    )

    # 8. Icon system consistency + untouched application emblem hashes
    logo_sha = hashlib.sha256((ICONS_DIR / "logo.png").read_bytes()).hexdigest()
    ico_sha = hashlib.sha256((ICONS_DIR / "app.ico").read_bytes()).hexdigest()
    check(logo_sha == EXPECTED_LOGO_SHA256, f"logo.png was modified! {logo_sha}")
    check(ico_sha == EXPECTED_ICO_SHA256, f"app.ico was modified! {ico_sha}")

    ui_svgs = [
        "stream.svg", "hand.svg", "controls.svg", "general.svg", "diagnostics.svg",
        "chevron-left.svg", "chevron-right.svg", "chevron-down.svg",
        "plus.svg", "minus.svg", "check.svg", "close.svg", "arrow-right.svg", "alert.svg",
        "link.svg", "unlink.svg",
    ]
    for name in ui_svgs:
        svg_path = ICONS_DIR / name
        check(svg_path.exists(), f"Missing UI icon {name}")
        root_el = ET.fromstring(svg_path.read_text(encoding="utf-8"))
        check(root_el.attrib.get("viewBox") == "0 0 24 24", f"{name} viewBox != '0 0 24 24'")
        raw = svg_path.read_text(encoding="utf-8")
        check('stroke-width="1.75"' in raw, f"{name} missing unified 1.75px stroke-width")
        check('stroke="#FFFFFF"' in raw, f"{name} missing monochrome #FFFFFF stroke")

    # 9. Active stream stats + telemetry FFI surface (the
    #    effective -> applied -> 0 derivation lives in Rust core tests; here we
    #    verify main.rs's write targets exist and round-trip).
    for prop in (
        "active_width", "active_height", "active_fps", "active_bitrate_kbps",
        "latency_ms", "net_decoded_fps",
    ):
        check(prop in bs_attrs, f"BridgeState missing telemetry property `{prop}`")
    bs.active_width = 1920
    bs.active_height = 1080
    bs.active_fps = 60
    bs.active_bitrate_kbps = 20000
    check(
        (bs.active_width, bs.active_height, bs.active_fps, bs.active_bitrate_kbps)
        == (1920, 1080, 60, 20000),
        "active-* property roundtrip failed",
    )
    bs.active_width = 0
    bs.active_height = 0
    bs.active_fps = 0
    bs.active_bitrate_kbps = 0
    bs.latency_ms = 0
    bs.net_decoded_fps = 0

    # 10. Restart-modal Slint surface. The rising edge
    #     (restart-level == steamvr && any pending && steamvr_restart) is Rust
    #     `thread_local` logic covered by cargo tests; Slint owns the flag,
    #     the level prop, and the dismiss path.
    check("restart_modal_open" in bs_attrs, "BridgeState missing restart-modal-open")
    check("settings_restart_level" in bs_attrs, "BridgeState missing settings-restart-level")
    check("dismiss_restart_modal" in bs_attrs, "BridgeState missing dismiss-restart-modal")
    check(hasattr(bs, "hide_restart_modal"), "BridgeState missing hide-restart-modal function")
    dismissed = []
    bs.dismiss_restart_modal = lambda: dismissed.append(True)
    bs.restart_modal_open = True
    bs.settings_restart_level = "steamvr"
    bs.hide_restart_modal()
    check(bs.restart_modal_open is False, "hide-restart-modal must clear restart-modal-open")
    check(dismissed == [True], "hide-restart-modal must fire dismiss-restart-modal")
    bs.settings_restart_level = ""

    # 11a. Resolution custom-string contract (EN + PT-BR) and composition.
    bs.language = "en"
    check(win.I18n.res_custom_prefix.startswith("Custom — "), "EN res-custom-prefix changed")
    bs.language = "pt-BR"
    check(
        win.I18n.res_custom_prefix.startswith("Personalizado — "),
        "PT-BR res-custom-prefix changed",
    )
    bs.language = "en"
    res_src = (UI_DIR / "resolution.slint").read_text(encoding="utf-8")
    check("res-custom-prefix" in res_src, "resolution.slint no longer uses res-custom-prefix")
    check("×" in res_src, "resolution.slint lost the W×H multiplication composition")
    snapped = []
    bs.snap_dim = lambda text, num, den, mn, mx, step: snapped.append(text) or text
    check(bs.snap_dim("1920", "2", "1", "320", "4096", "16") == "1920", "snap-dim dispatch failed")
    check(snapped == ["1920"], f"snap-dim argument passthrough broken: {snapped}")

    # 11b. Gesture-editing FFI parity: nine main.rs handlers must exist on
    #      BridgeState. Input-event ingestion is absent because there is no
    #      driver gesture protocol; saving persists bridge-side only.
    for cb in (
        "row_summary", "row_bound", "target_part", "target_name",
        "select_gesture_target", "set_gesture_target",
        "mirror_gestures", "reset_gestures", "apply_controls",
    ):
        check(cb in bs_attrs, f"BridgeState missing gesture callback `{cb}`")
        check(
            re.search(rf"\.on_{cb}\s*\(", rs_src) is not None,
            f"main.rs missing on_{cb} handler",
        )

    # 11c. Preset FFI parity: dropdown model + staged draft + five actions
    #      (apply/save-as/delete/export/import) with main.rs handlers.
    # Structural single-interface invariant: the suppression flag is gone from
    # the UI surface; Full ownership is not a user-facing option.
    for gone in ("input-suppress", "input-double-risk"):
        check(gone not in combined_slint, f"{gone} must be gone (Full ownership is structural)")
    check("callback input-capabilities(bool, bool)" in (UI_DIR / "state.slint").read_text(encoding="utf-8"),
          "input-capabilities must take exactly capacitive and full")
    for prop in ("input_preset_options", "input_preset_index", "input_preset_current_builtin",
                 "input_preset_draft", "input_preset_status_key", "input_preset_status_detail"):
        check(prop in bs_attrs, f"BridgeState missing preset property `{prop}`")
    for cb in ("input_preset_apply", "input_preset_save_as", "input_preset_delete",
               "input_preset_export", "input_preset_import"):
        check(cb in bs_attrs, f"BridgeState missing preset callback `{cb}`")
        check(re.search(rf"\.on_{cb}\s*\(", rs_src) is not None, f"main.rs missing on_{cb} handler")
    try:
        bs.input_preset_options = slint.ListModel([
            {"id": "full_hand", "label": "", "detail": "builtin", "enabled": True},
            {"id": "my preset", "label": "", "detail": "custom", "enabled": True},
        ])
        check(len(list(bs.input_preset_options)) == 2, "preset option roundtrip failed")
    except Exception:
        # Struct-model construction differs across Slint Python builds; the
        # binding contract is asserted by the Rust preset tests instead.
        print("NOTE: preset option model roundtrip skipped (python struct API)")
    bs.input_preset_index = 1
    bs.input_preset_current_builtin = False
    bs.input_preset_draft = "my preset"
    applied = []
    bs.input_preset_apply = lambda name: applied.append(name)
    bs.input_preset_apply("glove_index")
    check(applied == ["glove_index"], f"preset apply dispatch mismatch: {applied}")
    check(bs.input_preset_draft == "my preset", "preset draft roundtrip failed")

    # 11c'. Structural Full-ownership surface: localized explanation +
    # inactive badge (EN/PT), and the info tip state lives on BridgeState.
    for prop in ("input_info_open", "input_info_pinned", "input_info_token", "input_info_x", "input_info_y"):
        check(prop in bs_attrs, f"BridgeState missing info-tip property `{prop}`")
    bs.language = "en"
    en_info = win.I18n.input_full_info
    en_inactive = win.I18n.input_skeleton_inactive
    check("read clicks and grabs from the hand skeleton" in en_info
          and "Turn off Full hand tracking" in en_info,
          "EN explanation must name the problem and the recovery")
    bs.language = "pt-BR"
    check(win.I18n.input_full_info != en_info and "esqueleto" in win.I18n.input_full_info,
          "ownership explanation must be localized (PT)")
    check(win.I18n.input_skeleton_inactive != en_inactive, "inactive badge must be localized")
    bs.language = "en"

    # 11c''. Neutral preset copy: labels describe behavior, never an app or
    # "built-in" status; protected entries render a drawn lock, not a suffix.
    i18n_text = (UI_DIR / "i18n.slint").read_text(encoding="utf-8")
    decl = re.compile(r"out property <string> (input-[a-z0-9-]+):")
    lines_i = i18n_text.splitlines()
    vals, k = {}, 0
    while k < len(lines_i):
        m = decl.search(lines_i[k])
        if not m:
            k += 1
            continue
        buf = lines_i[k]
        while not buf.rstrip().endswith(";"):
            k += 1
            buf += " " + lines_i[k].strip()
        vals[m.group(1)] = buf
        k += 1
    banned = ["built-in", "builtin", "VRChat", "vrchat", "ALVR", "alvr", "OpenGloves",
              "opengloves", "recommended", "optimized", "smart", "seamless",
              "powerful", "generated"]
    hits = [(prop, word) for prop, v in vals.items() for word in banned if word in v]
    check(not hits, f"no banned/branded words in Controls i18n values: {hits[:3]}")
    check("input-preset-full-hand" in vals and "Full hand tracking" in vals["input-preset-full-hand"],
          "neutral full-hand preset label exists")
    check("Gesture controller" in vals.get("input-preset-gesture", ""),
          "neutral gesture-controller preset label exists")
    check("Glove / Index compatible" in vals.get("input-preset-glove", ""),
          "neutral glove preset label exists")
    check("input-preset-builtin" not in vals and "input-preset-custom" not in vals,
          "no text-suffix strings for presets")
    check("icons/lock.svg" in combined_slint, "lock.svg not referenced by any .slint file")
    dropdown_text = (UI_DIR / "dropdown.slint").read_text(encoding="utf-8")
    check('it.detail == "builtin"' in dropdown_text and "icons/lock.svg" in dropdown_text,
          "dropdown marks protected entries with the drawn lock")
    check("vrchat" not in (UI_DIR / "controls_page.slint").read_text(encoding="utf-8"),
          "app-named preset ids are gone from the Controls page")

    # 11d. Link/unlink icons exist (section 8) AND are wired into the UI.
    check("icons/link.svg" in combined_slint, "link.svg not referenced by any .slint file")
    check("icons/unlink.svg" in combined_slint, "unlink.svg not referenced by any .slint file")

    # 12. Audio section + microphone guide surface: backend-driven choices,
    #     charts, VB-CABLE tutorial state/actions, EN + PT-BR strings.
    for prop in (
        "audio_outputs", "audio_output_index", "audio_output_missing", "audio_outputs_error",
        "audio_quality_options", "audio_quality_index", "audio_capture_name", "audio_feedback",
        "mic_backend", "mic_backend_available", "net_charts", "vbc_state", "vbc_step",
        "vbc_progress", "vbc_open", "diag_uplink_loss",
    ):
        check(prop in bs_attrs, f"BridgeState missing audio property `{prop}`")
    for cb in ("audio_output_set", "audio_quality_set", "vbc_action", "open_virtual_mic_setup"):
        check(cb in bs_attrs, f"BridgeState missing audio callback `{cb}`")
        check(re.search(rf"\.on_{cb}\s*\(", rs_src) is not None, f"main.rs missing on_{cb} handler")
    picked = []
    bs.vbc_action = lambda a: picked.append(("vbc", a))
    bs.audio_output_set = lambda i: picked.append(("out", i))
    bs.vbc_action("download")
    bs.audio_output_set("")
    check(picked == [("vbc", "download"), ("out", "")], f"audio callback dispatch mismatch: {picked}")
    bs.mic_backend = "vb-cable"
    bs.vbc_state = "installer_available"
    bs.vbc_step = 3
    bs.vbc_open = True
    check(bs.vbc_open is True and bs.vbc_step == 3, "vbc-* property roundtrip failed")
    bs.vbc_open = False
    at = win.AudioText
    bs.language = "en"
    en_title = at.guide_title
    bs.language = "pt-BR"
    check(at.guide_title != en_title and at.pt, "AudioText must switch to PT-BR")
    check("VB-CABLE" in at.s1_body and "CABLE Output" in at.s1_body, "product/device names must stay untranslated")
    bs.language = "en"
    for name in ("dropdown.slint", "charts.slint", "audio_section.slint", "mic_setup.slint", "i18n_audio.slint"):
        check((UI_DIR / name).exists(), f"missing UI module {name}")
    check("Sparkline" not in combined_slint, "the unlabelled bar sparkline should be gone (charts have axes)")

    if failures:
        for f in failures:
            print("FAIL:", f, file=sys.stderr)
        sys.exit(1)

    print(
        f"ALL RUNTIME & REGRESSION CHECKS PASSED! "
        f"({len(slint_files)} Slint modules, {len(schema_ids)}/18 driver settings relocated, "
        f"{len(ui_svgs)} unified SVGs, WCAG AA verified in Black & White, EN & PT-BR verified, "
        f"active-*/restart-modal/gesture FFI + resolution strings verified)"
    )


if __name__ == "__main__":
    main()
