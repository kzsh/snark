# SPDX-License-Identifier: Apache-2.0
# shellcheck shell=sh
# `snark generalize`, part 1: state snark put into the guest. snark-init recreates all of it on the
# next boot from the kernel command line and /etc/snark-env. Runs as root; GUEST_USER and
# KEEP_USER are set by the caller.

# --env-add values, possibly secrets
rm -f /etc/snark-env
: > /etc/environment

rm -f /etc/sudoers.d/90-snark

if [ "$KEEP_USER" = 1 ]; then
    home=$(getent passwd "$GUEST_USER" | cut -d: -f6)
    [ -n "$home" ] && rm -f "$home/.ssh/authorized_keys"
else
    # -f: this script runs inside the user's own ssh session
    userdel -rf "$GUEST_USER" 2>/dev/null || echo "generalize: userdel $GUEST_USER failed" >&2
fi
