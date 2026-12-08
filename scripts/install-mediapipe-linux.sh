#!/usr/bin/env bash
# install-mediapipe-linux.sh: installs the MediaPipe hand-tracking sidecar.
#
# Copies mediapipe_server.py + the hand model into the per-user data dir and
# installs bridge/crates/cardboard-bridge/requirements.txt (ai-edge-litert,
# opencv-python, numpy) into a per-user venv, which works on distros that
# mark the system Python as externally managed. The split pipeline needs a
# TF Lite runtime (ai-edge-litert); the `mediapipe` package itself is only
# an optional fallback and is not installed here.
#
# Options: --system (pip install --user into the system python3 instead of a venv).
# Output: ${XDG_DATA_HOME:-~/.local/share}/CardboardPlusPlus/{mediapipe_server.py,
#   models/hand_landmarker.task, mediapipe-venv/}.
# Side effects: downloads Python packages from PyPI.
# Dependencies: bash, python3 with venv support, network access.
# Idempotent: yes (reuses an existing venv, re-runs pip install).
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
here="$(cd "${scripts_dir}/.." && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"

data_dir="$(cbpp_data_dir)"
venv="${data_dir}/mediapipe-venv"
requirements="${here}/bridge/crates/cardboard-bridge/requirements.txt"
system=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --system) system=1 ;;
        *) cbpp_fail "unknown option: $1" ;;
    esac
    shift
done

py="$(command -v python3 || true)"
[ -n "$py" ] || cbpp_fail "python3 not found; install it with --deps or from your distro"

mkdir -p "${data_dir}/models"
cp "${here}/bridge/crates/cardboard-bridge/mediapipe_server.py" "${data_dir}/mediapipe_server.py"
cp "${here}/bridge/crates/cardboard-bridge/models/hand_landmarker.task" "${data_dir}/models/hand_landmarker.task"

if [ "$system" -eq 0 ]; then
    if [ ! -x "${venv}/bin/python" ]; then
        cbpp_log "creating venv at ${venv}"
        if ! "$py" -m venv "$venv" >/dev/null 2>&1; then
            cbpp_warn "could not create venv; install python3-venv (apt) / python3-virtualenv (dnf) / python-virtualenv (pacman), or rerun with --system"
            exit 1
        fi
    fi
    "$venv/bin/python" -m pip install --quiet --upgrade pip
    "$venv/bin/python" -m pip install --quiet -r "$requirements"
    cbpp_log "installed mediapipe, opencv-python and numpy into the venv"
else
    cbpp_log "installing sidecar requirements into the user site-packages"
    "$py" -m pip install --quiet --user -r "$requirements"
fi

if [ "$system" -eq 0 ]; then
    "$venv/bin/python" - <<'PY'
# The sidecar runs the split pipeline on a TF Lite runtime; the `mediapipe`
# package is only an optional Tasks-API fallback, so it is not required here.
import numpy
try:
    import cv2
except ImportError as exc:
    raise SystemExit(f"[mediapipe] FATAL: {exc}")
for mod in ("ai_edge_litert.interpreter", "tflite_runtime.interpreter",
            "tensorflow.lite.interpreter"):
    try:
        __import__(mod)
        break
    except ImportError:
        continue
else:
    raise SystemExit(
        "[mediapipe] FATAL: no TF Lite runtime found (expected ai-edge-litert); "
        "re-run the installer so pip can install requirements.txt")
print("mediapipe sidecar deps OK")
PY
else
    "$py" - <<'PY'
import numpy
try:
    import cv2
except ImportError as exc:
    raise SystemExit(f"[mediapipe] FATAL: {exc}")
for mod in ("ai_edge_litert.interpreter", "tflite_runtime.interpreter",
            "tensorflow.lite.interpreter"):
    try:
        __import__(mod)
        break
    except ImportError:
        continue
else:
    raise SystemExit(
        "[mediapipe] FATAL: no TF Lite runtime found (expected ai-edge-litert); "
        "re-run the installer so pip can install requirements.txt")
print("mediapipe sidecar deps OK")
PY
fi
cbpp_log "sidecar ready: $(cbpp_venv_python)"
