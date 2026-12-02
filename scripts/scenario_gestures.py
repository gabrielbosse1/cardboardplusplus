# scenario_gestures.py: Controls gesture editor under the UI harness.
# Mirrors src/gestures.rs + main.rs wiring in Python (no Rust in this
# process) so the UI flow (select, edit, summary refresh, mirror, reset,
# save) can be driven end-to-end through MCP. As in the app, saving only
# updates the local bindings; nothing is sent to the driver.
#
# Experimental local UI tooling, not used by CI. Loaded by
# scripts/mcp_harness.py --setup=<this file>, which exec's it with `win`/`mod`
# in scope; it cannot run on its own. Inputs: none. Side effects: only on the
# harness window state. OS/working directory: as mcp_harness.py. Idempotent: yes.

HANDS, TARGETS = 2, 12
OFF = (-1, 70)

def _unbound():
    return {"conds": [OFF] * 4, "alt": OFF}

def _defaults():
    pinch = {"conds": [(0, 70), OFF, OFF, OFF], "alt": OFF}
    grip = {"conds": [(1, 70), (2, 70), (3, 70), (4, 70)], "alt": OFF}
    index = {"conds": [(1, 70), OFF, OFF, OFF], "alt": OFF}
    middle = {"conds": [(2, 70), OFF, OFF, OFF], "alt": OFF}
    rows = []
    for _ in range(HANDS):
        b = [_unbound() for _ in range(TARGETS)]
        b[0], b[1], b[2], b[3] = pinch, grip, index, middle
        b[10], b[11] = grip, pinch
        rows.append(b)
    return rows

KIND_NAMES = {0: "Pinch", 1: "Index", 2: "Middle", 3: "Ring", 4: "Pinky"}
TARGET_PART = [1, 2, 3, 4, 5, 6, 5, 5, 6, 6, 2, 1]

store = {"input_mode": 1, "mirror": True, "bindings": _defaults()}


def _summary(hand, target):
    if not (0 <= hand < HANDS and 0 <= target < TARGETS):
        return "unbound"
    b = store["bindings"][hand][target]
    active = [c for c in b["conds"] if c[0] >= 0]
    first = active[0] if active else (b["alt"] if b["alt"][0] >= 0 else None)
    if first is None:
        return "unbound"
    s = KIND_NAMES.get(first[0], "")
    if first[0] >= 1:
        s += f" ≥ {first[1]}%"
    if len(active) > 1:
        s += " + …"
    return s


def _bound(hand, target):
    if not (0 <= hand < HANDS and 0 <= target < TARGETS):
        return False
    b = store["bindings"][hand][target]
    return any(c[0] >= 0 for c in b["conds"]) or b["alt"][0] >= 0


bs = win.BridgeState
# Pure callbacks: (hand, target, gen) / (hand, target) / target-only.
bs.row_summary = lambda h, t, g: _summary(h, t)
bs.row_bound = lambda h, t: _bound(h, t)
bs.target_part = lambda t: TARGET_PART[t] if 0 <= t < TARGETS else 0
bs.target_name = lambda t: (
    ["Trigger", "Grip", "A", "B", "Trackpad", "Stick", "Trackpad X",
     "Trackpad Y", "Stick X", "Stick Y", "Grip Force", "Trigger Val"][t]
    if 0 <= t < TARGETS else ""
)


def _select(hand, target):
    b = store["bindings"][hand][target]
    bs.sel_hand = hand
    bs.sel_target = target
    for i in range(4):
        setattr(bs, f"sel_c{i}_kind", b["conds"][i][0])
        setattr(bs, f"sel_c{i}_thresh", b["conds"][i][1])
    bs.sel_alt_kind = b["alt"][0]
    bs.sel_alt_thresh = b["alt"][1]
    bs.editor_open = True


def _set(c0k, c0t, c1k, c1t, c2k, c2t, c3k, c3t, ak, at):
    h, t = bs.sel_hand, bs.sel_target
    if 0 <= h < HANDS and 0 <= t < TARGETS:
        san = lambda k, th: (max(-1, min(4, k)), max(5, min(95, th)))
        store["bindings"][h][t] = {
            "conds": [san(c0k, c0t), san(c1k, c1t), san(c2k, c2t), san(c3k, c3t)],
            "alt": san(ak, at),
        }
    bs.gesture_generation = bs.gesture_generation + 1
    bs.controls_applied = False


def _mirror(on):
    store["mirror"] = bool(on)
    if on:
        store["bindings"][1] = [dict(b, conds=list(b["conds"]), alt=b["alt"])
                                for b in store["bindings"][0]]
    bs.gesture_generation = bs.gesture_generation + 1
    bs.controls_applied = False


def _reset():
    store["bindings"] = _defaults()
    bs.gesture_generation = bs.gesture_generation + 1
    bs.controls_applied = False


def _apply():
    store["input_mode"] = bs.input_mode
    store["mirror"] = bs.gesture_mirror
    bs.controls_applied = True


bs.select_gesture_target = _select
bs.set_gesture_target = _set
bs.mirror_gestures = _mirror
bs.reset_gestures = _reset
bs.apply_controls = _apply

# Seed like seed_staged_ui does (loaded store = applied state).
bs.input_mode = store["input_mode"]
bs.gesture_mirror = store["mirror"]
bs.controls_applied = True
