#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Build a Firecracker-ready Debian image without root:
#   - Firecracker CI guest kernel (vmlinux)
#   - root partition extracted from the official Debian genericcloud image,
#     customised offline with debugfs (fstab, cloud-init disabled, snark guest units).
#
# usage: build-image.sh <debian-13|debian-12> [output-dir]
set -euo pipefail

CONF=${SNARK_CONF:-/etc/snark/snark.conf}
[ -f "$CONF" ] && . "$CONF"
HERE=$(cd "$(dirname "$0")/.." && pwd)
SNARK_HOME=${SNARK_HOME:-$HERE}
[ -d "$SNARK_HOME/guest" ] || SNARK_HOME=$HERE
STATE_DIR=${STATE_DIR:-/var/lib/snark}

NAME=${1:?usage: build-image.sh <debian-13|debian-12> [outdir]}
OUT=${2:-$STATE_DIR/images/$NAME}
KERNEL_URL=${KERNEL_URL:-https://s3.amazonaws.com/spec.ccfc.min/firecracker-ci/v1.15/x86_64/vmlinux-6.1.155}

case "$NAME" in
    debian-13) SUITE=trixie ;;
    debian-12) SUITE=bookworm ;;
    *) echo "unknown image $NAME" >&2; exit 2 ;;
esac
IMG_URL="https://cloud.debian.org/images/cloud/$SUITE/latest/$NAME-genericcloud-amd64.raw"

WORK=$(mktemp -d "${TMPDIR:-/var/tmp}/fcimg.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"

echo ">> kernel: $KERNEL_URL"
curl -fsSL -o "$WORK/vmlinux" "$KERNEL_URL"

echo ">> debian image: $IMG_URL"
curl -fsSL -o "$WORK/disk.raw" "$IMG_URL"

echo ">> extracting root partition"
read -r START SIZE < <(sfdisk -J "$WORK/disk.raw" | python3 -c '
import json,sys
pt=json.load(sys.stdin)["partitiontable"]
# Linux root (x86-64) GPT type, falls back to partition 1
p=[x for x in pt["partitions"] if x["type"].upper()=="4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709"] or pt["partitions"][:1]
print(p[0]["start"], p[0]["size"])')
dd if="$WORK/disk.raw" of="$WORK/rootfs.ext4" bs=512 skip="$START" count="$SIZE" conv=sparse status=none
rm -f "$WORK/disk.raw"

echo ">> customising rootfs (debugfs)"
cat > "$WORK/fstab" <<'EOF'
/dev/vda / ext4 rw,discard,errors=remount-ro,x-systemd.growfs 0 1
EOF
: > "$WORK/empty"
echo "$NAME" > "$WORK/snark-image"

E=/etc/systemd/system
cat > "$WORK/cmds" <<EOF
rm /etc/fstab
write $WORK/fstab /etc/fstab
write $WORK/empty /etc/cloud/cloud-init.disabled
write $WORK/snark-image /etc/snark-image
write $SNARK_HOME/guest/snark-init.sh /usr/local/sbin/snark-init
write $SNARK_HOME/guest/snark-init.service $E/snark-init.service
write $SNARK_HOME/guest/snark-ready.service $E/snark-ready.service
write $SNARK_HOME/guest/sshd-snark.conf /etc/ssh/sshd_config.d/10-snark.conf
mkdir $E/sysinit.target.wants
symlink $E/sysinit.target.wants/snark-init.service $E/snark-init.service
symlink $E/multi-user.target.wants/snark-ready.service $E/snark-ready.service
symlink $E/systemd-networkd-wait-online.service /dev/null
symlink $E/grub-common.service /dev/null
symlink $E/e2scrub_reap.service /dev/null
EOF
# ownership/modes (debugfs creates files as uid 0 but with the source file's mode)
for f in /etc/fstab /etc/cloud/cloud-init.disabled /etc/snark-image $E/snark-init.service $E/snark-ready.service /etc/ssh/sshd_config.d/10-snark.conf; do
    printf 'sif %s mode 0100644\nsif %s uid 0\nsif %s gid 0\n' "$f" "$f" "$f" >> "$WORK/cmds"
done
printf 'sif %s mode 0100755\nsif %s uid 0\nsif %s gid 0\n' /usr/local/sbin/snark-init /usr/local/sbin/snark-init /usr/local/sbin/snark-init >> "$WORK/cmds"
printf 'sif %s mode 040755\n' $E/sysinit.target.wants >> "$WORK/cmds"

debugfs -w -f "$WORK/cmds" "$WORK/rootfs.ext4" >"$WORK/debugfs.log" 2>&1 || { cat "$WORK/debugfs.log"; exit 1; }
if grep -Ei 'error|not found|cannot|failed' "$WORK/debugfs.log" | grep -v '^debugfs [0-9]'; then
    echo "debugfs reported problems" >&2; exit 1
fi
e2fsck -fy "$WORK/rootfs.ext4" >/dev/null || [ $? -le 1 ]

chmod 0644 "$WORK/vmlinux" "$WORK/rootfs.ext4"   # public artifacts; kernel is hard-linked into VM jails
mv "$WORK/vmlinux" "$OUT/vmlinux.new" && mv "$OUT/vmlinux.new" "$OUT/vmlinux"
mv "$WORK/rootfs.ext4" "$OUT/rootfs.ext4.new" && mv "$OUT/rootfs.ext4.new" "$OUT/rootfs.ext4"
date -u +%FT%TZ > "$OUT/built-at"
echo ">> image ready: $OUT ($(du -h --apparent-size "$OUT/rootfs.ext4" | cut -f1) apparent, $(du -h "$OUT/rootfs.ext4" | cut -f1) used)"
