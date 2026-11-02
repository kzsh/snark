#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Root-only. Run by microvm-egress.service (which fcvmd may start through the polkit rule) and at
# the end of net-up.sh. Atomically replaces the FCVM-EGRESS chain with the per-VM egress grants
# listed in $STATE_DIR/egress/rules.
#
# That file is written by fcvmd as the unprivileged service user, so it is parsed as untrusted
# input. One grant per line:
#     <guest-ip> <tcp|udp> <dest-ip> <port>[-<port>]
# guest-ip must be a slot address on the guest bridge. If any line is invalid, nothing from the
# file is applied: the chain is emptied (all grants revoked) and the script fails.
set -euo pipefail
set -f
. "${MICROVM_CONF:-/etc/microvm/microvm.conf}"
STATE_DIR=${STATE_DIR:-/var/lib/microvm}
SLOT_IP_OFFSET=${SLOT_IP_OFFSET:-10}
F="$STATE_DIR/egress/rules"
MAX_LINES=4096
CHAIN=FCVM-EGRESS

if ! iptables -w -n -L "$CHAIN" >/dev/null 2>&1; then
    echo "egress: chain $CHAIN does not exist (microvm-net not started); nothing to do"
    exit 0
fi

octet='(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])'
ip_re="^($octet\.){3}$octet\$"
port_ok() { [[ "$1" =~ ^[1-9][0-9]{0,4}$ ]] && [ "$1" -le 65535 ]; }

apply() { # $1 = rule lines in iptables-restore syntax (may be empty)
    printf '*filter\n:%s - [0:0]\n%sCOMMIT\n' "$CHAIN" "$1" | iptables-restore --noflush --wait
}

rules="" n=0 bad=""
if [ -L "$F" ] || { [ -e "$F" ] && [ ! -f "$F" ]; }; then
    bad="$F is not a regular file"
elif [ -f "$F" ]; then
    lineno=0
    while IFS= read -r line || [ -n "$line" ]; do
        lineno=$((lineno + 1))
        [ "$lineno" -le "$MAX_LINES" ] || { bad="more than $MAX_LINES lines"; break; }
        [[ -z "$line" || "$line" == \#* ]] && continue
        read -r src proto dst ports extra <<<"$line"
        if [ -n "${extra:-}" ] || [ -z "${ports:-}" ]; then bad="line $lineno: wrong number of fields"; break; fi
        [[ "$src" =~ $ip_re ]] || { bad="line $lineno: bad guest address"; break; }
        host_part=${src##*.}
        if [ "${src%.*}" != "$SUBNET_PREFIX" ] || [ "$host_part" -lt "$SLOT_IP_OFFSET" ] ||
           [ "$host_part" -ge $((SLOT_IP_OFFSET + SLOT_COUNT)) ]; then
            bad="line $lineno: guest address is not a slot address"; break
        fi
        [[ "$proto" == tcp || "$proto" == udp ]] || { bad="line $lineno: protocol must be tcp or udp"; break; }
        [[ "$dst" =~ $ip_re ]] || { bad="line $lineno: bad destination address"; break; }
        [ "${dst%.*}" != "$SUBNET_PREFIX" ] || { bad="line $lineno: destination is on the guest bridge"; break; }
        lo=${ports%%-*} hi=${ports#*-}
        if ! port_ok "$lo" || ! port_ok "$hi" || [ "$lo" -gt "$hi" ]; then bad="line $lineno: bad port"; break; fi
        [ "$lo" = "$hi" ] && dport=$lo || dport="$lo:$hi"
        rules+="-A $CHAIN -s $src/32 -d $dst/32 -p $proto -m $proto --dport $dport -j ACCEPT"$'\n'
        n=$((n + 1))
    done < "$F"
fi

if [ -n "$bad" ]; then
    apply ""
    echo "egress: invalid rules file ($bad); all grants revoked" >&2
    exit 1
fi
apply "$rules"
echo "egress: $n grant(s) applied"
