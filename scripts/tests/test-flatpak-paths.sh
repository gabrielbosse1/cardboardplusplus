#!/usr/bin/env bash
# test-flatpak-paths.sh: verifies SteamVR driver-slot and config-root resolution
# for Flatpak and native Steam layouts without touching real Steam data.
#
# Source-only helpers from lib/linux-common.sh are exercised against fake
# SteamVR runtimes created under a temporary HOME.
# Inputs: none. Outputs: pass/fail lines on stdout/stderr and a nonzero exit
#   status on failure. Side effects: a temporary directory, removed on exit.
# Dependencies: bash 4+, coreutils. OS: Linux. Working directory: any; the
#   helper library resolves from this script's location. Idempotent: yes.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
unset OPENVR_DIR FLATPAK_HOME STEAM_DIR
export HOME="${tmp}/home"
mkdir -p "$HOME"

check_eq() {
    local label="$1" expected="$2" actual="$3"
    if [ "$expected" != "$actual" ]; then
        printf 'FAIL %s\n  expected: %s\n  actual:   %s\n' "$label" "$expected" "$actual" >&2
        exit 1
    fi
    printf 'ok %s\n' "$label"
}

fake_runtime() {
    local runtime="$1"
    mkdir -p "${runtime}/bin/linux64"
    : > "${runtime}/bin/linux64/openvr_api.so"
}

# Flatpak Steam keeps SteamVR under .local/share/Steam; the driver must land in
# that runtime's own drivers/ dir, which SteamVR scans without vrpathreg.
fp="${HOME}/.var/app/com.valvesoftware.Steam"
runtime="${fp}/.local/share/Steam/steamapps/common/SteamVR"
fake_runtime "$runtime"
check_eq "flatpak detected" "yes" "$(cbpp_is_flatpak_steamvr && echo yes || echo no)"
check_eq "flatpak driver slot" "${runtime}/drivers/cardboardplusplus" "$(cbpp_default_driver_dir)"
check_eq "flatpak target slot" "${runtime}/drivers/cardboardplusplus" "$(cbpp_target_driver_dir)"
check_eq "flatpak config root" "${fp}/.local/share/Steam" "$(cbpp_steamvr_config_root)"
rm -rf "${HOME}/.var/app"

# The other Flatpak data layout, with FLATPAK_HOME set explicitly.
fp="${HOME}/flatpak-steam"
runtime="${fp}/.steam/steam/steamapps/common/SteamVR"
fake_runtime "$runtime"
export FLATPAK_HOME="$fp"
check_eq "flatpak .steam/steam detected" "yes" "$(cbpp_is_flatpak_steamvr && echo yes || echo no)"
check_eq "flatpak .steam/steam driver slot" "${runtime}/drivers/cardboardplusplus" "$(cbpp_default_driver_dir)"
check_eq "flatpak .steam/steam config root" "${fp}/.steam/steam" "$(cbpp_steamvr_config_root)"
unset FLATPAK_HOME
rm -rf "$fp"

# Native SteamVR keeps the historical host slot and host config root.
runtime="${HOME}/.local/share/Steam/steamapps/common/SteamVR"
fake_runtime "$runtime"
check_eq "native detected as native" "no" "$(cbpp_is_flatpak_steamvr && echo yes || echo no)"
check_eq "native driver slot" "${HOME}/.local/share/SteamVR/drivers/cardboardplusplus" "$(cbpp_default_driver_dir)"
check_eq "native config root" "${HOME}/.local/share/Steam" "$(cbpp_steamvr_config_root)"

# An existing vrpathreg registration still wins on native installs.
reg="${runtime}/bin/vrpathreg.sh"
printf '%s\n' '#!/bin/sh' 'echo "  cardboardplusplus : /opt/extra/drivers/cardboardplusplus"' > "$reg"
chmod +x "$reg"
check_eq "native registered slot honored" "/opt/extra/drivers/cardboardplusplus" "$(cbpp_target_driver_dir)"

printf 'all Flatpak/native path tests passed\n'
