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
    cargo zigbuild --release --target "$t" -q -p snark-cli -p snark-tui
    mkdir -p "$OUT/${PLAT[$t]}"
    for b in snark snark-tui; do install -m 0755 "target/$t/release/$b" "$OUT/${PLAT[$t]}/$b"; done
done
# server-side monitor for this host's architecture -> ../bin/snark-top (installed by setup/install.sh)
case "$(uname -m)" in x86_64) ST=x86_64-unknown-linux-musl ;; aarch64) ST=aarch64-unknown-linux-musl ;; esac
echo ">> snark-top ($ST)"
cargo zigbuild --release --target "$ST" -q -p snark-top
mkdir -p ../bin && install -m 0755 "target/$ST/release/snark-top" ../bin/snark-top
# licenses shipped next to the binaries
echo ">> licenses"
cp ../LICENSE ../NOTICE "$OUT/"
{
    cargo about generate about.hbs 2>/dev/null
    cat <<'TXT'

================================================================================
Rust standard library (MIT OR Apache-2.0)

Statically linked into all binaries. https://github.com/rust-lang/rust
Distributed under the Apache License 2.0 (text above) or the MIT license:
Copyright (c) The Rust Project Contributors. Permission is hereby granted, free of
charge, to any person obtaining a copy of this software and associated documentation
files (the "Software"), to deal in the Software without restriction, including without
limitation the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions: The above copyright notice
and this permission notice shall be included in all copies or substantial portions of
the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND.

================================================================================
musl libc (MIT)

Statically linked into the Linux binaries. https://musl.libc.org/
--------------------------------------------------------------------------------
TXT
    cat "$(dirname "$(command -v zig)")/lib/libc/musl/COPYRIGHT"
} > "$OUT/THIRD-PARTY-LICENSES"
grep -q 'musl as a whole is licensed' "$OUT/THIRD-PARTY-LICENSES" || { echo "musl COPYRIGHT missing" >&2; exit 1; }

( cd "$OUT" && find . -type f \( -name 'snark*' -o -name 'snark-tui*' \) ! -name '*.sha256' | sort | xargs sha256sum ) > "$OUT/SHA256SUMS"
cat "$OUT/SHA256SUMS"
