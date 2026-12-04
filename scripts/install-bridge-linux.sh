#!/usr/bin/env bash
# install-bridge-linux.sh: installs the bridge (cardboard-bridge-svc) on Linux.
#
# Builds the bridge with cargo (unless --no-build), copies
# the binary, stages the MediaPipe sidecar script + hand model, and refreshes
# the desktop launcher entry.
#
# Options: --no-build (use an existing binary; the build is always
#   --release). Inputs: CBPP_BRIDGE_BIN overrides the binary path
#   (scripts/install-linux.sh maps CBPP_NO_BUILD=1 to --no-build).
# Output: ~/.local/bin/cardboard-bridge-svc; mediapipe_server.py,
#   models/hand_landmarker.task and (when a built driver .so exists, or
#   CBPP_DRIVER_SO points at one) a driver bundle in driver/ for the in-app
#   Install button, all under ${XDG_DATA_HOME:-~/.local/share}/CardboardPlusPlus/.
# Side effects: cargo build output in bridge/target/; .desktop entry + icons;
#   firewall rules for the phone's inbound UDP ports (best-effort).
# Dependencies: bash, coreutils; cargo (Rust stable) unless --no-build;
#   ufw/firewall-cmd/nft/iptables (whichever is active, best-effort).
# Idempotent: yes (overwrites the installed copies).
# OS: Linux (bash 4+). Working directory: any; paths resolve from this script.
# All installs are per-user (no root) unless noted.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
here="$(cd "${scripts_dir}/.." && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"
# shellcheck source=lib/firewall.sh
source "${scripts_dir}/lib/firewall.sh"

no_build=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --no-build) no_build=1 ;;
        *) cbpp_fail "unknown option: $1" ;;
    esac
    shift
done

bin_dir="$(cbpp_bin_dir)"
data_dir="$(cbpp_data_dir)"
mkdir -p "$bin_dir" "$data_dir/models"

if [ "$no_build" -eq 0 ]; then
    if ! cbpp_has_cmd cargo; then
        cbpp_warn "cargo not on PATH; install Rust (https://rustup.rs) or use --no-build with a prebuilt binary"
    else
        cbpp_log "building bridge (cargo build --release)…"
        cargo build --release --manifest-path "${here}/bridge/Cargo.toml"
    fi
fi

src=""
if [ -n "${CBPP_BRIDGE_BIN:-}" ] && [ -x "$CBPP_BRIDGE_BIN" ]; then
    src="$CBPP_BRIDGE_BIN"
fi
if [ -z "$src" ]; then
    for candidate in \
        "${here}/bridge/target/release/cardboard-bridge-svc" \
        "${here}/bridge/target/debug/cardboard-bridge-svc"; do
        [ -x "$candidate" ] && { src="$candidate"; break; }
    done
fi
if [ -z "$src" ]; then
    cbpp_fail "bridge binary not found; build it first: cargo build --release --manifest-path bridge/Cargo.toml"
fi
cp "$src" "${bin_dir}/cardboard-bridge-svc"
chmod +x "${bin_dir}/cardboard-bridge-svc"
cbpp_log "installed ${bin_dir}/cardboard-bridge-svc"

cp "${here}/bridge/crates/cardboard-bridge/mediapipe_server.py" "${data_dir}/mediapipe_server.py"
cp "${here}/bridge/crates/cardboard-bridge/models/hand_landmarker.task" "${data_dir}/models/hand_landmarker.task"
cbpp_log "staged MediaPipe sidecar + model in ${data_dir}"

# Stage a self-contained driver bundle so the in-app Install button works
# without a checkout (curl-installed bridge) and without these scripts.
driver_so="${CBPP_DRIVER_SO:-${here}/driver_cardboardplusplus/build/libdriver_cardboardplusplus.so}"
if [ -f "$driver_so" ]; then
    mkdir -p "${data_dir}/driver/resources"
    cp "$driver_so" "${data_dir}/driver/driver_cardboardplusplus.so"
    cp "${here}/driver_cardboardplusplus/resources/driver.vrdrivermanifest" "${data_dir}/driver/driver.vrdrivermanifest"
    cp -r "${here}/driver_cardboardplusplus/resources/." "${data_dir}/driver/resources/"
    cbpp_log "staged driver bundle in ${data_dir}/driver"
else
    cbpp_warn "driver bundle not staged; install the driver with scripts/install-linux.sh --driver to enable the in-app Install button"
fi

cbpp_install_desktop_entry "$here"

if cbpp_has_cmd ffmpeg; then
    cbpp_log "ffmpeg found: $(ffmpeg -version 2>/dev/null | head -1)"
else
    cbpp_warn "ffmpeg not found — preview stays dark. Install it with --deps or your package manager."
fi

# The phone reaches the PC over the LAN on UDP 42070 (discovery), 42071
# (telemetry), 42072 (camera) and 42077 (mic). Open those inbound ports in
# whatever Linux firewall is active, through the unified helper
# (ufw/firewalld/nftables/iptables).
# Best-effort: a system with no firewall (or without root) still installs.
cbpp_fw_open_ports || cbpp_warn "firewall: inbound UDP 42070/42071/42072/42077 not opened — run scripts/open-firewall-ports.sh as root, or allow them manually"

echo
cbpp_log "bridge installed. Launch from the applications menu, or: ${bin_dir}/cardboard-bridge-svc"
