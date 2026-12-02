# scenario_pending_rows.py: pending settings rows in every restart flavor.
#
# Experimental local UI tooling, not used by CI. Loaded by
# scripts/mcp_harness.py --setup=<this file>, which exec's it with `win`/`mod`
# in scope; it cannot run on its own. Inputs: none. Side effects: only on the
# harness window state. OS/working directory: as mcp_harness.py. Idempotent: yes.


def row(**kw):
    base = dict(
        id="", label="", label_pt_br="", description="", description_pt_br="",
        kind="int", value="", effective="", pending=False, editable=True,
        read_only=False, apply_mode="hot", restart_note="", depends_note="",
        min="0", max="4096", step="16", options_note="",
        options=slint.ListModel([]),
    )
    base.update(kw)
    # Numeric driver bounds: the Slint model carries both the string
    # forms (display) and floats (snap/clamp): derive the floats from the
    # final string fields.
    base["min_value"] = float(base["min"])
    base["max_value"] = float(base["max"])
    base["step_value"] = float(base["step"])
    return mod.SettingsRowModel(**base)


bs = win.BridgeState
bs.settings_status = "ready"
bs.settings_rows = slint.ListModel([
    row(id="stream.enabled", label="Enable streaming", kind="bool", value="on",
        effective="on", apply_mode="hot"),
    row(id="stream.width", label="Stream width", value="2560", effective="1920",
        pending=True, apply_mode="stream_restart",
        description="Encoded side-by-side frame width; per-eye image is half."),
    row(id="stream.height", label="Stream height", value="1440", effective="1072",
        pending=True, apply_mode="stream_restart",
        description="Encoded side-by-side frame height."),
    row(id="stream.fps", label="Target frame rate", value="90", effective="60",
        pending=True, apply_mode="hot", description="Encoder target frame rate."),
    row(id="stream.bitrate_kbps", label="Bitrate", value="30000", effective="20000",
        pending=False, apply_mode="stream_restart", description="Video bitrate."),
    row(id="stream.adaptive_bitrate", label="Adaptive bitrate", kind="bool",
        value="on", effective="off", pending=True, apply_mode="hot",
        description="Lower bitrate automatically on poor Wi-Fi.",
        depends_note="Requires streaming enabled."),
    row(id="decoder.cap_width", label="Decoder cap width", kind="int",
        value="1920", effective="1920", read_only=True, editable=False,
        max="7680", step="1",
        description="Maximum decode width reported by the phone."),
    row(id="decoder.cap_height", label="Decoder cap height", kind="int",
        value="1080", effective="1080", read_only=True, editable=False,
        max="7680", step="1", description="Maximum decode height."),
    row(id="render.width_per_eye", label="Render width (per eye)", value="1280",
        effective="960", pending=True, apply_mode="steamvr_restart",
        min="320", max="4096", step="16",
        description="Stereo render width per eye; requires SteamVR restart."),
    row(id="render.height_per_eye", label="Render height (per eye)", value="1440",
        effective="1080", pending=True, apply_mode="steamvr_restart",
        min="240", max="4096", step="2",
        description="Stereo render height per eye; requires SteamVR restart."),
    row(id="headset.ipd_meters", label="Interpupillary distance (IPD)", kind="float",
        value="0.064", effective="0.064", min="0.050", max="0.080", step="0.001",
        description="In meters (e.g. 0.063 = 63 mm)."),
])
# Dashboard runtime values differ from the configured ones above.
bs.active_width = 1920
bs.active_height = 1072
bs.active_fps = 60
bs.active_bitrate_kbps = 20000
bs.driver_connected = True
bs.phone_connected = True
bs.phone_ip = "192.168.1.20"
bs.encoder_active = True
bs.encoder_name = "h264_nvenc"
