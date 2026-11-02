#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# First-boot / every-boot guest configuration for microvm-host VMs.
# All per-VM settings arrive on the kernel command line as fcvm.* parameters:
#   fcvm.ip=172.30.0.10/24 fcvm.gw=172.30.0.1 fcvm.dns=1.1.1.1,9.9.9.9
#   fcvm.hostname=vm-abc fcvm.user=debian fcvm.key=<base64 of authorized_keys line>
set -eu

arg() {
    for w in $(cat /proc/cmdline); do
        case "$w" in "$1="*) printf '%s\n' "${w#*=}"; return 0 ;; esac
    done
    return 0
}

log() { echo "fcvm-init: $*" > /dev/console 2>/dev/null || true; }

IP=$(arg fcvm.ip)
GW=$(arg fcvm.gw)
DNS=$(arg fcvm.dns)
HN=$(arg fcvm.hostname)
USERNAME=$(arg fcvm.user)
KEY_B64=$(arg fcvm.key)
: "${USERNAME:=debian}"

# --- hostname ---------------------------------------------------------------
if [ -n "$HN" ]; then
    echo "$HN" > /etc/hostname
    hostname "$HN" || true
    if grep -q '^127\.0\.1\.1' /etc/hosts; then
        sed -i "s/^127\.0\.1\.1.*/127.0.1.1 $HN/" /etc/hosts
    else
        echo "127.0.1.1 $HN" >> /etc/hosts
    fi
fi

# --- network (systemd-networkd, runtime config) -----------------------------
if [ -n "$IP" ]; then
    mkdir -p /run/systemd/network
    {
        echo "[Match]"
        echo "Name=eth0"
        echo "[Network]"
        echo "Address=$IP"
        [ -n "$GW" ] && echo "Gateway=$GW"
        for d in $(echo "$DNS" | tr ',' ' '); do echo "DNS=$d"; done
        echo "LinkLocalAddressing=no"
        echo "IPv6AcceptRA=no"
    } > /run/systemd/network/10-fcvm-eth0.network
fi

# --- user + authorized key --------------------------------------------------
if ! id "$USERNAME" >/dev/null 2>&1; then
    useradd -m -s /bin/bash -G sudo "$USERNAME"
    log "created user $USERNAME"
fi
echo "$USERNAME ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/90-fcvm
chmod 0440 /etc/sudoers.d/90-fcvm
if [ -n "$KEY_B64" ]; then
    HOME_DIR=$(getent passwd "$USERNAME" | cut -d: -f6)
    install -d -m 0700 -o "$USERNAME" -g "$USERNAME" "$HOME_DIR/.ssh"
    echo "$KEY_B64" | base64 -d > "$HOME_DIR/.ssh/authorized_keys"
    chown "$USERNAME:$USERNAME" "$HOME_DIR/.ssh/authorized_keys"
    chmod 0600 "$HOME_DIR/.ssh/authorized_keys"
fi

# --- ssh host key (unique per VM, generated on first boot): Ed25519 only -----
rm -f /etc/ssh/ssh_host_rsa_key* /etc/ssh/ssh_host_ecdsa_key* /etc/ssh/ssh_host_dsa_key*
[ -s /etc/ssh/ssh_host_ed25519_key ] || ssh-keygen -q -t ed25519 -N '' -C "root@${HN:-fcvm}" -f /etc/ssh/ssh_host_ed25519_key
log "configured"
