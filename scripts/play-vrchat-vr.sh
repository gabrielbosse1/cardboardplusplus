#!/usr/bin/env bash
# Launches VRChat in SteamVR mode. VRChat falls back to desktop when OpenVR is
# not initialized at startup, so this waits for SteamVR to be Ready first.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/linux-common.sh
source "${here}/lib/linux-common.sh"

# Steam/SteamVR roots resolved per-layout (native, Flatpak, Snap) instead of
# hardcoded ~/.steam/steam — see cbpp_find_steam_root / cbpp_find_openvr_dir.
steam_root="$(cbpp_find_steam_root || true)"
openvr="$(cbpp_find_openvr_dir || true)"
if [ -z "${steam_root:-}" ] || [ -z "${openvr:-}" ]; then
    cbpp_fail "Steam and/or SteamVR not found (checked native, Flatpak and Snap layouts)"
fi
log="$steam_root/logs/vrmonitor.txt"
ready() {
    pgrep -x vrserver >/dev/null 2>&1 && tail -n 80 "$log" 2>/dev/null | grep -q 'SteamVRSystemState_Ready'
}

cbpp_enable_driver_in_vrsettings
if ! ready; then
    cbpp_log "starting SteamVR"
    "$openvr/bin/vrmonitor.sh" >/dev/null 2>&1 &
    cbpp_log "waiting for SteamVR Ready"
    for _ in $(seq 1 60); do
        ready && break
        sleep 1
    done
fi
if ! ready; then
    cbpp_fail "SteamVR did not reach Ready; check $log"
fi

if ! grep -q 'Loaded server driver cardboardplusplus' \
        "$steam_root/logs/vrserver.txt" 2>/dev/null; then
    cbpp_warn "our driver is not loaded; SteamVR may need a restart"
fi

cbpp_log "launching VRChat (-vrmode steamvr)"
"$steam_root/steam.sh" -applaunch 438100
