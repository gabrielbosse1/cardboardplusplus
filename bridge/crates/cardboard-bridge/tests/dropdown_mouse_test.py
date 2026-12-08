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
parser.add_argument("--baseline-popup", choices=["dropdown", "resolution"], default="dropdown")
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
import { ResolutionControl, ResolutionPresetModel } from "resolution.slint";
export { BridgeState }
export component MouseTest inherits Window {
    title: "Cardboard dropdown mouse regression";
    width: 500px; height: 300px;
    in-out property <[SettingsRowModel]> rows;
    in-out property <SettingsRowModel> bitrate;
    in-out property <[ResolutionPresetModel]> resolution-presets;
    ResolutionControl { x:10px; y:80px; width:450px;
        rows:root.rows; id-w:"stream.width"; id-h:"stream.height";
        presets:root.resolution-presets;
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
    resolution = UI / "resolution.slint"
    if args.baseline_ref:
        filename = "dropdown.slint" if args.baseline_popup == "dropdown" else "resolution.slint"
        old = subprocess.check_output(["git", "show", f"{args.baseline_ref}:bridge/crates/cardboard-bridge/ui/{filename}"], text=True)
        for dependency in ["tokens.slint", "state.slint", "widgets.slint", "i18n.slint"]:
            old = old.replace(f'"{dependency}"', f'"{UI / dependency}"')
        old = old.replace('@image-url("icons/', f'@image-url("{UI}/icons/')
        baseline = pathlib.Path(tmp) / ("baseline-" + filename)
        baseline.write_text(old)
        if args.baseline_popup == "dropdown":
            dropdown = baseline
        else:
            resolution = baseline
    path.write_text(SOURCE.replace('"dropdown.slint"', f'"{dropdown}"')
                    .replace('"state.slint"', f'"{UI / "state.slint"}"')
                    .replace('"widgets.slint"', f'"{UI / "widgets.slint"}"')
                    .replace('"resolution.slint"', f'"{resolution}"'))
    mod = slint.load_file(str(path))
    win = mod.MouseTest()
    failures = []
    count = [0]
    action = [0]
    resolution_cycle = [0]
    numeric_cycle = [0]
    reproduced = [0]
    # Models assigned to a property are not owned by the component in a way
    # Python can rely on: if the bound ListModel is collected, the repeater
    # loses its rows and every item click becomes a no-op ("Model
    # implementation is lacking self object" in row_count). Hold every model
    # that was ever assigned.
    models = []
    def keep(model):
        models.append(model)
        return model

    picks, after_refresh_picks = [], []
    retries = [0]
    delivered = [0]
    state = {"ids": [], "order": [], "generation": 0}
    # All IDs, including empty/default and punctuation, repeated selection,
    # repeated outside-click dismissal, and reopening after dismissal.
    ACTIONS = [1, 2, 0, 1, 1, None, None, 2]

    def choice(ident):
        return dict(id=ident, label=(ident or "System default") + str(state["generation"]),
                    detail="generation-" + str(state["generation"]), enabled=True)

    def snapshot(it):
        return tuple(it[k] if isinstance(it, dict) else getattr(it, k)
                     for k in ("id", "label", "detail", "enabled"))

    def replace_choices(selected):
        # A new model, different order, and different labels/details: assertions
        # must follow the chosen ID, not the old index or a live model reference.
        state["order"] = state["order"][1:] + state["order"][:1]
        state["generation"] += 1
        win.items = keep(slint.ListModel([choice(v) for v in state["order"]]))
        win.index = state["order"].index(selected)

    def picked(it):
        delivered[0] += 1
        before = snapshot(it)
        picks.append(before)
        if before[0] not in state["ids"]:
            return  # Record bad baseline payload; never raise through PyO3.
        replace_choices(before[0])
        after_refresh_picks.append(snapshot(it))

    def row(ident, value):
        return dict(id=ident, label="Bitrate" if "bitrate" in ident else ident,
                    label_pt_br="", description="", description_pt_br="", kind="int",
                    value=value, effective=value, pending=False, editable=True,
                    read_only=False, apply_mode="hot", restart_note="", depends_note="",
                    min="0", max="100000", step="1", options_note="", options=slint.ListModel([]),
                    min_value=0., max_value=100000., step_value=1.)

    rows = [row("stream.width", "640"), row("stream.height", "480")]
    row_model = keep(slint.ListModel(rows))
    win.rows = row_model
    PRESETS = [dict(label="640×480", w=640, h=480), dict(label="1280×720", w=1280, h=720)]
    win.resolution_presets = keep(slint.ListModel(PRESETS))
    bitrate = row("stream.bitrate_kbps", "20000")
    win.bitrate = bitrate
    edits = []
    extras = []

    def settings_edit(ident, value):
        edits.append((ident, value))
        if ident == "stream.bitrate_kbps":
            bitrate.update(value=value, effective=value)
            win.bitrate = dict(bitrate)
        for i, r in enumerate(rows):
            if r["id"] == ident:
                rows[i] = dict(r, value=value, effective=value)
                # Replace AND reorder the whole model during the width callback.
                # The height callback must not depend on destroyed inner rows.
                win.rows = keep(slint.ListModel(list(reversed(rows))))
                win.resolution_presets = keep(slint.ListModel([dict(p) for p in PRESETS]))

    win.BridgeState.settings_edit = settings_edit
    win.picked = picked
    win.show()

    def later(fn, delay_ms=80):
        print(f"TRACE enter {fn.__name__}", flush=True)

        def guarded():
            try:
                fn()
            except Exception as exc:
                print(f"TRACE failed in {fn.__name__}: {exc}", flush=True)
                failures.append(str(exc))
                native.quit_event_loop()
        native.Timer.single_shot(timedelta(milliseconds=delay_ms), guarded)

    origin = {}

    def click(x, y):
        # One xdotool spawn per click instead of three: the window does not
        # move or change during the run, and the retry path clicks often
        # enough that the spawns add up against the watchdog.
        if "xy" not in origin:
            window = xdo("search", "--onlyvisible", "--name", "^" + TITLE + "$").splitlines()[-1]
            fields = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", window).splitlines())
            origin["xy"] = (int(fields["X"]), int(fields["Y"]))
        ox, oy = origin["xy"]
        xdo("mousemove", ox + x, oy + y, "click", 1)

    def start():
        if count[0] == len(CASES):
            if args.baseline_ref:
                native.quit_event_loop()
            else:
                later(resolution_open)
            return
        _, ids = CASES[count[0]]
        state.update(ids=ids, order=list(ids), generation=0)
        win.items = keep(slint.ListModel([choice(v) for v in ids]))
        win.index = 0
        action[0] = 0
        delivered[0] = 0  # per category: a fresh popup has no mapped window yet
        # The first popup of a category has no mapped window yet and takes
        # longer to appear than a reused one, so a repeatable click on the
        # item is the only way through: see the retry in verify().
        later(open_popup)

    def open_popup():
        picks.clear()
        after_refresh_picks.clear()
        target = ACTIONS[action[0]]
        state["selected"] = state["order"][win.index]
        state["target"] = state["ids"][target] if target is not None else None
        item = choice(state["target"]) if target is not None else None
        state["expected"] = snapshot(item) if item is not None and state["target"] != state["selected"] else None
        click(30, 25)
        later(select_item)

    def same_item_click():
        index = state["order"].index(state["target"])
        click(30, 10 + 30 + 2 + 4 + 30 * index + 14)

    def select_item():
        if ACTIONS[action[0]] is None:
            click(480, 285)  # outside all controls: dismiss without committing
        else:
            same_item_click()
        later(verify)

    def verify():
        name, _ = CASES[count[0]]
        expected = [state["expected"]] if state["expected"] is not None else []
        if expected and not picks and delivered[0] == 0 and retries[0] < 6:
            # A pick was due and nothing arrived, and no pick has arrived since
            # this category started: the popup window for this item count has
            # not been mapped yet and the click fell through. Re-enter through
            # select_item, which schedules the next verify and clicks the same
            # item (the header toggles the popup, so clicking it would close a
            # popup that is still opening). Each attempt waits longer than the
            # last: six attempts 80 ms apart all land before the window exists.
            #
            # This is scoped to "never mapped": two conditions that must not
            # be retried stay failures. Choosing the item that is already
            # current legitimately emits nothing, which is why the expected
            # list has to be non-empty, and a popup that delivered a pick and
            # then lost a later click is a real regression.
            retries[0] += 1
            later(select_item, 120 * retries[0])
            return
        retries[0] = 0
        selected = state["selected"] if ACTIONS[action[0]] is None else state["target"]
        actual = state["order"][win.index]
        if args.baseline_ref:
            if picks != expected or actual != selected:
                reproduced[0] += 1
                print(f"BASELINE_REPRODUCED {name}: payload={picks!r} selected={actual!r}", flush=True)
                native.quit_event_loop()
                return
        else:
            assert picks == expected, f"{name} cycle {action[0]}: {picks!r} != {expected!r}"
            assert after_refresh_picks == expected, f"{name}: callback argument changed during model replacement"
            assert actual == selected, f"{name}: selected ID reverted after synchronous refresh"
        # A second, unrelated backend refresh must keep the selected ID as well.
        replace_choices(selected)
        later(verify_refresh)

    def verify_refresh():
        name, _ = CASES[count[0]]
        selected = state["selected"] if ACTIONS[action[0]] is None else state["target"]
        assert state["order"][win.index] == selected, f"{name}: delayed refresh changed ID"
        action[0] += 1
        if action[0] < len(ACTIONS):
            later(open_popup)
        else:
            print(f"PASS mouse popup: {name}: {len(ACTIONS)} select/dismiss/reopen cycles; exact ID + full payload + refresh", flush=True)
            count[0] += 1
            later(start)

    def resolution_open():
        edits.clear()
        click(40, 95)
        later(resolution_pick)

    def resolution_pick():
        index = 1 if resolution_cycle[0] % 2 == 0 else 0
        click(40, 127 + 30 * index)
        later(resolution_verify)

    def resolution_verify():
        selected = PRESETS[1 if resolution_cycle[0] % 2 == 0 else 0]
        expected = [("stream.width", str(selected["w"])), ("stream.height", str(selected["h"]))]
        if args.baseline_ref:
            if edits != expected:
                reproduced[0] += 1
                print(f"BASELINE_REPRODUCED resolution: {edits!r} != {expected!r}", flush=True)
            native.quit_event_loop()
            return
        assert edits == expected, f"resolution cycle {resolution_cycle[0]}: {edits!r} != {expected!r}"
        assert [r["value"] for r in rows] == [str(selected["w"]), str(selected["h"])]
        resolution_cycle[0] += 1
        if resolution_cycle[0] < 4:
            later(resolution_open)
            return
        extras.append("4 resolution reopen/commit cycles + synchronous whole-model replacement")
        later(numeric_open)

    def numeric_open():
        edits.clear()
        # Xvfb has no window manager to restore keyboard focus after a native
        # popup closes. Pointer delivery succeeding does not imply key focus.
        window = xdo("search", "--onlyvisible", "--name", "^" + TITLE + "$").splitlines()[-1]
        xdo("windowfocus", "--sync", window)
        click(130, 240)
        later(numeric_type)

    def numeric_type():
        xdo("key", "ctrl+a")
        xdo("type", "--clearmodifiers", "25000" if numeric_cycle[0] == 0 else "26000")
        later(numeric_refresh)

    def numeric_refresh():
        if numeric_cycle[0] == 0:
            # Replace unrelated settings and refresh this row's metadata without
            # changing its requested text. The typed draft must survive both.
            win.rows = keep(slint.ListModel([dict(r, effective="1234") for r in rows]))
            win.bitrate = dict(bitrate, description="Updated")
        else:
            win.bitrate = dict(bitrate, effective="19000")
        later(numeric_commit)

    def numeric_commit():
        click(210, 240)
        later(numeric_verify)

    def numeric_verify():
        expected = "25000" if numeric_cycle[0] == 0 else "26000"
        assert edits == [("stream.bitrate_kbps", expected)], f"bitrate draft lost after refresh: {edits!r}"
        numeric_cycle[0] += 1
        if numeric_cycle[0] < 2:
            later(numeric_open)
            return
        extras.append("numeric drafts survive unrelated + effective-only refreshes")
        for name in extras:
            print(f"PASS mouse/keyboard: {name}", flush=True)
        native.quit_event_loop()

    later(resolution_open if args.baseline_ref and args.baseline_popup == "resolution" else start)
    # Avoid leaving a CI worker hung if event delivery regresses.
    def timeout():
        print(f"TRACE watchdog fired: count={count[0]} action={action[0]} "
              f"picks={len(picks)} resolution={resolution_cycle[0]} "
              f"numeric={numeric_cycle[0]}", flush=True)
        failures.append("mouse regression timed out")
        native.quit_event_loop()
    # Hang guard, not a latency budget: the run spawns a process per click, and
    # the retry path adds clicks, so the ceiling has to leave room for a loaded
    # runner without turning a hang into a pass.
    native.Timer.single_shot(timedelta(seconds=180), timeout)
    native.run_event_loop()
    win.hide()
    if failures:
        raise AssertionError("; ".join(failures))
    if args.baseline_ref:
        assert reproduced[0] > 0, "original mouse bug was not reproduced"
        print(f"BASELINE: reproduced {reproduced[0]}/{count[0]} popup failures")
    else:
        assert count[0] == len(CASES)
        assert len(extras) == 2
        print(f"PASS: {count[0]} dropdown categories × {len(ACTIONS)} cycles + 4 resolution cycles + 2 numeric refresh scenarios")
