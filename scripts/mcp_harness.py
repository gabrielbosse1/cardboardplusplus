#!/usr/bin/env python3
"""mcp_harness.py: headless UI harness for the Bridge Slint UI with an embedded MCP server.

Instantiates bridge/crates/cardboard-bridge/ui/app.slint's MainWindow (or
the wizard window) with the Slint testing backend and exposes the embedded
MCP server for UI inspection by scripts/mcp_client.py and scripts/shot.py.

Env:
  SLINT_MCP_PORT   TCP port for the MCP HTTP endpoint (default 65441); setting it
                   also selects the slint-dev binary (system-testing + headless)
  SLINT_BACKEND    must be "headless"
Arguments: --setup=<file.py> exec's a scenario (scripts/scenario_*.py) with
  `win`/`mod` in scope; see the argument loop below for the window choice.

Run: SLINT_MCP_PORT=65441 SLINT_BACKEND=headless \
     LD_LIBRARY_PATH=/tmp/slintstubs /tmp/slintenv/bin/python scripts/mcp_harness.py

Side effects: listens on 127.0.0.1:<SLINT_MCP_PORT> until killed. OS: Linux.
Working directory: any (paths resolve from this file). Idempotent: yes.

Experimental local UI tooling, not used by CI. Needs the session toolchain
described in UI_REFINE_TODO.md: /tmp/slintenv (Python slint + slint-dev with
the system-testing/headless backend) and stub X libraries in /tmp/slintstubs.
"""
import math
import os
import pathlib
import sys

os.environ.setdefault("SLINT_BACKEND", "headless")
os.environ.setdefault("SLINT_MCP_PORT", "65441")

import slint  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[1]
UI = ROOT / "bridge" / "crates" / "cardboard-bridge" / "ui" / "app.slint"


def main():
    # --ui=<file> / --root=<Component> load a different window (e.g. the
    # standalone setup wizard) instead of app.slint's MainWindow.
    ui_path = UI
    root_name = "MainWindow"
    for arg in sys.argv[1:]:
        if arg.startswith("--ui="):
            ui_path = pathlib.Path(arg[len("--ui="):])
        elif arg.startswith("--root="):
            root_name = arg[len("--root="):]
    mod = slint.load_file(str(ui_path))
    win = getattr(mod, root_name)()
    # Apply startup kwargs passed as key=value:
    #   current_tab=1            → root property
    #   bs.active_width=1920     → BridgeState property (prefix "bs.")
    #   bs.theme_name=black      → globals work the same way
    #   --setup=file.py          → exec'd with `win`/`mod` in scope (scenarios)
    setup_file = None
    for arg in sys.argv[1:]:
        if arg.startswith("--setup="):
            setup_file = arg[len("--setup="):]
            continue
        if "=" not in arg:
            continue
        k, v = arg.split("=", 1)
        if v in ("true", "false"):
            v = v == "true"
        elif v.lstrip("-").isdigit():
            v = int(v)
        if k.startswith("bs."):
            setattr(win.BridgeState, k[3:], v)
        else:
            setattr(win, k, v)
    if setup_file:
        ns = {"win": win, "mod": mod, "slint": slint}
        with open(setup_file, encoding="utf-8") as fh:
            exec(compile(fh.read(), setup_file, "exec"), ns)

    # Slint cannot parse strings: the UI routes typed resolution values
    # through the pure snap-dim callback. Mirror core::snap_dim here so the
    # control works under the harness (no Rust in this process).
    def _snap_dim(text, num, den, mn, mx, step):
        def pd(s):
            t = str(s).strip()
            return float(t) if t and all(c in "0123456789" for c in t) else None

        v, n, d = pd(text), pd(num), pd(den)
        if v is None or n is None or d is None or d == 0:
            return ""
        raw = v * n / d
        st = step if step > 0 else 1.0
        # floor(x + 0.5) matches Rust's f64::round() for positive values.
        snapped = mn + math.floor((raw - mn) / st + 0.5) * st
        return str(int(min(max(snapped, mn), mx)))

    try:
        win.BridgeState.snap_dim = _snap_dim
    except Exception as exc:  # pragma: no cover — surfaced in harness logs
        print(f"snap_dim registration failed: {exc}", flush=True)

    # Simulate the settings pipeline: update the row's requested value in
    # place; pending = requested differs from effective (restart-flavored
    # rows keep their apply-mode, so the UI shows its tag).
    def _settings_edit(id_, value):
        try:
            rows = win.BridgeState.settings_rows
            for i in range(len(rows)):
                r = rows[i]
                if r.id == id_:
                    r.value = str(value)
                    r.pending = r.value != r.effective
                    rows[i] = r
                    break
        except Exception as exc:  # pragma: no cover — surfaced in harness logs
            print(f"settings_edit simulation failed: {exc}", flush=True)

    try:
        win.BridgeState.settings_edit = _settings_edit
    except Exception as exc:  # pragma: no cover — surfaced in harness logs
        print(f"settings_edit registration failed: {exc}", flush=True)

    win.show()
    print(f"MCP harness up on http://127.0.0.1:{os.environ['SLINT_MCP_PORT']}/mcp",
          flush=True)
    slint.run_event_loop()


if __name__ == "__main__":
    main()
