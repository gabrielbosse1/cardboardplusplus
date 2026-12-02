# scenario_general.py: General page under the UI harness.
# Mirrors main.rs on_set_theme / on_set_language in Python (no Rust in this
# process): normalize + set the driving props so theme/language switches
# render live. Also seeds settings-rows (like settings_service does in the
# real app) so schema-backed rows render and preset staging is observable.
#
# Experimental local UI tooling, not used by CI. Loaded by
# scripts/mcp_harness.py --setup=<this file>, which exec's it with `win`/`mod`
# in scope; it cannot run on its own. Inputs: none. Side effects: only on the
# harness window state. OS/working directory: as mcp_harness.py. Idempotent: yes.

bs = win.BridgeState


def _row(**kw):
    base = dict(
        id="", label="", label_pt_br="", description="", description_pt_br="",
        kind="int", value="", effective="", pending=False, editable=True,
        read_only=False, apply_mode="hot", restart_note="", depends_note="",
        min="0", max="4096", step="16", options_note="",
        options=slint.ListModel([]),
    )
    base.update(kw)
    base["min_value"] = float(base["min"])
    base["max_value"] = float(base["max"])
    base["step_value"] = float(base["step"])
    return mod.SettingsRowModel(**base)


# Balanced-preset defaults with effective == value (clean state); the preset
# stub stages different values so pending tags light up.
bs.settings_rows = slint.ListModel([
    _row(id="stream.enabled", label="Enable streaming", kind="bool", value="on",
         effective="on", apply_mode="hot"),
    _row(id="stream.width", label="Stream width", value="1920", effective="1920",
         apply_mode="stream_restart", min="320", max="4096", step="16",
         description="Encoded side-by-side frame width; per-eye image is half."),
    _row(id="stream.height", label="Stream height", value="1072", effective="1072",
         apply_mode="stream_restart", min="160", max="4096", step="16",
         description="Encoded side-by-side frame height."),
    _row(id="stream.fps", label="Target frame rate", value="60", effective="60",
         apply_mode="hot", min="1", max="120", step="1",
         description="Encoder target frame rate."),
    _row(id="stream.bitrate_kbps", label="Bitrate", value="16000", effective="16000",
         apply_mode="stream_restart", min="500", max="100000", step="500",
         description="Video bitrate."),
    _row(id="stream.adaptive_bitrate", label="Adaptive bitrate", kind="bool",
         value="off", effective="off", apply_mode="hot",
         description="Lower bitrate automatically on poor Wi-Fi.",
         depends_note="Requires streaming enabled."),
    _row(id="render.width_per_eye", label="Render width (per eye)", value="960",
         effective="960", apply_mode="steamvr_restart",
         min="320", max="4096", step="16",
         description="Stereo render width per eye; requires SteamVR restart."),
    _row(id="render.height_per_eye", label="Render height (per eye)", value="1080",
         effective="1080", apply_mode="steamvr_restart",
         min="240", max="4096", step="2",
         description="Stereo render height per eye; requires SteamVR restart."),
    _row(id="headset.ipd_meters", label="Interpupillary distance (IPD)", kind="float",
         value="0.064", effective="0.064", min="0.050", max="0.080", step="0.001",
         description="In meters (e.g. 0.063 = 63 mm)."),
])
bs.settings_status = "ready"


def _set_theme(theme):
    t = str(theme).strip().lower()
    bs.theme_name = "white" if t in ("white", "light") else "black"


def _set_language(lang):
    low = str(lang).strip().lower().replace("_", "-")
    bs.language = "pt-BR" if low.startswith("pt") else "en"


bs.set_theme = _set_theme
bs.set_language = _set_language


# Mirror main.rs on_settings_preset: stage the preset bundle's stream rows
# (values from DriverSettings.cpp PresetBundle) with pending = value != effective.
_PRESETS = {
    "potato": {"stream.width": "1280", "stream.height": "720",
               "stream.fps": "60", "stream.bitrate_kbps": "8000"},
    "balanced": {"stream.width": "1920", "stream.height": "1072",
                 "stream.fps": "60", "stream.bitrate_kbps": "16000"},
    "quality": {"stream.width": "2560", "stream.height": "1440",
                "stream.fps": "60", "stream.bitrate_kbps": "30000"},
}


def _settings_preset(name):
    bundle = _PRESETS.get(str(name))
    print(f"settings_preset called: {name!r} bundle={bool(bundle)}", flush=True)
    if not bundle:
        return
    rows = bs.settings_rows
    staged = 0
    for i in range(len(rows)):
        r = rows[i]
        if r.id in bundle:
            r.value = bundle[r.id]
            r.pending = r.value != r.effective
            rows[i] = r
            staged += 1
    print(f"settings_preset staged {staged} rows", flush=True)


bs.settings_preset = _settings_preset
print("scenario_general: stubs registered", flush=True)
