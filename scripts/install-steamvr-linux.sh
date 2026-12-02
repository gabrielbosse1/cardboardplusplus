#!/usr/bin/env bash
# install-steamvr-linux.sh: SteamVR integration for an installed driver.
#
# Locates SteamVR (native, Flatpak, Snap), registers the installed driver
# slot with vrpathreg, enables it and clears SteamVR's safe-mode block in
# steamvr.vrsettings, and with --start launches SteamVR.
#
# Options: --start (launch SteamVR via the Steam client, falling back to
#   vrmonitor.sh). Inputs: OPENVR_DIR overrides discovery.
# Output: none besides SteamVR config changes. Warns (exit 0) when SteamVR or
#   the driver slot is missing.
# Side effects: vrpathreg registration; steamvr.vrsettings edit; starts
#   SteamVR only with --start. Never stops SteamVR.
# Dependencies: bash, coreutils, SteamVR installed.
# Idempotent: yes.
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"

start=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --start) start=1 ;;
        *) cbpp_fail "unknown option: $1" ;;
    esac
    shift
done

openvr="$(cbpp_find_openvr_dir 2>/dev/null || true)"
if [ -z "$openvr" ]; then
    cbpp_warn "SteamVR not found. Install Steam, then Steam → Library → Tools → SteamVR."
    cbpp_warn "Package hints: 'steam' (apt/dnf/pacman), Flatpak 'com.valvesoftware.Steam', or Snap 'steam'."
    exit 1
fi
cbpp_log "SteamVR runtime: $openvr"

registered="$(cbpp_registered_driver_dir || true)"
case "$registered" in
    /*/drivers/cardboardplusplus) dest_root="$registered" ;;
    *) dest_root="$(cbpp_default_driver_dir)" ;;
esac
if [ ! -f "${dest_root}/driver.vrdrivermanifest" ]; then
    cbpp_warn "driver not installed at ${dest_root}; run scripts/install-driver-linux.sh first"
fi
cbpp_register_driver "$dest_root"
cbpp_enable_driver_in_vrsettings

if [ "$start" -eq 1 ]; then
    cbpp_start_steamvr
else
    cbpp_log "start SteamVR when ready: bash scripts/install-steamvr-linux.sh --start"
fi
