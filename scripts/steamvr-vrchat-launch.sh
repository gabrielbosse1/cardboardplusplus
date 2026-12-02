#!/usr/bin/env bash
# Steam launch-option wrapper: makes sure SteamVR is Ready before VRChat starts.
# Used as: /path/to/steamvr-vrchat-launch.sh %command%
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
