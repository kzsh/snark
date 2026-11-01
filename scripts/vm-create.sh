#!/bin/bash
# usage: vm-create.sh <vm-dir>   (vm-dir must contain params.env)
# Prepares disk + ssh credentials + firecracker config, then boots via vm-start.sh.
. "$(dirname "$0")/vm-lib.sh"
load_vm "$1"

IMG_DIR="$STATE_DIR/images/$IMAGE"
[ -f "$IMG_DIR/rootfs.ext4" ] && [ -f "$IMG_DIR/vmlinux" ] || die "image $IMAGE not built ($IMG_DIR)"

log "copying rootfs from $IMAGE"
cp --sparse=always "$IMG_DIR/rootfs.ext4" "$VM_DIR/rootfs.ext4"
base=$(stat -c %s "$VM_DIR/rootfs.ext4")
want=$((DISK_GIB * 1024 * 1024 * 1024))
[ "$want" -gt "$base" ] && truncate -s "$want" "$VM_DIR/rootfs.ext4"   # guest grows fs on boot
ln -f "$IMG_DIR/vmlinux" "$VM_DIR/vmlinux" 2>/dev/null || cp "$IMG_DIR/vmlinux" "$VM_DIR/vmlinux"

log "generating ssh credentials (ed25519)"
rm -f "$VM_DIR/id_ed25519" "$VM_DIR/id_ed25519.pub"
ssh-keygen -q -t ed25519 -N '' -C "$GUEST_USER@$VM_ID" -f "$VM_DIR/id_ed25519"
chmod 0600 "$VM_DIR/id_ed25519"
KEY_B64=$(base64 -w0 < "$VM_DIR/id_ed25519.pub")

ARGS="console=ttyS0 reboot=k panic=1 pci=off root=/dev/vda ro rootwait loglevel=4"
ARGS+=" fcvm.hostname=$VM_ID fcvm.user=$GUEST_USER fcvm.key=$KEY_B64"
NET=""
if [ -n "${SLOT:-}" ]; then
    ARGS+=" fcvm.ip=$GUEST_IP/24 fcvm.gw=$GATEWAY_IP fcvm.dns=$GUEST_DNS"
    NET=$(printf '"network-interfaces": [{"iface_id": "eth0", "guest_mac": "%s", "host_dev_name": "%s"}],' "$GUEST_MAC" "$TAP")
fi

cat > "$VM_DIR/vm.json" <<EOF
{
  "boot-source": {"kernel_image_path": "$VM_DIR/vmlinux", "boot_args": "$ARGS"},
  "drives": [{"drive_id": "rootfs", "path_on_host": "$VM_DIR/rootfs.ext4", "is_root_device": true, "is_read_only": false}],
  "machine-config": {"vcpu_count": $VCPUS, "mem_size_mib": $MEM_MIB, "smt": false},
  $NET
  "entropy": {}
}
EOF

exec "$(dirname "$0")/vm-start.sh" "$VM_DIR"
