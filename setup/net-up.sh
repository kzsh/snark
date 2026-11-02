#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Root-only, run at boot by microvm-net.service. Idempotent.
# Creates bridge + a pool of persistent tap devices owned by the service user,
# NAT for guest egress, DNAT host:SSH_PORT_BASE+N -> guest N:22, and isolation rules.
set -euo pipefail
. "${MICROVM_CONF:-/etc/microvm/microvm.conf}"
SVC_USER=${SVC_USER:-microvm}
SUBNET="$SUBNET_PREFIX.0/24"

sysctl -qw net.ipv4.ip_forward=1

# --- bridge + taps -----------------------------------------------------------
# Never deletes taps (running VMs hold them open); only creates what is missing.
ip link show "$BRIDGE" >/dev/null 2>&1 || ip link add "$BRIDGE" type bridge
ip addr replace "$GATEWAY_IP/24" dev "$BRIDGE"
ip link set "$BRIDGE" up
sysctl -qw "net.ipv6.conf.$BRIDGE.disable_ipv6=1" || true
SVC_UID=$(id -u "$SVC_USER")
for ((i = 0; i < SLOT_COUNT; i++)); do
    t="fctap$i"
    # jailer mode: only that slot's jailed uid may open the tap; otherwise the service user
    if [ "${USE_JAILER:-0}" = 1 ]; then owner=$((JAIL_UID_BASE + i)); else owner=$SVC_UID; fi
    if ip link show "$t" >/dev/null 2>&1; then
        cur="$(cat "/sys/class/net/$t/owner" 2>/dev/null):$(cat "/sys/class/net/$t/group" 2>/dev/null)"
        if [ "$cur" != "$owner:-1" ]; then
            if ip link show "$t" | grep -q NO-CARRIER; then
                ip link del "$t"          # wrong owner and unused: recreate below
            else
                echo "WARNING: $t is in use with owner $cur (want $owner); leaving it" >&2
            fi
        fi
    fi
    ip link show "$t" >/dev/null 2>&1 || ip tuntap add dev "$t" mode tap user "$owner"
    ip link set "$t" master "$BRIDGE"
    bridge link set dev "$t" isolated on       # no guest<->guest L2 traffic
    ip link set "$t" up
done

# firewall chains are rebuilt from scratch every run
IPT_ONLY=1 "$(dirname "$0")/net-down.sh"

# --- filter --------------------------------------------------------------------
# Traffic *to* guests: only replies, and the DNATed ssh port.
# Traffic *from* guests: replies to inbound ssh pass; everything a guest originates is checked on
# every packet (not only NEW), so revoking a LAN grant also cuts connections that are already open.
# Private destinations pass only through a grant in FCVM-EGRESS (filled by egress-apply.sh from
# fcvmd's per-VM grants); the internet is reachable without restriction for now.
iptables -N FCVM-EGRESS
iptables -N FCVM-FWD
iptables -A FCVM-FWD -o "$BRIDGE" -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
iptables -A FCVM-FWD -i "$BRIDGE" -m conntrack --ctstate ESTABLISHED --ctdir REPLY -j ACCEPT
iptables -A FCVM-FWD -i "$BRIDGE" -p icmp -m conntrack --ctstate RELATED -j ACCEPT
if [ "${NET_SSH_NEWCONN_PER_MIN:-0}" -gt 0 ]; then
    iptables -A FCVM-FWD -o "$BRIDGE" -p tcp --dport 22 -m conntrack --ctstate DNAT,NEW \
        -m hashlimit --hashlimit-name fcvm-ssh --hashlimit-mode srcip,dstip \
        --hashlimit-above "$NET_SSH_NEWCONN_PER_MIN/minute" --hashlimit-burst "$NET_SSH_NEWCONN_PER_MIN" -j DROP
fi
iptables -A FCVM-FWD -o "$BRIDGE" -p tcp --dport 22 -m conntrack --ctstate DNAT -j ACCEPT
iptables -A FCVM-FWD -i "$BRIDGE" -o "$BRIDGE" -j DROP
iptables -A FCVM-FWD -i "$BRIDGE" -j FCVM-EGRESS
if [ "${BLOCK_PRIVATE_NETS:-1}" = 1 ]; then
    for n in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 169.254.0.0/16 100.64.0.0/10 224.0.0.0/4; do
        iptables -A FCVM-FWD -i "$BRIDGE" -d "$n" -j DROP
    done
fi
iptables -A FCVM-FWD -i "$BRIDGE" -j ACCEPT
iptables -A FCVM-FWD -j DROP
iptables -I FORWARD 1 -i "$BRIDGE" -j FCVM-FWD
iptables -I FORWARD 1 -o "$BRIDGE" -j FCVM-FWD

# guests may not talk to host services at all (only replies to host-initiated traffic)
iptables -N FCVM-IN
iptables -A FCVM-IN -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
iptables -A FCVM-IN -j DROP
iptables -I INPUT 1 -i "$BRIDGE" -j FCVM-IN

# API flood ceiling (never applies to loopback)
iptables -N FCVM-API
if [ "${NET_API_NEWCONN_PER_MIN:-0}" -gt 0 ]; then
    iptables -A FCVM-API -p tcp --dport "$API_PORT" -m conntrack --ctstate NEW \
        -m hashlimit --hashlimit-name fcvm-api --hashlimit-mode srcip \
        --hashlimit-above "$NET_API_NEWCONN_PER_MIN/minute" --hashlimit-burst "$NET_API_NEWCONN_PER_MIN" -j DROP
fi
iptables -I INPUT 1 ! -i lo -p tcp --dport "$API_PORT" -j FCVM-API

# --- nat -----------------------------------------------------------------------
iptables -t nat -N FCVM-DNAT
for ((i = 0; i < SLOT_COUNT; i++)); do
    iptables -t nat -A FCVM-DNAT -p tcp --dport $((SSH_PORT_BASE + i)) \
        -j DNAT --to-destination "$SUBNET_PREFIX.$((SLOT_IP_OFFSET + i)):22"
done
iptables -t nat -I PREROUTING 1 ! -i "$BRIDGE" -m addrtype --dst-type LOCAL -j FCVM-DNAT
iptables -t nat -I OUTPUT 1 ! -d 127.0.0.0/8 -m addrtype --dst-type LOCAL -j FCVM-DNAT
iptables -t nat -N FCVM-SNAT
iptables -t nat -A FCVM-SNAT -s "$SUBNET" ! -o "$BRIDGE" -j MASQUERADE
iptables -t nat -I POSTROUTING 1 -j FCVM-SNAT

"$(dirname "$0")/egress-apply.sh" || echo "WARNING: egress grants not applied; guests have no LAN access" >&2

echo "microvm network up: $BRIDGE $GATEWAY_IP/24, $SLOT_COUNT taps, ssh ports $SSH_PORT_BASE-$((SSH_PORT_BASE + SLOT_COUNT - 1))"
