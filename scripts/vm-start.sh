#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# usage: vm-start.sh <vm-dir>
# Launches firecracker (jailed systemd unit, or detached process), waits for the guest to report
# ready + sshd reachable. Writes <vm-dir>/hostkeys.pub (guest ssh host public keys).
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"

if vm_running; then log "already running"; exit 0; fi
[ -f "$RUN_DIR/vm.json" ] || die "vm.json missing (vm not created?)"

[ -f "$VM_DIR/console.log" ] && mv -f "$VM_DIR/console.log" "$VM_DIR/console.log.1"
rm -f "$VM_DIR/hostkeys.pub"

if [ "$USE_JAILER" = 1 ]; then
    log "starting $UNIT (jailed, uid $VM_UID, ${VCPUS} vcpu, ${MEM_MIB} MiB, slot $SLOT ip $GUEST_IP)"
    systemctl reset-failed "$UNIT" >/dev/null 2>&1 || true
    if ! systemctl start "$UNIT" 2>"$VM_DIR/systemctl.err"; then
        cat "$VM_DIR/systemctl.err" >&2; tail -n 20 "$VM_DIR/console.log" >&2 2>/dev/null || true
        die "failed to start $UNIT"
    fi
else
    rm -f "$API_SOCK"
    log "starting firecracker (${VCPUS} vcpu, ${MEM_MIB} MiB${SLOT:+, slot $SLOT ip $GUEST_IP})"
    setsid "$FIRECRACKER" --id "$VM_ID" --api-sock "$API_SOCK" \
        --config-file "$RUN_DIR/vm.json" --level Warning \
        </dev/null >"$VM_DIR/console.log" 2>&1 &
    echo $! > "$VM_DIR/firecracker.pid"
fi

deadline=$((SECONDS + BOOT_TIMEOUT))
until grep -q '^SNARK-READY' "$VM_DIR/console.log" 2>/dev/null; do
    if ! vm_running; then
        tail -n 40 "$VM_DIR/console.log" >&2 || true
        die "firecracker exited during boot"
    fi
    if [ $SECONDS -ge $deadline ]; then
        tail -n 40 "$VM_DIR/console.log" >&2 || true
        "$(dirname "$0")/vm-stop.sh" "$VM_DIR" 0 >/dev/null 2>&1 || true
        die "guest did not become ready within ${BOOT_TIMEOUT}s"
    fi
    sleep 0.2
done
grep '^SNARK-HOSTKEY ' "$VM_DIR/console.log" | sed 's/^SNARK-HOSTKEY //; s/\r$//' | awk '{print $1, $2}' > "$VM_DIR/hostkeys.pub"
log "guest reported ready ($(wc -l < "$VM_DIR/hostkeys.pub") host keys)"

if [ -n "${SLOT:-}" ]; then
    until timeout 1 bash -c "exec 3<>/dev/tcp/$GUEST_IP/22" 2>/dev/null; do
        [ $SECONDS -ge $deadline ] && die "sshd on $GUEST_IP:22 not reachable"
        sleep 0.2
    done
    log "sshd reachable at $GUEST_IP:22 (external port $SSH_PORT)"
fi
log "ready"
