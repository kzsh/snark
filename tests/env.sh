#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Unit checks for the per-VM environment: what snark writes into a disk image it has not mounted,
# what ssh needs before it will trust a VM, and what snarkd accepts and keeps in a VM's
# /etc/environment. Runs the real scripts/vm-lib.sh and imports the real service/snarkd.py; no VM
# starts and nothing on the host changes. Needs e2fsprogs.
set -u
R=$(cd "$(dirname "$0")/.." && pwd)
H=$(cd "$(dirname "$0")" && pwd)
command -v mke2fs >/dev/null && command -v debugfs >/dev/null || {
    echo "needs e2fsprogs (mke2fs, debugfs)" >&2; exit 2; }
WD=$(mktemp -d); trap 'rm -rf "$WD"' EXIT
fails=0
ok() { echo "PASS: $*"; }
bad() { echo "FAIL: $*"; fails=$((fails+1)); }

# a VM whose firecracker is not jailed is what these checks can build a disk for
sed -e 's/^USE_JAILER=.*/USE_JAILER=0/' -e "s#^STATE_DIR=.*#STATE_DIR=$WD/state#" \
    "$R/config/snark.conf" > "$WD/conf"
export SNARK_CONF=$WD/conf
VM=$WD/vm; mkdir -p "$VM/state/egress" "$VM"
cat > "$VM/params.env" <<EOF
VM_ID=vm-000000000a
SLOT=0
IMAGE=debian-13
VCPUS=1
MEM_MIB=512
DISK_GIB=4
GUEST_USER=debian
EOF
printf 'GITHUB_TOKEN=ghp_x\nGIT_EMAIL=me@example.com\n' > "$VM/snark-env"
printf 'ssh-ed25519 AAAAfirst\nssh-ed25519 AAAbsecond\n' > "$VM/hostkeys.pub"
# an image built by build-image.sh ships an empty seed, which the first create replaces
mke2fs -qF -t ext2 "$WD/fs.ext4" 4M >/dev/null
debugfs -w "$WD/fs.ext4" -R 'mkdir etc' >/dev/null 2>&1
printf 'OLD=1\n' > "$WD/empty"
debugfs -w -R "write $WD/empty /etc/snark-env" "$WD/fs.ext4" >/dev/null 2>&1
cp "$WD/fs.ext4" "$VM/rootfs.ext4"     # a stopped VM's own disk, not mounted

# vm-lib.sh sets `-euo pipefail` for its own callers: run it in a subshell so that cannot end this run
lib() { ( . "$R/scripts/vm-lib.sh"; load_vm "$VM"; "$@" ); }
seed() { debugfs -R "dump /etc/snark-env $WD/out" "$1" >/dev/null 2>&1; cat "$WD/out"; }

lib inject_env "$WD/fs.ext4" >"$WD/log" 2>&1 &&
    [ "$(seed "$WD/fs.ext4")" = "GITHUB_TOKEN=ghp_x
GIT_EMAIL=me@example.com" ] &&
    ok "variables reach a disk image that is not mounted" ||
    bad "inject_env: $(tail -1 "$WD/log")"
debugfs -R "stat /etc/snark-env" "$WD/fs.ext4" 2>/dev/null | grep -q 'Mode:  0644' &&
    ok "seed readable by the guest's pam_env (0644)" || bad "seed not world-readable"
lib inject_env "$WD/fs.ext4" >"$WD/log" 2>&1 && [ "$(seed "$WD/fs.ext4")" = "GITHUB_TOKEN=ghp_x
GIT_EMAIL=me@example.com" ] &&
    ok "a second update replaces the seed instead of stacking another copy" ||
    bad "re-run of inject_env: $(tail -1 "$WD/log")"
cp "$VM/snark-env" "$WD/seed"
rm -f "$VM/snark-env"
lib inject_env "$WD/fs.ext4" >"$WD/log" 2>&1 && [ "$(seed "$WD/fs.ext4")" = "GITHUB_TOKEN=ghp_x
GIT_EMAIL=me@example.com" ] &&
    ok "nothing seeded: disk left alone" || bad "inject_env without a seed file: $(tail -1 "$WD/log")"

cp "$WD/seed" "$VM/snark-env"
lib write_known_hosts 172.30.0.10 "$WD/kh" >"$WD/log" 2>&1 &&
    [ "$(cat "$WD/kh")" = "172.30.0.10 ssh-ed25519 AAAAfirst
172.30.0.10 ssh-ed25519 AAAbsecond" ] &&
    ok "host keys reach ssh in the form it checks (both keys listed)" ||
    bad "write_known_hosts: $(tail -1 "$WD/log")"
rm -f "$VM/snark-env"
if "$R/scripts/vm-env.sh" "$VM" >"$WD/log" 2>&1; then
    bad "update seeded a VM that has nothing to seed"
elif grep -q 'no snark-env' "$WD/log"; then
    ok "update refuses a VM with nothing seeded"
else
    bad "update failed for another reason: $(tail -1 "$WD/log")"
fi
cp "$WD/seed" "$VM/snark-env"
cp "$WD/fs.ext4" "$VM/rootfs.ext4"
"$R/scripts/vm-env.sh" "$VM" >"$WD/log" 2>&1 && [ "$(seed "$VM/rootfs.ext4")" = "GITHUB_TOKEN=ghp_x
GIT_EMAIL=me@example.com" ] &&
    ok "update on a stopped VM seeds its disk for the next boot" ||
    bad "vm-env.sh on a stopped VM: $(tail -1 "$WD/log")"

python3 "$H/env/merge.py" || fails=$((fails + 1))

[ $fails = 0 ] && echo "ENV OK" || { echo "ENV FAILED"; exit 1; }
