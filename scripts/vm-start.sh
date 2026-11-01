#!/bin/bash
# usage: vm-start.sh <vm-dir>
# Launches firecracker detached, waits for the guest to report ready + sshd reachable.
# Writes <vm-dir>/hostkeys.pub (guest ssh host public keys).
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"

if pid=$(vm_pid); then log "already running (pid $pid)"; exit 0; fi
[ -f "$VM_DIR/vm.json" ] || die "vm.json missing (vm not created?)"

[ -f "$VM_DIR/console.log" ] && mv -f "$VM_DIR/console.log" "$VM_DIR/console.log.1"
rm -f "$VM_DIR/firecracker.sock" "$VM_DIR/hostkeys.pub"

log "starting firecracker (${VCPUS} vcpu, ${MEM_MIB} MiB${SLOT:+, slot $SLOT ip $GUEST_IP})"
setsid "$FIRECRACKER" --id "$VM_ID" --api-sock "$VM_DIR/firecracker.sock" \
    --config-file "$VM_DIR/vm.json" --level Warning \
    </dev/null >"$VM_DIR/console.log" 2>&1 &
echo $! > "$VM_DIR/firecracker.pid"

deadline=$((SECONDS + BOOT_TIMEOUT))
until grep -q '^FCVM-READY' "$VM_DIR/console.log" 2>/dev/null; do
    if ! vm_pid >/dev/null; then
        tail -n 40 "$VM_DIR/console.log" >&2 || true
        die "firecracker exited during boot"
    fi
    if [ $SECONDS -ge $deadline ]; then
        tail -n 40 "$VM_DIR/console.log" >&2 || true
        "$(dirname "$0")/vm-stop.sh" "$VM_DIR" >/dev/null 2>&1 || true
        die "guest did not become ready within ${BOOT_TIMEOUT}s"
    fi
    sleep 0.2
done
grep '^FCVM-HOSTKEY ' "$VM_DIR/console.log" | sed 's/^FCVM-HOSTKEY //; s/\r$//' | awk '{print $1, $2}' > "$VM_DIR/hostkeys.pub"
log "guest reported ready ($(wc -l < "$VM_DIR/hostkeys.pub") host keys)"

if [ -n "${SLOT:-}" ]; then
    until timeout 1 bash -c "exec 3<>/dev/tcp/$GUEST_IP/22" 2>/dev/null; do
        [ $SECONDS -ge $deadline ] && die "sshd on $GUEST_IP:22 not reachable"
        sleep 0.2
    done
    log "sshd reachable at $GUEST_IP:22 (external port $SSH_PORT)"
fi
log "ready"
