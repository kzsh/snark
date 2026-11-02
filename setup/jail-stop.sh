#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Root, ExecStop: ask the guest to shut down (Ctrl-Alt-Del -> firecracker exits on reboot=k), wait.
. "$(dirname "$0")/jail-common.sh"
GRACE=${STOP_GRACE_SECONDS:-15}
SOCK="$CH/run/firecracker.socket"
if [ -S "$SOCK" ] && [ ! -L "$SOCK" ] && [ ! -L "$CH/run" ]; then
    curl -s -m 2 --unix-socket "$SOCK" -X PUT http://localhost/actions \
        -H 'Content-Type: application/json' -d '{"action_type": "SendCtrlAltDel"}' >/dev/null 2>&1 || true
fi
if [ -n "${MAINPID:-}" ]; then
    for _ in $(seq $((GRACE * 5))); do kill -0 "$MAINPID" 2>/dev/null || exit 0; sleep 0.2; done
fi
exit 0
