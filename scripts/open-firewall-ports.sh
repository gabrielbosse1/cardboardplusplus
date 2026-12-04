#!/usr/bin/env bash
# open-firewall-ports.sh: opens (or, with --remove, closes) the Cardboard++
# inbound UDP ports on Linux through whatever firewall is active.
#
# This is the single entry point for every Linux firewall: it detects the
# active backend (ufw, firewalld, nftables, iptables) and applies the same
# rules through it, so there is one way to do it for all of them. Windows
# needs no equivalent: its installers open the ports with netsh directly.
#
# Options: --remove            close the ports instead of opening them
#          --ports "42070 42071 42072 42077"  override the port list (default
#                                discovery 42070, telemetry 42071, camera
#                                42072 and phone mic 42077 -- the ports the
#                                Android phone connects to on the LAN)
#          -h|--help            show this help
# Inputs: CBPP_FW_PORTS (same as --ports).
# Side effects: firewall rules (needs root; escalates via sudo/doas).
# Dependencies: bash, coreutils; ufw / firewall-cmd / nft / iptables.
# OS: Linux. Idempotent: yes. Exit: 0 when the ports are open/closed (or
# nothing needed doing), 1 when a change could not be applied.
set -euo pipefail
scripts_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/linux-common.sh
source "${scripts_dir}/lib/linux-common.sh"
# shellcheck source=lib/firewall.sh
source "${scripts_dir}/lib/firewall.sh"

mode=open
ports=""
usage() {
    sed -n '2,17p' "${BASH_SOURCE[0]}"
}
while [ "$#" -gt 0 ]; do
    case "$1" in
        --remove) mode=close ;;
        --ports)
            [ "$#" -ge 2 ] || { cbpp_fail "--ports needs a value (e.g. \"42071 42072\")"; }
            ports="$2"; shift ;;
        -h|--help) usage; exit 0 ;;
        *) cbpp_fail "unknown option: $1 (try --help)" ;;
    esac
    shift
done
[ -n "$ports" ] && export CBPP_FW_PORTS="$ports"

if [ "$mode" = "close" ]; then
    cbpp_fw_close_ports
else
    cbpp_fw_open_ports
fi
