#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Build static release binaries for all client platforms into ../client/dist/<platform>/.
# Needs: rustup targets + zig + cargo-zigbuild (see README).
set -euo pipefail
cd "$(dirname "$0")"
export PATH=$HOME/.cargo/bin:$HOME/.local/opt/zig:$PATH
OUT=../client/dist
declare -A PLAT=(
    [x86_64-unknown-linux-musl]=linux-x86_64
    [aarch64-unknown-linux-musl]=linux-aarch64
    [aarch64-apple-darwin]=darwin-arm64
    [x86_64-apple-darwin]=darwin-x86_64
)
for t in "${!PLAT[@]}"; do
    echo ">> $t"
    cargo zigbuild --release --target "$t" -q -p fcvm-cli -p fcvm-tui
    mkdir -p "$OUT/${PLAT[$t]}"
    for b in fcvm fcvm-tui; do install -m 0755 "target/$t/release/$b" "$OUT/${PLAT[$t]}/$b"; done
done
# server-side monitor for this host's architecture -> ../bin/fcvm-top (installed by setup/install.sh)
case "$(uname -m)" in x86_64) ST=x86_64-unknown-linux-musl ;; aarch64) ST=aarch64-unknown-linux-musl ;; esac
echo ">> fcvm-top ($ST)"
cargo zigbuild --release --target "$ST" -q -p fcvm-top
mkdir -p ../bin && install -m 0755 "target/$ST/release/fcvm-top" ../bin/fcvm-top
( cd "$OUT" && find . -type f -name 'fcvm*' ! -name '*.sha256' | sort | xargs sha256sum ) > "$OUT/SHA256SUMS"
cat "$OUT/SHA256SUMS"
