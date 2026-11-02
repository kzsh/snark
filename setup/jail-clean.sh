#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Root, ExecStopPost (and before start): remove root-created jail artifacts (device nodes, binary copy,
# pid file, api socket) so the unprivileged service user can delete/reuse the VM directory.
. "$(dirname "$0")/jail-common.sh"
safe_dir "$CH" || exit 0
for p in "$JDIR" "$CH"; do safe_dir "$p" || exit 0; done
rm -rf --one-file-system -- "$CH/dev" "$CH/firecracker" "$CH/firecracker.pid" "$CH/run/firecracker.socket"
rmdir "$CH/old_root" 2>/dev/null || true
exit 0
