#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Root, ExecStart of microvm@<id>.service: exec the firecracker jailer for one VM.
. "$(dirname "$0")/jail-common.sh"
SLOT=$(sed -n 's/^SLOT=\([0-9]\{1,4\}\)$/\1/p' "$VMD/params.env" | head -1)
[ -n "$SLOT" ] && [ "$SLOT" -lt "$SLOT_COUNT" ] || { echo "invalid slot for $ID" >&2; exit 3; }
VMUID=$((JAIL_UID_BASE + SLOT))
for p in "$STATE_DIR" "$JAIL_BASE" "$JAIL_BASE/firecracker" "$JDIR" "$CH"; do
    safe_dir "$p" || { echo "unsafe or missing jail path: $p" >&2; exit 4; }
done
"$(dirname "$0")/jail-clean.sh" "$ID"
echo "jailer: $ID slot=$SLOT uid=$VMUID chroot=$CH" >&2
exec /opt/microvm/bin/jailer --id "$ID" --exec-file /opt/microvm/bin/firecracker \
    --uid "$VMUID" --gid "$VMUID" --chroot-base-dir "$JAIL_BASE" \
    --cgroup-version 2 --resource-limit no-file=4096 \
    -- --api-sock /run/firecracker.socket --config-file /vm.json --level Warning
