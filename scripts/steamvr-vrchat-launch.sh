#!/usr/bin/env bash
# steamvr-vrchat-launch.sh: Steam launch-option wrapper that waits for SteamVR.
#
# Used as the VRChat launch option `/path/to/steamvr-vrchat-launch.sh %command%`:
# enables the driver, starts SteamVR when needed, waits for
# SteamVRSystemState_Ready, then execs the game command it was given.
# Not used by the installers or CI.
#
# Inputs: the game command line ("$@", supplied by Steam's %command%).
# Side effects: steamvr.vrsettings edit, may start SteamVR, then replaces
#   itself with the game process. Never stops SteamVR.
# Dependencies: bash, pgrep, Steam + SteamVR.
# Idempotent: yes.
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/linux-common.sh
source "${here}/lib/linux-common.sh"

# Layout-aware roots (native, Flatpak, Snap); hardcoded ~/.steam/steam broke
# installs where Steam lives elsewhere.
steam_root="$(cbpp_find_steam_root || true)"
openvr="$(cbpp_find_openvr_dir || true)"
log="${steam_root:+$steam_root/logs/vrmonitor.txt}"
ready() {
    pgrep -x vrserver >/dev/null 2>&1 && [ -n "$log" ] \
        && tail -n 80 "$log" 2>/dev/null | grep -q 'SteamVRSystemState_Ready'
}
cbpp_enable_driver_in_vrsettings
if ! ready; then
    if [ -n "${openvr:-}" ]; then
        "$openvr/bin/vrmonitor.sh" >/dev/null 2>&1 &
    else
        cbpp_warn "SteamVR not found; VRChat may fall back to desktop"
    fi
    for _ in $(seq 1 60); do
        ready && break
        sleep 1
    done
fi
if ! ready; then
    cbpp_warn "SteamVR did not reach Ready; VRChat may fall back to desktop"
fi
exec "$@"
