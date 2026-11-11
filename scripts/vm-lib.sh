# SPDX-License-Identifier: Apache-2.0
# shellcheck shell=bash
# Common helpers for vm-*.sh. Each VM has a metadata directory containing params.env:
#   VM_ID SLOT IMAGE VCPUS MEM_MIB DISK_GIB GUEST_USER
#
# USE_JAILER=1: firecracker runs via the jailer in systemd unit snark@<id>.service (started through
#   a polkit rule), as uid/gid JAIL_UID_BASE+SLOT, chrooted to $STATE_DIR/jail/firecracker/<id>/root.
#   Disk/kernel/config live in that chroot ("RUN_DIR"); keys/state/logs stay in the metadata dir.
# USE_JAILER=0: firecracker runs directly as the service user; RUN_DIR is the metadata dir.
set -euo pipefail

CONF=${SNARK_CONF:-/etc/snark/snark.conf}
[ -f "$CONF" ] && . "$CONF"
_HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SNARK_HOME=${SNARK_HOME:-$_HERE}
[ -x "$SNARK_HOME/bin/firecracker" ] || SNARK_HOME=$_HERE
STATE_DIR=${STATE_DIR:-/var/lib/snark}
FIRECRACKER=${FIRECRACKER:-$SNARK_HOME/bin/firecracker}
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
    UNIT="snark@$VM_ID.service"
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

# snark's own variable file, written into a rootfs image that is not mounted: debugfs needs no
# mount, so a VM needs no running instance to take new variables
inject_env() {
    [ -f "$VM_DIR/snark-env" ] || return 0
    [ -f "$1" ] || die "no disk image at $1"
    local cmds log
    cmds=$(mktemp) || die "no room for a debugfs command file"
    log=$(mktemp) || { rm -f "$cmds"; die "no room for a debugfs command file"; }
    # a replaced file is a new inode: debugfs refuses to write over one that exists
    debugfs -w -R 'rm /etc/snark-env' "$1" >/dev/null 2>&1   # absent until the image carries it
    printf 'write %s/snark-env /etc/snark-env\nsif /etc/snark-env mode 0100644\n' "$VM_DIR" > "$cmds"
    # debugfs reports a failed command and exits 0 anyway, so its output carries the failure
    if ! debugfs -w -f "$cmds" "$1" >"$log" 2>&1 ||
        grep -Ei 'error|not found|cannot|failed|exists' "$log" | grep -vq '^debugfs [0-9]'; then
        rm -f "$cmds" "$log"
        die "cannot write the environment to $1"
    fi
    rm -f "$cmds" "$log"
}

# sshd needs one "<host> <type> <key>" line per host key; hostkeys.pub lists "<type> <key>"
write_known_hosts() {
    local kh="$2.new"
    awk -v h="$1" '{print h, $0}' "$VM_DIR/hostkeys.pub" > "$kh" && mv "$kh" "$2" ||
        die "cannot build the guest's host keys into $2"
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
