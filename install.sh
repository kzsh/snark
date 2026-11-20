#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# snark server bootstrap: clones (or updates) a snark checkout and runs setup/install.sh from it.
#
#   curl -fsSL https://raw.githubusercontent.com/kzsh/snark/main/install.sh | sh
#   curl -fsSL .../install.sh | sh -s -- --no-selftest     # arguments go to setup/install.sh
#
#   SNARK_SRC=...    checkout location (default /usr/local/src/snark, asked); re-running there upgrades
#   SNARK_REPO=...   repository to clone (default https://github.com/kzsh/snark.git)
#   SNARK_REF=...    branch or tag (default main)
#
# Asks where to put the checkout unless SNARK_SRC is set, and fails without a terminal. Runs as your
# user, with sudo for the checkout when it is not writable and for setup/install.sh, which needs root.
set -eu

# Everything runs from main, called on the last line, so a download cut short by the network
# executes nothing instead of half a script.
main() {
    repo=${SNARK_REPO:-https://github.com/kzsh/snark.git}
    ref=${SNARK_REF:-main}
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

    src=${SNARK_SRC:-$(ask_src)}

    # git writes into the checkout, so they need root whenever it (or, for a new clone, the first
    # directory above it that exists) belongs to someone else. Root needs neither.
    w=
    if [ -e "$src" ]; then
        [ -w "$src" ] || w=$sudo
    else
        p=${src%/*}; [ -n "$p" ] || p=.
        while [ ! -e "$p" ]; do q=${p%/*}; [ "$q" = "$p" ] && break; [ -n "$q" ] || q=/; p=$q; done
        [ -w "$p" ] || w=$sudo
    fi

    if [ -d "$src/.git" ]; then
        say "updating $src to $ref"
        [ -z "$(git -C "$src" status --porcelain --untracked-files=no)" ] ||
            die "$src has local changes; commit or stash them, or set SNARK_SRC to another directory"
        $w git -C "$src" fetch --quiet --tags "$repo" "$ref"
        $w git -C "$src" checkout --quiet --detach FETCH_HEAD
    elif [ -e "$src" ]; then
        die "$src exists but is not a git checkout; set SNARK_SRC to another directory"
    else
        say "cloning $repo ($ref) into $src"
        p=${src%/*}; [ "$p" = "$src" ] && p=.      # a bare relative name needs no parent
        $w mkdir -p "$p"
        $w git clone --quiet --branch "$ref" "$repo" "$src"
        if [ -n "$w" ]; then
            echo "note: $src is not yours, so git runs there with sudo. To update without sudo:
sudo chown -R $(id -un) $src, or make $p group-writable and add yourself to that group."
        fi
    fi

    say "running setup/install.sh${sudo:+ with sudo}"
    # stdin is the curl pipe; sudo asks for a password on the terminal regardless
    $sudo "$src/setup/install.sh" "$@" </dev/null
}

# Where the checkout goes: the default on Enter or y, another path on any other answer.
ask_src() {
    d=/usr/local/src/snark
    ( exec <>/dev/tty ) 2>/dev/null ||
        die "no terminal to ask where the checkout goes; set SNARK_SRC=/path/to/snark for a non-interactive install"
    printf 'Checkout into %s? [Y/n] or another path: ' "$d" >/dev/tty
    read -r a </dev/tty || die "no answer"
    case $a in
        ''|y|Y) echo "$d" ;;
        n|N)
            printf 'Checkout path: ' >/dev/tty
            read -r p </dev/tty || die "no answer"
            [ -n "$p" ] || die "empty path"
            echo "$p" ;;
        *) echo "$a" ;;
    esac
}

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'snark install: %s\n' "$*" >&2; exit 1; }

main "$@"
