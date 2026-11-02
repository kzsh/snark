#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Firewall test: runs setup/net-up.sh and setup/egress-apply.sh in a throwaway network namespace
# and checks guest isolation, LAN egress grants and revocation with real connections.
# Needs no changes to the host. As root it uses unshare; otherwise bubblewrap (bwrap) with
# unprivileged user namespaces. Requires iptables, iproute2, python3.
set -u
H=$(cd "$(dirname "$0")" && pwd)
# The host's LAN address inside the test namespaces; LAN peers and gateway are .5, .6 and .1 of its
# /24. It must be private and outside the VM subnet, or the isolation checks test nothing.
lan_ok() {
    [[ ${SNARK_TEST_LAN_IP:-} =~ ^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})$ ]] || return 1
    local a=${BASH_REMATCH[1]} b=${BASH_REMATCH[2]} c=${BASH_REMATCH[3]} d=${BASH_REMATCH[4]}
    ((b <= 255 && c <= 255 && d > 1 && d < 255 && d != 5 && d != 6)) || return 1
    ((a == 10 || (a == 192 && b == 168) || (a == 172 && b >= 16 && b <= 31))) || return 1
    ! ((a == 172 && b == 30 && c == 0))
}
if ! lan_ok; then
    echo "set SNARK_TEST_LAN_IP to a private IPv4 address outside 172.30.0.0/24 whose last octet is" \
        "not 0, 1, 5, 6 or 255, e.g. SNARK_TEST_LAN_IP=192.168.77.10 $0" >&2
    exit 2
fi
export SNARK_TEST_LAN_IP
res=$(mktemp); trap 'rm -f "$res"' EXIT
export RESULT_FILE=$res
if [ "$(id -u)" = 0 ]; then
    unshare --net --pid --fork --mount-proc "$H/firewall/run.sh"
elif command -v bwrap >/dev/null; then
    bwrap --die-with-parent --unshare-user --unshare-net --unshare-pid --uid 0 --cap-add ALL \
        --dev-bind / / --proc /proc --bind /tmp /tmp "$H/firewall/run.sh"
else
    echo "needs root or bwrap" >&2; exit 2
fi
fails=$(cat "$res" 2>/dev/null); [ "${fails:-x}" = 0 ]
