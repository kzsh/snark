#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Root-only. Removes everything net-up.sh created. Safe to run repeatedly.
set -uo pipefail
. "${SNARK_CONF:-/etc/snark/snark.conf}"

del_jumps() { # table chain target
    while iptables -t "$1" -S "$2" 2>/dev/null | grep -q -- "-j $3\$"; do
        rule=$(iptables -t "$1" -S "$2" | grep -- "-j $3\$" | head -1 | sed "s/^-A /-D /")
        eval iptables -t "$1" "$rule" || break
    done
    iptables -t "$1" -F "$3" 2>/dev/null; iptables -t "$1" -X "$3" 2>/dev/null
}
del_jumps filter FORWARD SNARK-FWD
iptables -F SNARK-EGRESS 2>/dev/null; iptables -X SNARK-EGRESS 2>/dev/null
del_jumps filter INPUT SNARK-IN
del_jumps filter INPUT SNARK-API
del_jumps nat PREROUTING SNARK-DNAT
del_jumps nat OUTPUT SNARK-DNAT
del_jumps nat POSTROUTING SNARK-SNAT

[ "${IPT_ONLY:-0}" = 1 ] && exit 0
for t in $(ip -o link show | awk -F': ' '{print $2}' | cut -d@ -f1 | grep '^fctap[0-9]*$'); do
    ip link del "$t" 2>/dev/null
done
ip link del "$BRIDGE" 2>/dev/null
exit 0
