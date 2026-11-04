#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# snark server bootstrap: clones (or updates) a snark checkout and runs setup/install.sh from it.
#
#   curl -fsSL https://raw.githubusercontent.com/kzsh/snark/main/install.sh | sh
#   curl -fsSL .../install.sh | sh -s -- --no-selftest     # arguments go to setup/install.sh
#
#   SNARK_SRC=...    checkout location (default ~/snark); re-running there upgrades
#   SNARK_REPO=...   repository to clone (default https://github.com/kzsh/snark.git)
#   SNARK_REF=...    branch or tag (default main)
#
# Runs as your user and uses sudo for setup/install.sh, which needs root.
set -eu

# Everything runs from main, called on the last line, so a download cut short by the network
# executes nothing instead of half a script.
main() {
    repo=${SNARK_REPO:-https://github.com/kzsh/snark.git}
    ref=${SNARK_REF:-main}
    src=${SNARK_SRC:-$HOME/snark}

    [ "$(uname -s)" = Linux ] || die "snark servers run on Linux (this is $(uname -s))"
    [ "$(uname -m)" = x86_64 ] || die "snark servers run on x86_64 (this is $(uname -m))"
    [ -c /dev/kvm ] || die "no /dev/kvm: enable virtualization (VT-x/AMD-V) or nested virtualization"
    command -v git >/dev/null || die "git is required (sudo apt-get install -y git)"
    if [ "$(id -u)" = 0 ]; then
        sudo=
    else
        command -v sudo >/dev/null || die "run as root, or install sudo"
        sudo=sudo
    fi

    if [ -d "$src/.git" ]; then
        say "updating $src to $ref"
        [ -z "$(git -C "$src" status --porcelain --untracked-files=no)" ] ||
            die "$src has local changes; commit or stash them, or set SNARK_SRC to another directory"
        git -C "$src" fetch --quiet --tags "$repo" "$ref"
        git -C "$src" checkout --quiet --detach FETCH_HEAD
    elif [ -e "$src" ]; then
        die "$src exists but is not a git checkout; set SNARK_SRC to another directory"
    else
        say "cloning $repo ($ref) into $src"
        git clone --quiet --branch "$ref" "$repo" "$src"
    fi

    say "running setup/install.sh${sudo:+ with sudo}"
    # stdin is the curl pipe; sudo asks for a password on the terminal regardless
    $sudo "$src/setup/install.sh" "$@" </dev/null
}

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'snark install: %s\n' "$*" >&2; exit 1; }

main "$@"
