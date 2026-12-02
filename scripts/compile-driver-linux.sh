#!/usr/bin/env bash
# compile-driver-linux.sh: builds the Linux SteamVR driver (.so) with CMake.
#
# Locates SteamVR's openvr_api.so (native, Flatpak, Snap), uses dxc from PATH
# or downloads DirectXShaderCompiler into the per-user data dir, then
# configures and builds driver_cardboardplusplus/ (Release), passing the CMake
# variables CBPP_OPENVR_DIR and CBPP_DXC_EXE.
# It does not bake DriverVersion.h; run scripts/bake-driver-version.sh first
# for a numbered build (otherwise the committed "dev" is reported).
#
# Inputs: OPENVR_DIR (optional, SteamVR root); extra arguments are passed to
#   the CMake configure step.
# Output: driver_cardboardplusplus/build/libdriver_cardboardplusplus.so.
# Side effects: CMake build tree in driver_cardboardplusplus/build/; dxc
#   download into ${XDG_DATA_HOME:-~/.local/share}/CardboardPlusPlus/dxc/ when missing.
# Dependencies: bash, cmake, a C++17 compiler, pkg-config, FFmpeg + Vulkan +
#   X11 dev packages (scripts/install-linux.sh --deps installs them), curl
#   or wget for the dxc download.
# Idempotent: yes (incremental CMake build).
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
here="$(cd "${scripts_dir}/.." && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"

build="${here}/driver_cardboardplusplus/build"
openvr="$(cbpp_find_openvr_dir 2>/dev/null || true)"
[ -n "$openvr" ] || cbpp_fail "SteamVR not found. Set OPENVR_DIR to a directory containing bin/linux64/openvr_api.so"

dxc=""
if cbpp_has_cmd dxc; then
    dxc="$(command -v dxc)"
else
    data_dir="$(cbpp_data_dir)"
    dxc="${data_dir}/dxc/dxc"
    if [ ! -x "$dxc" ]; then
        cbpp_log "dxc not found — downloading DirectXShaderCompiler"
        url="https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.9.2609/linux_dxc_2026_09_28.x86_x64.tar.gz"
        archive="$(mktemp)"
        cbpp_download "$url" "$archive"
        mkdir -p "${data_dir}/dxc"
        tar -xzf "$archive" -C "${data_dir}/dxc"
        rm -f "$archive"
        found="$(find "${data_dir}/dxc" -type f -name dxc | head -1)"
        [ -n "$found" ] || cbpp_fail "dxc archive did not contain a dxc binary"
        dxc="$found"
        chmod +x "$dxc"
    fi
fi
cbpp_log "dxc: $dxc"
cbpp_log "openvr: $openvr"

cmake -S "${here}/driver_cardboardplusplus" -B "$build" -DCMAKE_BUILD_TYPE=Release \
    -DCBPP_OPENVR_DIR="${openvr}/bin/linux64" -DCBPP_DXC_EXE="$dxc" "$@"
cmake --build "$build" --parallel "$(nproc 2>/dev/null || echo 2)"

echo "Built: $build/libdriver_cardboardplusplus.so"
echo "Install: bash scripts/install-driver-linux.sh (or scripts/install-linux.sh --all)"
