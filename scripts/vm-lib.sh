# SPDX-License-Identifier: Apache-2.0
# shellcheck shell=bash
# Common helpers for vm-*.sh. Each VM has a metadata directory containing params.env:
#   VM_ID SLOT IMAGE VCPUS MEM_MIB DISK_GIB GUEST_USER
#
# USE_JAILER=1: firecracker runs via the jailer in systemd unit microvm@<id>.service (started through
#   a polkit rule), as uid/gid JAIL_UID_BASE+SLOT, chrooted to $STATE_DIR/jail/firecracker/<id>/root.
#   Disk/kernel/config live in that chroot ("RUN_DIR"); keys/state/logs stay in the metadata dir.
# USE_JAILER=0: firecracker runs directly as the service user; RUN_DIR is the metadata dir.
set -euo pipefail

CONF=${MICROVM_CONF:-/etc/microvm/microvm.conf}
[ -f "$CONF" ] && . "$CONF"
_HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
MICROVM_HOME=${MICROVM_HOME:-$_HERE}
[ -x "$MICROVM_HOME/bin/firecracker" ] || MICROVM_HOME=$_HERE
STATE_DIR=${STATE_DIR:-/var/lib/microvm}
FIRECRACKER=${FIRECRACKER:-$MICROVM_HOME/bin/firecracker}
BOOT_TIMEOUT=${BOOT_TIMEOUT:-120}
USE_JAILER=${USE_JAILER:-0}
JAIL_UID_BASE=${JAIL_UID_BASE:-900000}

die() { echo "ERROR: $*" >&2; exit 1; }
log() { echo "[$(date -u +%T)] $*"; }

load_vm() {
    VM_DIR=$(cd "${1:?vm dir required}" && pwd)
    [ -f "$VM_DIR/params.env" ] || die "no params.env in $VM_DIR"
    . "$VM_DIR/params.env"
    [ "${NO_NETWORK:-0}" = 1 ] && SLOT=""   # dev/testing without host networking
    if [ -n "${SLOT:-}" ]; then
        GUEST_IP="$SUBNET_PREFIX.$((SLOT_IP_OFFSET + SLOT))"
        TAP="fctap$SLOT"
        SSH_PORT=$((SSH_PORT_BASE + SLOT))
        GUEST_MAC=$(printf '06:00:ac:1e:%02x:%02x' $(((SLOT >> 8) & 255)) $((SLOT & 255)))
    fi
    UNIT="microvm@$VM_ID.service"
    if [ "$USE_JAILER" = 1 ]; then
        [ -n "${SLOT:-}" ] || die "jailer mode requires a slot"
        VM_UID=$((JAIL_UID_BASE + SLOT))
        JAIL_DIR="$STATE_DIR/jail/firecracker/$VM_ID"
        RUN_DIR="$JAIL_DIR/root"
        IN_JAIL=""                       # paths as seen by firecracker inside the chroot
        API_SOCK="$RUN_DIR/run/firecracker.socket"
    else
        RUN_DIR="$VM_DIR"
        IN_JAIL="$VM_DIR"
        API_SOCK="$VM_DIR/firecracker.sock"
    fi
}

vm_running() {
    if [ "$USE_JAILER" = 1 ]; then
        systemctl is-active --quiet "$UNIT"
    else
        local pid
        pid=$(cat "$VM_DIR/firecracker.pid" 2>/dev/null) || return 1
        [ -n "$pid" ] && [ -d "/proc/$pid" ] && grep -q firecracker "/proc/$pid/cmdline" 2>/dev/null
    fi
}
