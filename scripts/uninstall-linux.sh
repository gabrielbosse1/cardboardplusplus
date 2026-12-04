#!/usr/bin/env bash
# uninstall-linux.sh: removes the per-user Cardboard++ Linux install.
#
# Deregisters and deletes both known driver slots (the default
# ~/.local/share/SteamVR/drivers/cardboardplusplus and
# ~/.local/share/CardboardPlusPlus/drivers/cardboardplusplus; a slot registered
# anywhere else is left in place), removes the bridge
# binary, desktop entry and icons. System packages installed via --deps are
# left alone (other software may use them).
#
# Options: --purge-data (also delete the MediaPipe venv and the wizard marker
#   setup.done in ${XDG_DATA_HOME:-~/.local/share}/CardboardPlusPlus/).
# Side effects: file deletion as above; vrpathreg removedriver; firewall
#   rule removal for the bridge's inbound UDP ports (best-effort). Never
#   terminates SteamVR; SteamVR drops the driver on its next start.
# Dependencies: bash, coreutils; vrpathreg (optional).
# Idempotent: yes (missing files are skipped).
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"
# shellcheck source=lib/firewall.sh
source "${scripts_dir}/lib/firewall.sh"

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
cbpp_unregister_driver
cbpp_log "deregistered driver from the OpenVR registry"
fp="$(cbpp_flatpak_home 2>/dev/null || true)"
for dir in \
    "$(cbpp_default_driver_dir)" \
    "${HOME}/.local/share/SteamVR/drivers/cardboardplusplus" \
    "${fp:-/nonexistent}/.local/share/SteamVR/drivers/cardboardplusplus"; do
    [ -d "$dir" ] || continue
    rm -rf "$dir"
    cbpp_log "removed driver: $dir"
done

rm -f "$(cbpp_bin_dir)/cardboard-bridge-svc"
rm -f "$(cbpp_applications_dir)/cardboardplusplus.desktop"
find "$(cbpp_icons_dir)" -path '*/apps/cardboardplusplus.png' -delete 2>/dev/null || true
cbpp_log "removed bridge binary, desktop entry and icons"

# Mirror the installer: drop the inbound UDP rules the phone needed
# (best-effort -- a system whose firewall was never touched reports it).
cbpp_fw_close_ports || cbpp_warn "firewall: could not remove inbound UDP 42070/42071/42072/42077 rules (run scripts/open-firewall-ports.sh --remove as root)"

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
