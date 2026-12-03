#!/usr/bin/env bash
# uninstall-linux.sh: removes the per-user Cardboard++ Linux install.
#
# Deregisters and deletes the known driver slots: the default
# ~/.local/share/SteamVR/drivers/cardboardplusplus, the Flatpak SteamVR runtime
# slot, any old Flatpak data-dir slot, and
# ~/.local/share/CardboardPlusPlus/drivers/cardboardplusplus. A slot registered
# anywhere else is left in place. Removes the bridge binary, desktop entry and
# icons. System packages installed via --deps are left alone.
#
# Options: --purge-data (also delete the MediaPipe venv and the wizard marker
#   setup.done in ${XDG_DATA_HOME:-~/.local/share}/CardboardPlusPlus/).
# Side effects: file deletion as above; vrpathreg removedriver. Never
#   terminates SteamVR; SteamVR drops the driver on its next start.
# Dependencies: bash, coreutils; vrpathreg (optional).
# Idempotent: yes (missing files are skipped).
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"

purge_data=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --purge-data) purge_data=1 ;;
        *) cbpp_fail "unknown option: $1" ;;
    esac
    shift
done

# Uninstall never terminates SteamVR: Cardboard++ does not own user-started
# Steam/SteamVR processes. The driver slot is deregistered and removed while
# SteamVR may be running; SteamVR reloads drivers on its next start.

# Deregister from SteamVR BEFORE deleting the directory: removing the slot
# first leaves a dangling vrpathreg entry pointing at a nonexistent path
# (SteamVR logs a warning on every start until it is cleaned up).
slots=("$(cbpp_default_driver_dir)" "${HOME}/.local/share/CardboardPlusPlus/drivers/cardboardplusplus")
if fp="$(cbpp_flatpak_home 2>/dev/null)"; then
    slots+=("${fp}/.local/share/SteamVR/drivers/${CBPP_DRIVER}")
fi
for dir in "${slots[@]}"; do
    [ -d "$dir" ] || continue
    # Flatpak runtime slots are auto-scanned, never in the host registry:
    # running the sandbox's vrpathreg from the host would edit the wrong file.
    in_flatpak=0
    if [ -n "${fp:-}" ]; then
        case "$dir" in "$fp"/*) in_flatpak=1 ;; esac
    fi
    reg=""
    [ "$in_flatpak" -eq 1 ] || reg="$(cbpp_find_vrpathreg || true)"
    if [ -n "$reg" ]; then
        "$reg" removedriver "$dir" >/dev/null 2>&1 || true
        cbpp_log "deregistered driver: $dir"
    fi
    rm -rf "$dir"
    cbpp_log "removed driver: $dir"
done

rm -f "$(cbpp_bin_dir)/cardboard-bridge-svc"
rm -f "$(cbpp_applications_dir)/cardboardplusplus.desktop"
find "$(cbpp_icons_dir)" -path '*/apps/cardboardplusplus.png' -delete 2>/dev/null || true
cbpp_log "removed bridge binary, desktop entry and icons"

if cbpp_has_cmd update-desktop-database; then
    update-desktop-database "$(cbpp_applications_dir)" 2>/dev/null || true
fi
if cbpp_has_cmd gtk-update-icon-cache; then
    gtk-update-icon-cache -f -q "$(cbpp_icons_dir)/hicolor" 2>/dev/null || true
fi

if [ "$purge_data" -eq 1 ]; then
    data_dir="$(cbpp_data_dir)"
    rm -rf "${data_dir}/mediapipe-venv" "${data_dir}/setup.done"
    cbpp_log "purged venv and setup wizard marker"
fi

cbpp_log "uninstall complete"
