#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# usage: vm-stop.sh <vm-dir> [graceful-timeout-seconds]
# Graceful: Ctrl-Alt-Del (guest shuts down; firecracker exits on reboot=k), then force.
# grace 0 = kill immediately.
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"
GRACE=${2:-15}

if [ "$USE_JAILER" = 1 ]; then
    # the unit's ExecStop (root) sends Ctrl-Alt-Del and waits; ExecStopPost cleans root-owned jail files
    [ "$GRACE" -gt 0 ] || systemctl kill --signal=SIGKILL "$UNIT" >/dev/null 2>&1 || true
    systemctl stop "$UNIT" >/dev/null 2>&1 || true
    systemctl reset-failed "$UNIT" >/dev/null 2>&1 || true
    log "stopped"
    exit 0
fi

vm_running || { log "not running"; rm -f "$API_SOCK"; exit 0; }
pid=$(cat "$VM_DIR/firecracker.pid")
if [ "$GRACE" -gt 0 ] && [ -S "$API_SOCK" ]; then
    curl -fsS --unix-socket "$API_SOCK" -X PUT http://localhost/actions \
        -H 'Content-Type: application/json' -d '{"action_type": "SendCtrlAltDel"}' >/dev/null 2>&1 || true
    for _ in $(seq $((GRACE * 5))); do [ -d "/proc/$pid" ] || break; sleep 0.2; done
fi
if [ -d "/proc/$pid" ]; then kill -KILL "$pid" 2>/dev/null || true; sleep 0.2; fi
rm -f "$API_SOCK"
log "stopped"
