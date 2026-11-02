# SPDX-License-Identifier: Apache-2.0
# shellcheck shell=bash
# Shared by the root-only jail-*.sh helpers. Treats everything under STATE_DIR as untrusted
# (it is writable by the unprivileged service user).
set -euo pipefail
. /etc/microvm/microvm.conf
ID=${1:-}
[[ "$ID" =~ ^vm-[0-9a-f]{10}$ ]] || { echo "invalid vm id '$ID'" >&2; exit 2; }
JAIL_BASE="$STATE_DIR/jail"
JDIR="$JAIL_BASE/firecracker/$ID"
CH="$JDIR/root"
VMD="$STATE_DIR/vms/$ID"
safe_dir() { [ -d "$1" ] && [ ! -L "$1" ]; }
