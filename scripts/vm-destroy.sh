#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# usage: vm-destroy.sh <vm-dir>   -- kills the VM and deletes all of its files.
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"
"$(dirname "$0")/vm-stop.sh" "$VM_DIR" 0
case "$VM_DIR" in "$STATE_DIR"/vms/*|*/build/vms/*) ;; *) die "refusing to delete $VM_DIR" ;; esac
if [ "$USE_JAILER" = 1 ] && [ -d "$JAIL_DIR" ]; then
    rm -rf --one-file-system "$JAIL_DIR" || die "could not fully remove $JAIL_DIR"
fi
rm -rf --one-file-system "$VM_DIR"
log "destroyed"
