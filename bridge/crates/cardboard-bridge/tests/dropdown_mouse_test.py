#!/usr/bin/env python3
"""Real Slint popup mouse clicks under Xvfb (not pick-next / callback mocks).

The temporary component imports the production Dropdown. Backend behavior is
scripted here; real persistence/supervisor behavior is tested by Rust suites.
Run: xvfb-run -a python tests/dropdown_mouse_test.py. Requires xdotool.
"""
import argparse
import os
import resource
import sys
import pathlib
import subprocess
import tempfile
from datetime import timedelta
import slint
from slint import slint as native

parser = argparse.ArgumentParser()
parser.add_argument("--baseline-ref", help="replay original popup implementation from this git ref; require reproduction")
args = parser.parse_args()
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
if args.baseline_ref and not os.environ.get("CBPP_BASELINE_CHILD"):
    # The interpreter diagnoses the same deleted-popup lifetime as an abort
    # (Slint #6426). Compiled Rust observed default payloads/snap-back instead.
    # Run only the PRE-FIX reproduction in a child; never accept a fixed crash.
    env = dict(os.environ, CBPP_BASELINE_CHILD="1")
    result = subprocess.run([sys.executable, __file__, *sys.argv[1:]], env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    print(result.stdout, flush=True)
    if result.returncode == -6 and "accessing deleted parent (issue #6426)" in result.stdout:
        print("BASELINE_REPRODUCED: real mouse click accesses deleted popup parent (Slint #6426)", flush=True)
        sys.exit(0)
    sys.exit(result.returncode)
UI = pathlib.Path(__file__).resolve().parents[1] / "ui"
TITLE = "Cardboard dropdown mouse regression"
# Exercise payloads used by every finite-choice category, including empty ID
# (system default device), numeric gesture IDs, and punctuation in profile IDs.
CASES = [
    ("controller analog source", ["-1", "9", "10"]),
    ("trigger condition", ["-1", "0", "7"]),
    ("controller profile", ["full_hand", "glove_index", "my profile – custom"]),
    ("general audio bitrate", ["low", "high", "medium"]),
    ("general audio device", ["device-a", "", "device-b"]),
    ("joystick clutch", ["0", "6", "8"]),
]
SOURCE = '''
import { Dropdown } from "dropdown.slint";
import { ChoiceItem, SettingsRowModel, BridgeState } from "state.slint";
import { SchemaSettingRow } from "widgets.slint";
import { ResolutionControl } from "resolution.slint";
export { BridgeState }
export component MouseTest inherits Window {
    title: "Cardboard dropdown mouse regression";
    width: 500px; height: 300px;
    in-out property <[SettingsRowModel]> rows;
    in-out property <SettingsRowModel> bitrate;
    ResolutionControl { x:10px; y:80px; width:450px;
        rows:root.rows; id-w:"stream.width"; id-h:"stream.height";
        presets:[{label:"640×480",w:640,h:480},{label:"1280×720",w:1280,h:720}];
    }
    SchemaSettingRow {x:10px;y:210px;width:220px;height:60px;setting:root.bitrate;}
    in-out property <[ChoiceItem]> items;
    in-out property <int> index: 0;
    callback picked(ChoiceItem);
    Dropdown {x:10px; y:10px; width:300px;
        items:root.items; current-index:root.index;
        picked(it)=>{root.picked(it);}
    }
}
'''


def xdo(*args):
    return subprocess.check_output(["xdotool", *map(str, args)], text=True).strip()


with tempfile.TemporaryDirectory() as tmp:
    # Absolute imports let this harness stay outside the source tree.
    path = pathlib.Path(tmp) / "mouse.slint"
    dropdown = UI / "dropdown.slint"
    if args.baseline_ref:
        old = subprocess.check_output(["git", "show", f"{args.baseline_ref}:bridge/crates/cardboard-bridge/ui/dropdown.slint"], text=True)
        for filename in ["tokens.slint", "state.slint"]:
            old = old.replace(f'"{filename}"', f'"{UI / filename}"')
        old = old.replace('@image-url("icons/', f'@image-url("{UI}/icons/')
        dropdown = pathlib.Path(tmp) / "baseline-dropdown.slint"
        dropdown.write_text(old)
    path.write_text(SOURCE.replace('"dropdown.slint"', f'"{dropdown}"')
                    .replace('"state.slint"', f'"{UI / "state.slint"}"')
                    .replace('"widgets.slint"', f'"{UI / "widgets.slint"}"')
                    .replace('"resolution.slint"', f'"{UI / "resolution.slint"}"'))
    mod = slint.load_file(str(path))
    win = mod.MouseTest()
    failures = []
    count = [0]
    reproduced = [0]
    picks = []
    state = {"ids": [], "expect": None}

    def picked(it):
        ident = it["id"] if isinstance(it, dict) else it.id
        picks.append(ident)
        # Synchronous backend push can rebuild popup models. It must get the
        # snapshotted ID, never a default struct from the closed repeater.
        # The pre-fix popup can emit a default/empty ID. Record it, but never
        # throw across the Python/Slint callback boundary (PyO3 aborts there).
        if ident not in state["ids"]:
            return
        win.index = state["ids"].index(ident)
        win.items = slint.ListModel([dict(id=v, label=v or "System default", detail="", enabled=True)
                                    for v in state["ids"]])

    def row(ident, value):
        return dict(id=ident, label="Bitrate" if "bitrate" in ident else ident,
                    label_pt_br="", description="", description_pt_br="", kind="int",
                    value=value, effective=value, pending=False, editable=True,
                    read_only=False, apply_mode="hot", restart_note="", depends_note="",
                    min="0", max="100000", step="1", options_note="", options=slint.ListModel([]),
                    min_value=0., max_value=100000., step_value=1.)

    rows = [row("stream.width", "640"), row("stream.height", "480")]
    row_model = slint.ListModel(rows)
    win.rows = row_model
    bitrate = row("stream.bitrate_kbps", "20000")
    win.bitrate = bitrate
    edits = []
    extras = []

    def settings_edit(ident, value):
        edits.append((ident, value))
        for i, r in enumerate(rows):
            if r["id"] == ident:
                rows[i] = dict(r, value=value, effective=value)
                row_model.set_row_data(i, rows[i])

    win.BridgeState.settings_edit = settings_edit
    win.picked = picked
    win.show()

    def later(fn):
        def guarded():
            try:
                fn()
            except Exception as exc:
                failures.append(str(exc))
                native.quit_event_loop()
        native.Timer.single_shot(timedelta(milliseconds=150), guarded)

    def click(x, y):
        window = xdo("search", "--onlyvisible", "--name", "^" + TITLE + "$").splitlines()[-1]
        fields = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", window).splitlines())
        xdo("mousemove", int(fields["X"]) + x, int(fields["Y"]) + y, "click", 1)

    def start():
        if count[0] == len(CASES):
            if args.baseline_ref:
                native.quit_event_loop()
            else:
                later(resolution_open)
            return
        name, ids = CASES[count[0]]
        state["ids"] = ids
        win.items = slint.ListModel([dict(id=v, label=v or "System default", detail="", enabled=True) for v in ids])
        win.index = 0
        picks.clear()
        later(open_popup)

    def open_popup():
        click(30, 25)
        later(select_second)

    def select_second():
        # y = control y + height + popup gap + padding + row1 + half row.
        click(30, 10 + 30 + 2 + 4 + 30 + 14)
        later(verify)

    def verify():
        name, ids = CASES[count[0]]
        if args.baseline_ref:
            if picks != [ids[1]] or win.index != 1:
                reproduced[0] += 1
                print(f"BASELINE_REPRODUCED {name}: payload={picks!r} index={win.index}", flush=True)
            count[0] += 1
            later(start)
            return
        assert picks == [ids[1]], f"{name}: mouse payload {picks!r}, expected {ids[1]!r}"
        assert win.index == 1, f"{name}: selection reverted after backend model refresh"
        print(f"PASS mouse popup: {name}", flush=True)
        count[0] += 1
        later(start)

    def resolution_open():
        edits.clear()
        click(40, 95)
        later(resolution_pick)

    def resolution_pick():
        click(40, 157)
        later(resolution_verify)

    def resolution_verify():
        assert edits == [("stream.width", "1280"), ("stream.height", "720")], f"resolution popup: {edits!r}"
        assert rows[0]["value"] == "1280" and rows[1]["value"] == "720"
        extras.append("resolution popup + synchronous backend refresh")
        edits.clear()
        # Xvfb has no window manager to restore keyboard focus after a native
        # popup closes. Pointer delivery succeeding does not imply key focus.
        window = xdo("search", "--onlyvisible", "--name", "^" + TITLE + "$").splitlines()[-1]
        xdo("windowfocus", "--sync", window)
        click(130, 240)
        later(numeric_type)

    def numeric_type():
        xdo("key", "ctrl+a")
        xdo("type", "--clearmodifiers", "25000")
        later(numeric_refresh)

    def numeric_refresh():
        # The same setting row updates because runtime state changed while a
        # user is typing. Its requested value did not: keep the local draft.
        win.bitrate = dict(bitrate, effective="19000")
        later(numeric_commit)

    def numeric_commit():
        click(210, 240)
        later(numeric_verify)

    def numeric_verify():
        assert edits == [("stream.bitrate_kbps", "25000")], f"bitrate draft lost after refresh: {edits!r}"
        extras.append("numeric bitrate draft survives row refresh")
        for name in extras:
            print(f"PASS mouse/keyboard: {name}", flush=True)
        native.quit_event_loop()

    later(start)
    # Avoid leaving a CI worker hung if event delivery regresses.
    def timeout():
        failures.append("mouse regression timed out")
        native.quit_event_loop()
    native.Timer.single_shot(timedelta(seconds=20), timeout)
    native.run_event_loop()
    win.hide()
    if failures:
        raise AssertionError("; ".join(failures))
    assert count[0] == len(CASES)
    if args.baseline_ref:
        assert reproduced[0] > 0, "original mouse bug was not reproduced"
        print(f"BASELINE: reproduced {reproduced[0]}/{count[0]} popup failures")
    else:
        assert len(extras) == 2
        print(f"PASS: {count[0]} dropdown categories + {len(extras)} production resolution/numeric scenarios")
