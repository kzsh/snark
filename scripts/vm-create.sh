#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# usage: vm-create.sh <vm-dir>   (vm-dir must contain params.env)
# Prepares disk + ssh credentials + firecracker config, then boots via vm-start.sh.
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"

IMG_DIR="$STATE_DIR/images/$IMAGE"
[ -f "$IMG_DIR/rootfs.ext4" ] && [ -f "$IMG_DIR/vmlinux" ] || die "image $IMAGE not built ($IMG_DIR)"

if [ "$USE_JAILER" = 1 ]; then
    mkdir -p "$RUN_DIR/run"
    chmod 0750 "$JAIL_DIR" "$RUN_DIR" "$RUN_DIR/run"
fi

log "copying rootfs from $IMAGE"
cp --sparse=always "$IMG_DIR/rootfs.ext4" "$RUN_DIR/rootfs.ext4"
chmod 0600 "$RUN_DIR/rootfs.ext4"
base=$(stat -c %s "$RUN_DIR/rootfs.ext4")
want=$((DISK_GIB * 1024 * 1024 * 1024))
[ "$want" -gt "$base" ] && truncate -s "$want" "$RUN_DIR/rootfs.ext4"   # guest grows fs on boot
# kernel is public; hard link (world-readable) instead of copying 40+ MB per VM
ln -f "$IMG_DIR/vmlinux" "$RUN_DIR/vmlinux" 2>/dev/null || cp "$IMG_DIR/vmlinux" "$RUN_DIR/vmlinux"
if [ -f "$VM_DIR/snark-env" ]; then
    log "seeding environment"
    inject_env "$RUN_DIR/rootfs.ext4"
fi

log "generating ssh credentials (ed25519)"
rm -f "$VM_DIR/id_ed25519" "$VM_DIR/id_ed25519.pub"
ssh-keygen -q -t ed25519 -N '' -C "$GUEST_USER@$VM_ID" -f "$VM_DIR/id_ed25519"
chmod 0600 "$VM_DIR/id_ed25519"
KEY_B64=$(base64 -w0 < "$VM_DIR/id_ed25519.pub")

ARGS="console=ttyS0 reboot=k panic=1 pci=off root=/dev/vda ro rootwait loglevel=4"
ARGS+=" snark.hostname=$VM_ID snark.user=$GUEST_USER snark.key=$KEY_B64"
NET=""
if [ -n "${SLOT:-}" ]; then
    ARGS+=" snark.ip=$GUEST_IP/24 snark.gw=$GATEWAY_IP snark.dns=$GUEST_DNS"
    NET=$(printf '"network-interfaces": [{"iface_id": "eth0", "guest_mac": "%s", "host_dev_name": "%s"}],' "$GUEST_MAC" "$TAP")
fi

cat > "$RUN_DIR/vm.json" <<EOF
{
  "boot-source": {"kernel_image_path": "$IN_JAIL/vmlinux", "boot_args": "$ARGS"},
  "drives": [{"drive_id": "rootfs", "path_on_host": "$IN_JAIL/rootfs.ext4", "is_root_device": true, "is_read_only": false}],
  "machine-config": {"vcpu_count": $VCPUS, "mem_size_mib": $MEM_MIB, "smt": false},
  $NET
  "entropy": {}
}
EOF
chmod 0600 "$RUN_DIR/vm.json"

if [ "$USE_JAILER" = 1 ]; then
    # Grant exactly what the jailed per-VM uid needs. The jailer chowns the whole jail directory -
    # the per-VM dir, the chroot root and everything in it - to that uid at every start, so every
    # path snarkd must keep afterwards also gets an explicit ACL for ourselves: without the one on
    # the per-VM directory, snarkd cannot reach vm.json after the first boot and refuses to start
    # a stopped vm, and writing environment variables to a stopped vm's disk fails too.
    me=$(id -un)
    setfacl -m "u:$VM_UID:rx,u:$me:rwx" "$JAIL_DIR" "$RUN_DIR"
    setfacl -m "u:$VM_UID:rwx" "$RUN_DIR/run"
    setfacl -m "u:$VM_UID:rw,u:$me:rw" "$RUN_DIR/rootfs.ext4"
    setfacl -m "u:$VM_UID:r" "$RUN_DIR/vm.json"
fi

exec "$(dirname "$0")/vm-start.sh" "$VM_DIR"
