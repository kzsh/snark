#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Remove a snark installation: VMs and their disks, services, firewall rules, code, config, state,
# the Let's Encrypt certificate and the service user. Run as root:  sudo ./setup/uninstall.sh [--yes]
# Safe to run repeatedly and on partial installations.
set -uo pipefail
[ "$(id -u)" = 0 ] || { echo "run as root: sudo $0" >&2; exit 1; }
H=$(cd "$(dirname "$0")" && pwd)
say() { echo -e "\n==> $*"; }

CONF=${SNARK_CONF:-/etc/snark/snark.conf}
STATE_DIR=/var/lib/snark
[ -f "$CONF" ] && . "$CONF"

if [ "${1:-}" != --yes ]; then
    [ -t 0 ] || { echo "this deletes all VMs and their disks; rerun with --yes" >&2; exit 1; }
    read -rp "Delete all snark VMs, their disks, config and state in $STATE_DIR? [y/N] " a
    [ "$a" = y ] || [ "$a" = Y ] || exit 1
fi

say "stopping VMs and services"
# before /opt/snark goes: the VM units' ExecStopPost cleans the jails with scripts from there
systemctl stop 'snark@*' 2>/dev/null
systemctl disable --now snarkd.service snark-net.service snark-egress.service 2>/dev/null

say "network (bridge, taps, firewall chains)"
if [ -f "$CONF" ]; then
    # this script may be the installed copy in /opt/snark/setup; net-down.sh sits next to it either way
    SNARK_CONF=$CONF "$H/net-down.sh"
else
    echo "no $CONF; skipping (bridge name unknown)"
fi
if command -v ufw >/dev/null && ufw status | grep -q 'Status: active'; then
    # rules added by install.sh, matched by their comments; delete from the highest number down so
    # the remaining numbers stay valid
    for n in $(ufw status numbered | grep -E "# (snarkd API|microVM ssh)" | sed -E 's/^\[ *([0-9]+)\].*/\1/' | sort -rn); do
        ufw --force delete "$n" >/dev/null && echo "removed ufw rule $n"
    done
fi

if command -v certbot >/dev/null && [ -d /etc/letsencrypt/live/snark ]; then
    say "Let's Encrypt certificate"
    certbot delete --non-interactive --cert-name snark
fi

say "units, polkit rule, files"
rm -f /etc/systemd/system/{snarkd,snark-net,snark-egress,snark@}.service \
    /etc/polkit-1/rules.d/50-snark.rules /usr/local/bin/snark-top /var/log/snark-selftest.log
systemctl daemon-reload
systemctl reset-failed 'snark@*' snarkd.service snark-net.service snark-egress.service 2>/dev/null
systemctl try-reload-or-restart polkit.service 2>/dev/null
for d in /opt/snark /etc/snark "$STATE_DIR"; do
    # STATE_DIR comes from the config; never take a system directory with it
    case "${d%/}" in ""|/|/var|/var/lib|/srv|/opt|/etc|/usr|/home|/root) echo "refusing to remove '$d'" >&2; continue ;; esac
    [ -e "$d" ] && rm -rf --one-file-system -- "$d" && echo "removed $d"
done

if id snark >/dev/null 2>&1; then
    say "service user"
    userdel snark && echo "removed user snark"
fi
echo -e "\n==> done"
