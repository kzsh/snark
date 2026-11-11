#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# usage: vm-env.sh <vm-dir>   (vm-dir must contain params.env and snark-env)
# Applies <vm-dir>/snark-env to the guest's /etc/environment: over ssh while the VM runs, into its
# disk image when it does not. Values stay out of argv, where a guest could read them from ps.
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"
[ -f "$VM_DIR/snark-env" ] || die "no snark-env in $VM_DIR"

if vm_running; then
    [ -n "${SLOT:-}" ] || die "vm $VM_ID has no network slot"
    log "seeding environment over ssh"
    write_known_hosts "$GUEST_IP" "$VM_DIR/known_hosts"
    ssh -q -i "$VM_DIR/id_ed25519" -o UserKnownHostsFile="$VM_DIR/known_hosts" -o UpdateHostKeys=no \
        -o StrictHostKeyChecking=yes -o BatchMode=yes -o ConnectTimeout=10 -o LogLevel=ERROR \
        "$GUEST_USER@$GUEST_IP" 't=$(mktemp -u /tmp/snark-env.XXXXXX); umask 077; cat > "$t" &&
        sudo install -m 0644 -o root -g root "$t" /etc/environment &&
        sudo install -m 0644 -o root -g root "$t" /etc/snark-env; rc=$?; rm -f "$t"; exit $rc' \
        < "$VM_DIR/snark-env" || die "the guest did not take the environment"
    log "environment set"
    exit 0
fi

log "seeding environment in the disk image"
inject_env "$RUN_DIR/rootfs.ext4"
log "environment set"
