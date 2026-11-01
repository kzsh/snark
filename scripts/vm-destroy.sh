#!/bin/bash
# usage: vm-destroy.sh <vm-dir>   -- kills the VM and deletes all of its files.
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"
"$(dirname "$0")/vm-stop.sh" "$VM_DIR" 0
case "$VM_DIR" in "$STATE_DIR"/vms/*|*/build/vms/*) rm -rf --one-file-system "$VM_DIR" ;; *) die "refusing to delete $VM_DIR" ;; esac
log "destroyed"
