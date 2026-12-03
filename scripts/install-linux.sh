#!/usr/bin/env bash
# install-linux.sh: universal Cardboard++ installer for Linux.
#
# Detects the distro/package manager (apt, dnf/yum, pacman, apk, zypper) and
# runs the per-component installers in this order: MediaPipe venv, driver,
# bridge, SteamVR registration.
#
# Options (no options = --deps + driver + bridge + mediapipe + steamvr):
#   --deps / --no-deps  distro packages via sudo/doas (ON unless --no-deps,
#                       also when component flags are given)
#   --driver            scripts/install-driver-linux.sh
#   --bridge, --desktop scripts/install-bridge-linux.sh
#   --mediapipe         scripts/install-mediapipe-linux.sh
#   --steamvr           scripts/install-steamvr-linux.sh
#   --all               driver + bridge + mediapipe + steamvr
#   --start             launch SteamVR afterwards (never by default)
#   --no-build          use prebuilt binaries (exports CBPP_NO_BUILD=1)
#   --uninstall         exec scripts/uninstall-linux.sh instead
# Dependencies: bash, coreutils, sudo or doas (for --deps only); the
#   component scripts list their own.
# Side effects: system packages (with --deps), plus everything the component
#   scripts write (see their headers). Does not stop SteamVR.
# Idempotent: yes; reruns reinstall over the previous per-user install.
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
here="$(cd "${scripts_dir}/.." && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"

do_deps=1 do_driver=0 do_bridge=0 do_mediapipe=0 do_steamvr=0 do_start=0 do_uninstall=0
explicit=0
while [ "$#" -gt 0 ]; do
    explicit=1
    case "$1" in
        --all) do_driver=1 do_bridge=1 do_mediapipe=1 do_steamvr=1 ;;
        --deps) do_deps=1 ;;
        --no-deps) do_deps=0 ;;
        --driver) do_driver=1 ;;
        --bridge) do_bridge=1 ;;
        --mediapipe) do_mediapipe=1 ;;
        --desktop) do_bridge=1 ;;
        --steamvr) do_steamvr=1 ;;
        --start) do_start=1 ;;
        --uninstall) do_uninstall=1 ;;
        --no-build) export CBPP_NO_BUILD=1 ;;
        -h|--help)
            sed -n '2,25p' "${BASH_SOURCE[0]}"
            exit 0 ;;
        *) cbpp_fail "unknown option: $1 (try --help)" ;;
    esac
    shift
done
if [ "$explicit" -eq 0 ]; then
    do_driver=1 do_bridge=1 do_mediapipe=1 do_steamvr=1
fi
if [ "$do_uninstall" -eq 1 ]; then
    exec bash "${here}/scripts/uninstall-linux.sh"
fi

fields="$(cbpp_distro_fields)"
cbpp_log "distro: ${fields%%;*} (package manager: $(printf '%s' "$fields" | cut -d';' -f2))"

if [ "$do_deps" -eq 1 ]; then
    pm="$(printf '%s' "$fields" | cut -d';' -f2)"
    case "$pm" in
        apt)
            cbpp_install_packages build-essential cmake pkg-config libavcodec-dev libavformat-dev \
                libavutil-dev libswscale-dev libvulkan-dev libx11-dev ffmpeg python3 python3-venv \
                python3-pip curl ca-certificates patchelf pulseaudio-utils ;;
        dnf|yum)
            cbpp_install_packages gcc-c++ cmake pkgconf-pkg-config ffmpeg-devel vulkan-devel \
                libX11-devel python3 python3-pip python3-virtualenv curl ca-certificates patchelf pulseaudio-utils ;;
        pacman)
            cbpp_install_packages base-devel cmake pkgconf ffmpeg vulkan-headers libx11 \
                python python-pip curl ca-certificates patchelf libpulse ;;
        apk)
            cbpp_install_packages build-base cmake pkgconf ffmpeg-dev vulkan-headers libx11-dev \
                python3 py3-pip curl ca-certificates patchelf pulseaudio-utils ;;
        zypper)
            cbpp_install_packages gcc-c++ cmake pkg-config ffmpeg-devel vulkan-devel libX11-devel \
                python3 python3-pip curl ca-certificates patchelf pulseaudio-utils ;;
        *) cbpp_warn "unsupported package manager ($pm); install build tools, FFmpeg/Vulkan/X11 dev libs and python3 manually" ;;
    esac
fi

# MediaPipe first: it creates the venv that supplies patchelf for the driver's
# staged FFmpeg libraries.
[ "$do_mediapipe" -eq 1 ] && bash "${here}/scripts/install-mediapipe-linux.sh"
[ "$do_driver" -eq 1 ] && bash "${here}/scripts/install-driver-linux.sh"
if [ "$do_bridge" -eq 1 ]; then
    if [ "${CBPP_NO_BUILD:-0}" = "1" ]; then
        bash "${here}/scripts/install-bridge-linux.sh" --no-build
    else
        bash "${here}/scripts/install-bridge-linux.sh"
    fi
fi
[ "$do_steamvr" -eq 1 ] && bash "${here}/scripts/install-steamvr-linux.sh"
if [ "$do_start" -eq 1 ]; then
    cbpp_start_steamvr || cbpp_warn "could not start SteamVR automatically"
fi

echo
cbpp_log "install complete. Launch Cardboard++ from your applications menu."
