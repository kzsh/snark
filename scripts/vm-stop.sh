#!/bin/bash
# usage: vm-stop.sh <vm-dir> [graceful-timeout-seconds]
# Sends Ctrl-Alt-Del (guest shuts down cleanly; firecracker exits on reboot=k), then SIGKILL.
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"
GRACE=${2:-15}

pid=$(vm_pid) || { log "not running"; rm -f "$VM_DIR/firecracker.sock"; exit 0; }
if [ "$GRACE" -gt 0 ] && [ -S "$VM_DIR/firecracker.sock" ]; then
    curl -fsS --unix-socket "$VM_DIR/firecracker.sock" -X PUT http://localhost/actions \
        -H 'Content-Type: application/json' -d '{"action_type": "SendCtrlAltDel"}' >/dev/null 2>&1 || true
    for _ in $(seq $((GRACE * 5))); do [ -d "/proc/$pid" ] || break; sleep 0.2; done
fi
if [ -d "/proc/$pid" ]; then kill -KILL "$pid" 2>/dev/null || true; sleep 0.2; fi
rm -f "$VM_DIR/firecracker.sock"
log "stopped"
