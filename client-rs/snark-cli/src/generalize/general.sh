# SPDX-License-Identifier: Apache-2.0
# shellcheck shell=sh
# `snark generalize`, part 2: image hygiene any Debian template needs. Runs as root after snark.sh.

# per-machine identity; regenerated at boot
rm -f /etc/ssh/ssh_host_*
: > /etc/machine-id                    # empty, not absent: systemd fills an empty file at boot
[ -L /var/lib/dbus/machine-id ] || rm -f /var/lib/dbus/machine-id
rm -f /var/lib/systemd/random-seed /var/lib/systemd/credential.secret

apt-get clean
rm -rf /var/lib/apt/lists/*

journalctl --rotate >/dev/null 2>&1 || true
journalctl --vacuum-time=1s >/dev/null 2>&1 || true
find /var/log -type f ! -path '/var/log/journal/*' \
    \( -name '*.gz' -o -name '*.[0-9]' -o -name '*.old' \) -delete
find /var/log -type f ! -path '/var/log/journal/*' -exec truncate -s 0 {} +

find /tmp /var/tmp -mindepth 1 -delete 2>/dev/null || true

for h in /root /home/*; do
    rm -f "$h/.bash_history" "$h/.python_history" "$h/.lesshst" "$h/.viminfo" "$h/.wget-hsts"
done

# Deleted files' blocks still hold data on the disk image. Zeroed, `cp --sparse=always` turns them
# back into holes when the disk is copied into an image and from there into VMs.
# dd stops at ENOSPC, which is the intended end.
dd if=/dev/zero of=/zerofill bs=1M 2>/dev/null || true
rm -f /zerofill
sync
