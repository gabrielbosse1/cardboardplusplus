# lib/firewall.sh: unified Linux firewall provisioning for Cardboard++.
#
# Source-only (`source scripts/lib/firewall.sh`); sourcing defines the
# functions below and has no side effects. One entry point for every Linux
# firewall backend: the functions detect which firewall manager is present
# and active (ufw, firewalld, nftables, iptables) and open/close the same
# inbound UDP ports through it. Windows keeps its own single mechanism
# (netsh advfirewall in the Inno/dev installers, WiX FirewallException in
# the MSI) -- this lib is the Linux counterpart, not a replacement.
#
# Ports: the LAN-facing inbound ports the Android phone connects to, all
# UDP: 42070 discovery (phone -> driver), 42071 telemetry (phone -> bridge),
# 42072 camera (phone -> bridge), 42077 phone microphone (phone -> bridge).
# The PC -> phone ports (42069 video, 42076 PC audio) are outbound and need
# no rule, and the loopback-only ports (42073 MediaPipe sidecar, 42074
# sensor bridge -> driver, TCP 42075 settings bridge -> driver, 8567 control
# plane) are never reached over the LAN. The port list can be overridden
# with CBPP_FW_PORTS ("42070 42071 42072 42077" by default).
#
# Backend detection: an active manager wins over raw kernel tools.
# ufw active -> ufw; firewalld running -> firewalld; then nft (the modern
# kernel-level tool, covers IPv4+IPv6 in one rule), then iptables (legacy).
# If no manager is active there is nothing blocking the ports, so the
# functions report that and do nothing.
#
# Privilege: ufw/firewalld/nft/iptables all need root; the helpers escalate
# with sudo/doas when needed and return non-zero when escalation is
# impossible. Installers treat this as best-effort (warn and continue),
# matching the Windows installers' IgnoreFailure parity.
#
# Idempotent: yes; re-opening an already-open port is a no-op on every
# backend (ufw reports "skipping existing rule", firewalld is queried
# first, nft/iptables are checked before adding).
# Dependencies: bash 4+; ufw / firewall-cmd / nft / iptables (whichever is
#   present and active). OS: Linux.
# Used by: scripts/install-bridge-linux.sh, scripts/uninstall-linux.sh,
#   scripts/open-firewall-ports.sh.

# Prints the port list to open (space-separated, e.g. "42070 42071 42072 42077").
cbpp_fw_ports() {
    printf '%s' "${CBPP_FW_PORTS:-42070 42071 42072 42077}"
}

# Prints the firewall backend to use: ufw | firewalld | nft | iptables | none.
# Active managers win (ufw status active, firewalld running); otherwise the
# raw kernel tools are used. "none" means no firewall tool is present, so
# nothing can be blocking the ports.
cbpp_fw_backend() {
    local be
    if cbpp_has_cmd ufw && cbpp_fw_as_root ufw status 2>/dev/null | grep -q 'Status: active'; then
        be=ufw
    elif cbpp_has_cmd firewall-cmd && [ "$(cbpp_fw_as_root firewall-cmd --state 2>/dev/null)" = "running" ]; then
        be=firewalld
    elif cbpp_has_cmd nft; then
        be=nft
    elif cbpp_has_cmd iptables; then
        be=iptables
    else
        be=none
    fi
    printf '%s' "$be"
}

# Runs a command with root privileges (directly, via sudo, or via doas).
# Returns the command's exit code, or 1 when escalation is impossible.
cbpp_fw_as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif cbpp_has_cmd sudo; then
        sudo "$@"
    elif cbpp_has_cmd doas; then
        doas "$@"
    else
        return 1
    fi
}

# Opens the inbound UDP ports for the phone. Returns 0 when every port is
# open (or was already open, or no firewall exists to open anything in),
# non-zero when a port could not be opened. Logs one line per port.
cbpp_fw_open_ports() {
    local be port rc=0
    be="$(cbpp_fw_backend)"
    case "$be" in
        ufw)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root ufw allow "$port/udp" >/dev/null 2>&1; then
                    cbpp_log "ufw: allowed inbound UDP $port"
                else
                    cbpp_warn "ufw: could not allow inbound UDP $port"
                    rc=1
                fi
            done
            ;;
        firewalld)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root firewall-cmd --query-port="$port/udp" >/dev/null 2>&1; then
                    cbpp_log "firewalld: inbound UDP $port already allowed"
                elif cbpp_fw_as_root firewall-cmd --permanent --add-port="$port/udp" >/dev/null 2>&1; then
                    # Reload so the permanent rule applies to a running
                    # firewalld; harmless (ignored) when it is stopped.
                    cbpp_fw_as_root firewall-cmd --reload >/dev/null 2>&1 || true
                    cbpp_log "firewalld: allowed inbound UDP $port"
                else
                    cbpp_warn "firewalld: could not allow inbound UDP $port"
                    rc=1
                fi
            done
            ;;
        nft)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root nft list ruleset 2>/dev/null | grep -Fq "dport $port"; then
                    cbpp_log "nftables: inbound UDP $port already allowed"
                    continue
                fi
                # Table/chain creation is best-effort (they may already
                # exist, e.g. under the iptables-nft backend); only the
                # rule itself is a real success/failure signal.
                cbpp_fw_as_root nft add table inet filter >/dev/null 2>&1 || true
                cbpp_fw_as_root nft add chain inet filter input \
                    type filter hook input priority 0 policy accept >/dev/null 2>&1 || true
                if cbpp_fw_as_root nft add rule inet filter input udp dport "$port" accept >/dev/null 2>&1; then
                    cbpp_log "nftables: allowed inbound UDP $port"
                else
                    cbpp_warn "nftables: could not allow inbound UDP $port"
                    rc=1
                fi
            done
            ;;
        iptables)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root iptables -C INPUT -p udp --dport "$port" -j ACCEPT >/dev/null 2>&1; then
                    cbpp_log "iptables: inbound UDP $port already allowed"
                elif cbpp_fw_as_root iptables -I INPUT 1 -p udp --dport "$port" -j ACCEPT >/dev/null 2>&1; then
                    # ufw/firewalld rules cover both stacks; mirror the
                    # rule on IPv6 when the tool is available (best-effort:
                    # a system without IPv6 simply ignores the attempt).
                    cbpp_fw_as_root ip6tables -I INPUT 1 -p udp --dport "$port" -j ACCEPT >/dev/null 2>&1 || true
                    cbpp_log "iptables: allowed inbound UDP $port"
                else
                    cbpp_warn "iptables: could not allow inbound UDP $port"
                    rc=1
                fi
            done
            ;;
        none)
            cbpp_log "no firewall manager found; inbound UDP ports are not blocked"
            ;;
    esac
    return $rc
}

# Removes the inbound UDP ports opened by cbpp_fw_open_ports (uninstall
# mirror). Best-effort: a port that is already absent or could not be
# deleted is a warning, not an error -- the rule set is only being
# cleaned up, never required. Returns 0 unless no privilege is available
# at all, in which case it returns 1 so the caller can warn.
cbpp_fw_close_ports() {
    local be port rc=0
    be="$(cbpp_fw_backend)"
    [ "$be" != "none" ] || { cbpp_log "no firewall manager found; nothing to remove"; return 0; }
    case "$be" in
        ufw)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root ufw delete allow "$port/udp" >/dev/null 2>&1; then
                    cbpp_log "ufw: removed inbound UDP $port rule"
                else
                    cbpp_warn "ufw: inbound UDP $port rule absent or not removable"
                fi
            done
            ;;
        firewalld)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root firewall-cmd --permanent --remove-port="$port/udp" >/dev/null 2>&1; then
                    cbpp_fw_as_root firewall-cmd --reload >/dev/null 2>&1 || true
                    cbpp_log "firewalld: removed inbound UDP $port rule"
                else
                    cbpp_warn "firewalld: inbound UDP $port rule absent or not removable"
                fi
            done
            ;;
        nft)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root nft delete rule inet filter input udp dport "$port" accept >/dev/null 2>&1; then
                    cbpp_log "nftables: removed inbound UDP $port rule"
                else
                    cbpp_warn "nftables: inbound UDP $port rule absent or not removable"
                fi
            done
            ;;
        iptables)
            for port in $(cbpp_fw_ports); do
                if cbpp_fw_as_root iptables -C INPUT -p udp --dport "$port" -j ACCEPT >/dev/null 2>&1; then
                    cbpp_fw_as_root iptables -D INPUT -p udp --dport "$port" -j ACCEPT >/dev/null 2>&1 || true
                    cbpp_fw_as_root ip6tables -D INPUT -p udp --dport "$port" -j ACCEPT >/dev/null 2>&1 || true
                    cbpp_log "iptables: removed inbound UDP $port rule"
                else
                    cbpp_warn "iptables: inbound UDP $port rule absent or not removable"
                fi
            done
            ;;
    esac
    return $rc
}
