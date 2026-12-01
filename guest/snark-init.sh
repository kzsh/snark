#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# First-boot / every-boot guest configuration for snark VMs.
# All per-VM settings arrive on the kernel command line as snark.* parameters:
#   snark.ip=172.30.0.10/24 snark.gw=172.30.0.1 snark.dns=1.1.1.1,9.9.9.9
#   snark.hostname=vm-abc snark.user=debian snark.key=<base64 of authorized_keys line>
set -eu

arg() {
    for w in $(cat /proc/cmdline); do
        case "$w" in "$1="*) printf '%s\n' "${w#*=}"; return 0 ;; esac
    done
    return 0
}

log() { echo "snark-init: $*" > /dev/console 2>/dev/null || true; }

IP=$(arg snark.ip)
GW=$(arg snark.gw)
DNS=$(arg snark.dns)
HN=$(arg snark.hostname)
USERNAME=$(arg snark.user)
KEY_B64=$(arg snark.key)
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
    } > /run/systemd/network/10-snark-eth0.network
fi

# --- user + authorized key --------------------------------------------------
if ! id "$USERNAME" >/dev/null 2>&1; then
    useradd -m -s /bin/bash -G sudo "$USERNAME"
    log "created user $USERNAME"
fi
echo "$USERNAME ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/90-snark
chmod 0440 /etc/sudoers.d/90-snark
if [ -n "$KEY_B64" ]; then
    HOME_DIR=$(getent passwd "$USERNAME" | cut -d: -f6)
    install -d -m 0700 -o "$USERNAME" -g "$USERNAME" "$HOME_DIR/.ssh"
    echo "$KEY_B64" | base64 -d > "$HOME_DIR/.ssh/authorized_keys"
    chown "$USERNAME:$USERNAME" "$HOME_DIR/.ssh/authorized_keys"
    chmod 0600 "$HOME_DIR/.ssh/authorized_keys"
fi

# --- environment (every boot: `snark update` rewrites the seed while the VM is stopped) ---------
# pam_env's /etc/environment wiring is no longer guaranteed in Debian images: without these
# lines nothing ever reads /etc/environment, so wire it here rather than trust the image.
for f in /etc/pam.d/common-session /etc/pam.d/common-session-noninteractive;
    do
    grep -q 'pam_env.so readenv=1 userenv=1' "$f" 2>/dev/null ||
        printf 'session\trequired\tpam_env.so readenv=1 userenv=1\n' >>"$f"
done
if [ -f /etc/snark-env ]; then
    install -m 0644 /etc/snark-env /etc/environment
fi

# --- ssh host key (unique per VM, generated on first boot): Ed25519 only -----
rm -f /etc/ssh/ssh_host_rsa_key* /etc/ssh/ssh_host_ecdsa_key* /etc/ssh/ssh_host_dsa_key*
[ -s /etc/ssh/ssh_host_ed25519_key ] || ssh-keygen -q -t ed25519 -N '' -C "root@${HN:-snark}" -f /etc/ssh/ssh_host_ed25519_key
log "configured"
