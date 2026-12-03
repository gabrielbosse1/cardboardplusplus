#!/usr/bin/env bash
# lib/linux-common.sh: shared helpers for the Cardboard++ Linux scripts.
#
# Source-only (`source scripts/lib/linux-common.sh`); sourcing defines
# functions and CBPP_DRIVER and has no side effects. The functions do:
# logging (cbpp_log/warn/fail), per-user paths (cbpp_data_dir =
# ${XDG_DATA_HOME:-~/.local/share}/CardboardPlusPlus, cbpp_bin_dir = ~/.local/bin),
# distro + package-manager detection and installs (cbpp_install_packages,
# the only root-requiring helper), Steam/SteamVR discovery across native,
# Flatpak and Snap layouts (cbpp_find_steam_root, cbpp_find_openvr_dir,
# cbpp_find_vrpathreg), Flatpak-aware driver slot / vrsettings / SteamVR
# launch (cbpp_flatpak_home, cbpp_is_flatpak_steamvr — the Flatpak sandbox
# virtualizes $HOME, so the driver and config must live under the Flatpak
# app home for the sandboxed SteamVR to see them), driver
# registration/enabling in SteamVR, SteamVR start/stop (stop only when the
# caller opted in), desktop entry install.
# Used by every scripts/*-linux.sh, play-vrchat-vr.sh, steamvr-vrchat-launch.sh.
# Dependencies: bash 4+, coreutils; individual helpers need curl/wget,
#   sudo/doas, pgrep, python3 as noted at each function. OS: Linux.
CBPP_DRIVER="cardboardplusplus"

cbpp_log()  { printf '[cbpp] %s\n' "$*"; }
cbpp_warn() { printf '[cbpp] WARN: %s\n' "$*" >&2; }
cbpp_fail() { printf '[cbpp] ERROR: %s\n' "$*" >&2; exit 1; }

cbpp_root_dir() {
    cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd
}

cbpp_data_dir() {
    printf '%s' "${XDG_DATA_HOME:-${HOME}/.local/share}/CardboardPlusPlus"
}

cbpp_bin_dir() {
    printf '%s' "${HOME}/.local/bin"
}

cbpp_applications_dir() {
    printf '%s' "${XDG_DATA_HOME:-${HOME}/.local/share}/applications"
}

cbpp_icons_dir() {
    printf '%s' "${XDG_DATA_HOME:-${HOME}/.local/share}/icons"
}

# Prints "id;package_manager;init". Unknown distros fall back to a package
# manager detected by probing the commands, so a minimal container still works.
cbpp_detect_distro() {
    local id="unknown" pm="" init=""
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        . /etc/os-release
        id="${ID:-unknown}"
        case "${ID_LIKE:-} ${ID:-}" in
            *debian*|*ubuntu*) pm="apt" ;;
            *fedora*|*rhel*|*centos*) pm="dnf" ;;
            *arch*|*manjaro*) pm="pacman" ;;
            *alpine*) pm="apk" ;;
            *suse*) pm="zypper" ;;  # matches opensuse/SLES (ID_LIKE=opensuse)
            *gentoo*) pm="emerge" ;;
            *void*) pm="xbps-install" ;;
        esac
        [ -n "$pm" ] || case "$id" in
            debian|ubuntu|linuxmint|pop|raspbian|kali) pm="apt" ;;
            fedora|rhel|centos|rocky|almalinux) pm="dnf" ;;
            arch|manjaro|endeavouros|cachyos) pm="pacman" ;;
            alpine) pm="apk" ;;
            opensuse*|sles) pm="zypper" ;;
        esac
    fi
    [ -n "$pm" ] || for candidate in apt dnf yum pacman apk zypper xbps-install emerge; do
        if command -v "$candidate" >/dev/null 2>&1; then pm="$candidate"; break; fi
    done
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        init="systemd"
    fi
    printf '%s;%s;%s\n' "$id" "${pm:-none}" "$init"
}

cbpp_pkg_manager() { cbpp_distro_fields | cut -d';' -f2; }
cbpp_distro_fields() { cbpp_detect_distro; }

cbpp_sudo() {
    if [ "$(id -u)" -eq 0 ]; then "$@"
    elif cbpp_has_cmd sudo; then sudo "$@"
    elif cbpp_has_cmd doas; then doas "$@"
    else cbpp_fail "root privileges required (sudo or doas not found)"; fi
}

# Installs distro packages. Called only by the explicit --deps step.
cbpp_install_packages() {
    [ "$#" -gt 0 ] || return 0
    local pm
    pm="$(cbpp_pkg_manager)"
    case "$pm" in
        apt)  cbpp_sudo apt-get update -y && cbpp_sudo apt-get install -y --no-install-recommends "$@" ;;
        dnf|yum) cbpp_sudo "$pm" install -y "$@" ;;
        pacman) cbpp_sudo pacman -Syu --noconfirm --needed "$@" ;;
        apk) cbpp_sudo apk add --no-cache "$@" ;;
        zypper) cbpp_sudo zypper --non-interactive install --auto-agree-with-licenses "$@" ;;
        xbps-install) cbpp_sudo xbps-install -Suy "$@" ;;
        emerge) cbpp_sudo emerge --ask=n --noreplace "$@" ;;
        *) cbpp_fail "no supported package manager found; install these packages manually: $*" ;;
    esac
}

cbpp_has_cmd() { command -v "$1" >/dev/null 2>&1; }

cbpp_download() {
    local url="$1" dest="$2"
    if cbpp_has_cmd curl; then curl -fsSL --retry 3 --max-time 300 -o "$dest" "$url";
    elif cbpp_has_cmd wget; then wget -q -O "$dest" "$url";
    else cbpp_fail "need curl or wget to download $url"; fi
}

# Finds the SteamVR runtime containing bin/linux64/openvr_api.so. Checks the
# native Steam tree, Steam's XDG data dir, Flatpak and Snap layouts.
# Steam install root across native, Flatpak and Snap layouts. SteamVR logs
# and steam.sh live under the Steam root, so launch helpers resolve them
# from here instead of hardcoding ~/.steam/steam (which is absent when Steam
# was installed to another library or under Flatpak/Snap).
cbpp_find_steam_root() {
    local candidates dir
    candidates=(
        "${STEAM_DIR:-}"
        "${HOME}/.steam/steam"
        "${HOME}/.local/share/Steam"
        "${HOME}/.var/app/com.valvesoftware.Steam/.steam/steam"
        "${HOME}/.var/app/com.valvesoftware.Steam/.local/share/Steam"
        "${HOME}/snap/steam/common"
    )
    for dir in "${candidates[@]}"; do
        [ -n "$dir" ] || continue
        if [ -x "$dir/steam.sh" ] || [ -d "$dir/steamapps" ]; then
            printf '%s\n' "$dir"
            return 0
        fi
    done
    return 1
}

cbpp_find_openvr_dir() {
    local candidates
    candidates=(
        "${OPENVR_DIR:-}"
        "${HOME}/.steam/steam/steamapps/common/SteamVR"
        "${HOME}/.local/share/Steam/steamapps/common/SteamVR"
        "${HOME}/.var/app/com.valvesoftware.Steam/.steam/steam/steamapps/common/SteamVR"
        "${HOME}/.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/SteamVR"
        "${HOME}/snap/steam/common/SteamVR"
        "/opt/SteamVR"
    )
    local dir
    for dir in "${candidates[@]}"; do
        [ -n "$dir" ] || continue
        if [ -f "$dir/bin/linux64/openvr_api.so" ] || [ -f "$dir/bin/linux64/libopenvr_api.so" ]; then
            printf '%s\n' "$dir"
            return 0
        fi
    done
    return 1
}

# Flatpak Steam home: where the Flatpak Steam app keeps its (host-visible)
# data. Inside the Flatpak sandbox $HOME and ~/.local/share are virtualized
# to this directory, so anything SteamVR must see has to live under it.
# cbpp_is_flatpak_steamvr tells whether the discovered SteamVR runtime is
# the Flatpak one (its path starts with this home).
cbpp_flatpak_home() {
    local candidates=()
    [ -n "${FLATPAK_HOME:-}" ] && candidates+=("$FLATPAK_HOME")
    candidates+=("${HOME}/.var/app/com.valvesoftware.Steam")
    local dir
    for dir in "${candidates[@]}"; do
        [ -n "$dir" ] && [ -d "$dir" ] && { printf '%s\n' "$dir"; return 0; }
    done
    return 1
}

# True when the discovered SteamVR runtime lives under the Flatpak Steam
# home, i.e. SteamVR runs inside the Flatpak sandbox.
cbpp_is_flatpak_steamvr() {
    local openvr home
    openvr="$(cbpp_find_openvr_dir 2>/dev/null || true)"
    [ -n "$openvr" ] || return 1
    home="$(cbpp_flatpak_home 2>/dev/null || true)"
    [ -n "$home" ] || return 1
    case "$openvr" in
        "$home"/*) return 0 ;;
        *) return 1 ;;
    esac
}

cbpp_find_vrpathreg() {
    local openvr candidate
    openvr="$(cbpp_find_openvr_dir 2>/dev/null || true)"
    if [ -n "$openvr" ] && [ -x "$openvr/bin/vrpathreg.sh" ]; then
        printf '%s\n' "$openvr/bin/vrpathreg.sh"
        return 0
    fi
    for candidate in \
        "${HOME}/.steam/steam/steamapps/common/SteamVR/bin/vrpathreg.sh" \
        "${HOME}/.local/share/Steam/steamapps/common/SteamVR/bin/vrpathreg.sh" \
        "${HOME}/.var/app/com.valvesoftware.Steam/.steam/steam/steamapps/common/SteamVR/bin/vrpathreg.sh"; do
        if [ -x "$candidate" ]; then printf '%s\n' "$candidate"; return 0; fi
    done
    return 1
}

# Runs vrpathreg against the registry SteamVR actually reads. Flatpak Steam
# keeps its OpenVR registry inside the sandbox, so the wrapper runs there.
cbpp_run_vrpathreg() {
    local reg
    reg="$(cbpp_find_vrpathreg || true)"
    [ -n "$reg" ] || return 1
    if cbpp_is_flatpak_steamvr; then
        cbpp_has_cmd flatpak || return 1
        flatpak run --command="$reg" com.valvesoftware.Steam "$@"
    else
        "$reg" "$@"
    fi
}

# Returns the path SteamVR actually loads our driver from, if registered.
cbpp_registered_driver_dir() {
    cbpp_run_vrpathreg 2>/dev/null \
        | awk -F' : ' '/^[[:space:]]*cardboardplusplus[[:space:]]*:/ {gsub(/^[[:space:]]+|[[:space:]]+$/, "", $2); print $2}' \
        | head -1 || true
}

# Driver slot SteamVR actually scans. Flatpak SteamVR's sandbox virtualizes
# $HOME to the Flatpak app home, so its auto-scanned drivers directory is
# <flatpak-home>/.local/share/SteamVR/drivers — installing on the host
# ~/.local/share would be invisible to the sandboxed SteamVR.
cbpp_default_driver_dir() {
    if cbpp_is_flatpak_steamvr; then
        local home
        home="$(cbpp_flatpak_home)"
        printf '%s/.local/share/SteamVR/drivers/%s\n' "$home" "$CBPP_DRIVER"
    else
        printf '%s/drivers/%s\n' "${HOME}/.local/share/SteamVR" "$CBPP_DRIVER"
    fi
}

# Directory that holds config/steamvr.vrsettings on this machine. Flatpak
# SteamVR reads its vrsettings from the sandbox-virtualized
# <flatpak-home>/.local/share/Steam, not the host one.
cbpp_steamvr_config_root() {
    if cbpp_is_flatpak_steamvr; then
        local home
        home="$(cbpp_flatpak_home)"
        printf '%s/.local/share/Steam' "$home"
    else
        printf '%s' "${HOME}/.local/share/Steam"
    fi
}

# Clears the SteamVR safe-mode block for our driver in both config copies.
# Mirrors bridge_core::driver_install::force_driver_enabled.
cbpp_enable_driver_in_vrsettings() {
    local root file
    root="$(cbpp_steamvr_config_root)"
    for file in \
        "${root}/config/steamvr.vrsettings" \
        "${HOME}/.steam/steam/config/steamvr.vrsettings"; do
        for candidate in "$file" "${file}".*; do
        [ -f "$candidate" ] || continue
        python3 - "$candidate" <<'PY' || true
import json, os, sys
path = sys.argv[1]
try:
    with open(path) as f:
        data = json.load(f)
except Exception:
    sys.exit(0)
section = data.get("driver_cardboardplusplus")
if isinstance(section, dict) and "blocked_by_safe_mode" in section:
    section.pop("blocked_by_safe_mode")
    tmp = path + ".cbpp-tmp"
    with open(tmp, "w") as f:
        json.dump(data, f, indent=4)
    os.replace(tmp, path)
PY
        done
    done
}

cbpp_steamvr_processes() {
    pgrep -x vrserver >/dev/null 2>&1 && printf 'vrserver '
    pgrep -x vrmonitor >/dev/null 2>&1 && printf 'vrmonitor '
    pgrep -x vrcompositor >/dev/null 2>&1 && printf 'vrcompositor '
    true
}

# Stops SteamVR only when the user has explicitly opted in with
# CBPP_ALLOW_STOP_STEAMVR=1. Cardboard++ does not own user-started Steam or
# SteamVR processes, so install/uninstall must never terminate them by default:
# a user could be in a VR session, and a broad pkill can kill unrelated
# processes that happen to share a name. Without the opt-in this helper only
# reports that SteamVR is running and asks the user to quit it manually.
cbpp_stop_steamvr() {
    local procs
    procs="$(cbpp_steamvr_processes)"
    if [ "${CBPP_ALLOW_STOP_STEAMVR:-0}" != "1" ]; then
        if [ -n "$procs" ]; then
            cbpp_warn "SteamVR is running ($procs); not terminating user-owned processes. Quit SteamVR manually, or set CBPP_ALLOW_STOP_STEAMVR=1 to opt in."
            return 1
        fi
        cbpp_log "SteamVR is not running"
        return 0
    fi
    [ -n "$procs" ] || { cbpp_log "SteamVR is not running"; return 0; }
    cbpp_log "stopping SteamVR ($procs)"
    local openvr
    openvr="$(cbpp_find_openvr_dir 2>/dev/null || true)"
    if [ -n "$openvr" ] && [ -x "$openvr/bin/linux64/vrserver" ]; then
        "$openvr/bin/linux64/vrserver" --quit >/dev/null 2>&1 || true
    fi
    sleep 3
    pkill -x vrserver 2>/dev/null || true
    pkill -x vrmonitor 2>/dev/null || true
    pkill -x vrcompositor 2>/dev/null || true
    pkill -x steamvr_room_se 2>/dev/null || true
    sleep 2
    if [ -n "$(cbpp_steamvr_processes)" ]; then
        pkill -9 -x vrserver 2>/dev/null || true
        pkill -9 -x vrmonitor 2>/dev/null || true
        pkill -9 -x vrcompositor 2>/dev/null || true
    fi
    cbpp_log "SteamVR stopped"
}

cbpp_find_vrmonitor() {
    local openvr candidate
    openvr="$(cbpp_find_openvr_dir 2>/dev/null || true)"
    if [ -n "$openvr" ]; then
        for candidate in "$openvr/bin/vrmonitor.sh" "$openvr/bin/linux64/vrmonitor"; do
            [ -x "$candidate" ] && { printf '%s\n' "$candidate"; return 0; }
        done
    fi
    for candidate in \
        "${HOME}/.steam/steam/steamapps/common/SteamVR/bin/vrmonitor.sh" \
        "${HOME}/.local/share/Steam/steamapps/common/SteamVR/bin/vrmonitor.sh"; do
        [ -x "$candidate" ] && { printf '%s\n' "$candidate"; return 0; }
    done
    return 1
}

cbpp_start_steamvr() {
    local procs monitor
    procs="$(cbpp_steamvr_processes)"
    if [ -n "$procs" ]; then
        cbpp_log "SteamVR is already running ($procs); not launching a duplicate"
        return 0
    fi
    # Flatpak SteamVR must be launched through the Flatpak runtime: running
    # the app's steam/vrmonitor binaries directly would start a host-side
    # SteamVR that uses the host SteamVR tree — a different instance from
    # the one the user's Flatpak Steam actually opens.
    if cbpp_is_flatpak_steamvr; then
        if cbpp_has_cmd flatpak; then
            if cbpp_has_cmd setsid; then
                setsid flatpak run com.valvesoftware.Steam -applaunch 250820 \
                    >/dev/null 2>&1 < /dev/null &
            else
                flatpak run com.valvesoftware.Steam -applaunch 250820 \
                    >/dev/null 2>&1 < /dev/null &
            fi
            cbpp_log "launched Flatpak SteamVR via flatpak run com.valvesoftware.Steam"
            return 0
        fi
        cbpp_warn "Flatpak Steam detected but 'flatpak' is not on PATH — start SteamVR from the Steam library manually"
        return 1
    fi
    monitor="$(cbpp_find_vrmonitor || true)"
    if [ -z "$monitor" ]; then
        cbpp_warn "vrmonitor.sh not found — start SteamVR from the Steam library manually"
        return 1
    fi
    if cbpp_has_cmd setsid; then setsid "$monitor" >/dev/null 2>&1 < /dev/null &
    else "$monitor" >/dev/null 2>&1 < /dev/null & fi
    cbpp_log "launched SteamVR via $monitor"
}

# Registers (or re-registers) the driver so SteamVR scans its directory.
# SteamVR loads only drivers in its own OpenVR registry, including Flatpak
# Steam; a name may appear once, so stale entries are removed first.
cbpp_register_driver() {
    local dir="$1" found
    cbpp_find_vrpathreg >/dev/null 2>&1 || {
        cbpp_warn "vrpathreg.sh not found: driver files installed but SteamVR has not been told to load them"
        return 0
    }
    cbpp_run_vrpathreg removedriverswithname "$CBPP_DRIVER" >/dev/null 2>&1 || true
    cbpp_run_vrpathreg adddriver "$dir" >/dev/null 2>&1 \
        || cbpp_fail "could not register external driver: $dir"
    found="$(cbpp_run_vrpathreg finddriver "$CBPP_DRIVER" 2>/dev/null | head -1)"
    [ "$found" = "$dir" ] || cbpp_fail "vrpathreg did not report the registered driver at $dir (found: ${found:-none})"
    cbpp_log "registered external driver: $dir"
}

# Removes the driver from the registry SteamVR actually reads.
cbpp_unregister_driver() {
    local dir="${1:-}"
    cbpp_find_vrpathreg >/dev/null 2>&1 || return 0
    [ -n "$dir" ] && cbpp_run_vrpathreg removedriver "$dir" >/dev/null 2>&1 || true
    cbpp_run_vrpathreg removedriverswithname "$CBPP_DRIVER" >/dev/null 2>&1 || true
}

# Colon-separated LD_LIBRARY_PATH for staging the driver's runtime libs.
# Flatpak runtime codecs-extra carries the full FFmpeg build (libx264 and
# VAAPI encoders) with the same ABI as the driver; Steam's bundled steamrt64
# copy is stripped down. Runtime dirs come first so ldd resolves those libs.
cbpp_driver_lib_path() {
    local so="${1:-}" dirs=() d fp runtime
    [ -n "$so" ] && dirs+=("$(dirname "$so")")
    dirs+=("$(cbpp_data_dir)/driver")
    [ -n "${CBPP_FFMPEG_LIB_DIR:-}" ] && dirs+=("$CBPP_FFMPEG_LIB_DIR")
    for d in \
        /var/lib/flatpak/runtime/*/x86_64/*/*/files/lib \
        /var/lib/flatpak/runtime/*/x86_64/*/*/files/lib/x86_64-linux-gnu \
        "${HOME}/.local/share/flatpak/runtime/"*/x86_64/*/*/files/lib \
        "${HOME}/.local/share/flatpak/runtime/"*/x86_64/*/*/files/lib/x86_64-linux-gnu; do
        [ -d "$d" ] || continue
        dirs+=("$d")
        [ -d "$d/codecs-extra/lib" ] && dirs+=("$d/codecs-extra/lib")
        [ -d "$d/x86_64-linux-gnu/codecs-extra/lib" ] && dirs+=("$d/x86_64-linux-gnu/codecs-extra/lib")
    done
    for d in \
        "${HOME}/.var/app/com.valvesoftware.Steam/.local/share/Steam" \
        "${HOME}/.var/app/com.valvesoftware.Steam/.steam/steam" \
        "${HOME}/.steam/steam" "${HOME}/.local/share/Steam"; do
        for runtime in steamrt64 ubuntu12_64; do
            dirs+=("$d/$runtime" "$d/$runtime/video")
        done
    done
    if fp="$(cbpp_flatpak_home 2>/dev/null || true)"; then
        for runtime in steamrt64 ubuntu12_64; do
            dirs+=("$fp/.local/share/Steam/$runtime" "$fp/.local/share/Steam/$runtime/video")
        done
    fi
    local IFS=:
    printf '%s\n' "${dirs[*]}"
}

# Desktop integration, installed regardless of whether a DE is currently
# detected (headless installs become correct when a desktop is started later).
cbpp_install_desktop_entry() {
    local root="$1" apps icons bin source dest size icon icon_count=0
    apps="$(cbpp_applications_dir)"
    icons="$(cbpp_icons_dir)"
    bin="$(cbpp_bin_dir)"
    mkdir -p "$apps" "$icons/hicolor" "$bin"
    source="${root}/driver_cardboardplusplus/app/cardboardplusplus.desktop"
    [ -f "$source" ] || cbpp_fail "missing desktop entry: $source"
    dest="${apps}/cardboardplusplus.desktop"
    # Resolve %h to an absolute path so the entry works under every launcher.
    sed "s|^Exec=.*|Exec=${bin}/cardboard-bridge-svc|; s|^TryExec=.*|TryExec=${bin}/cardboard-bridge-svc|" "$source" > "$dest"
    if ! grep -q '^TryExec=' "$dest"; then
        sed -i "6i TryExec=${bin}/cardboard-bridge-svc" "$dest"
    fi
    chmod 644 "$dest"
    cbpp_log "installed desktop entry: $dest"

    while IFS= read -r -d '' icon; do
        size="$(basename "$icon")"
        size="${size#cardboardplusplus-}"
        size="${size%.png}"
        [[ "$size" =~ ^[0-9]+x[0-9]+$ ]] || continue
        mkdir -p "${icons}/hicolor/${size}/apps"
        cp "$icon" "${icons}/hicolor/${size}/apps/cardboardplusplus.png"
        icon_count=$((icon_count + 1))
    done < <(find "${root}/driver_cardboardplusplus/app/icons" -name 'cardboardplusplus-*x*.png' -print0 2>/dev/null)
    if [ "$icon_count" -eq 0 ] && [ -f "${root}/driver_cardboardplusplus/app/icons/cardboardplusplus.png" ]; then
        mkdir -p "${icons}/hicolor/128x128/apps"
        cp "${root}/driver_cardboardplusplus/app/icons/cardboardplusplus.png" \
           "${icons}/hicolor/128x128/apps/cardboardplusplus.png"
    fi
    cbpp_log "installed $icon_count launcher icon size(s)"

    if cbpp_has_cmd gtk-update-icon-cache; then
        gtk-update-icon-cache -f -q "${icons}/hicolor" 2>/dev/null || true
    fi
    if cbpp_has_cmd update-desktop-database; then
        update-desktop-database "$apps" 2>/dev/null || true
    fi
    if cbpp_has_cmd xdg-desktop-menu; then
        xdg-desktop-menu forceupdate 2>/dev/null || true
    fi
}

cbpp_venv_python() { printf '%s/mediapipe-venv/bin/python\n' "$(cbpp_data_dir)"; }

# ELF RUNPATH patcher. Distros rarely ship patchelf by default, but the PyPI
# wheel is portable and lands in the same venv the MediaPipe installer creates.
cbpp_patchelf() {
    if cbpp_has_cmd patchelf; then command -v patchelf; return; fi
    local venv_dir="${CBPP_DATA_DIR:-$(cbpp_data_dir)}/mediapipe-venv/bin"
    if [ -x "${venv_dir}/patchelf" ]; then printf '%s\n' "${venv_dir}/patchelf"; return; fi
    local py
    py="$(cbpp_venv_python)"
    if [ -x "$py" ]; then
        "$py" -m pip install --quiet patchelf >/dev/null 2>&1 || true
        if [ -x "${venv_dir}/patchelf" ]; then printf '%s\n' "${venv_dir}/patchelf"; return; fi
    fi
    return 1
}
