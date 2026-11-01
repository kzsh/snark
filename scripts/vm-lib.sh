# shellcheck shell=bash
# Common helpers for vm-*.sh. Each VM lives in a directory containing params.env:
#   VM_ID SLOT IMAGE VCPUS MEM_MIB DISK_GIB GUEST_USER
set -euo pipefail

CONF=${MICROVM_CONF:-/etc/microvm/microvm.conf}
[ -f "$CONF" ] && . "$CONF"
_HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
MICROVM_HOME=${MICROVM_HOME:-$_HERE}
[ -x "$MICROVM_HOME/bin/firecracker" ] || MICROVM_HOME=$_HERE
STATE_DIR=${STATE_DIR:-/var/lib/microvm}
FIRECRACKER=${FIRECRACKER:-$MICROVM_HOME/bin/firecracker}
BOOT_TIMEOUT=${BOOT_TIMEOUT:-120}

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
}

vm_pid() {
    local pid
    pid=$(cat "$VM_DIR/firecracker.pid" 2>/dev/null) || return 1
    [ -n "$pid" ] && [ -d "/proc/$pid" ] && grep -q firecracker "/proc/$pid/cmdline" 2>/dev/null && echo "$pid"
}
