#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# snark client installer:   curl -fsSL __SNARK_DEFAULT_URL__/install.sh | sh
#   SNARK_INSTALL_DIR=...   install location (default ~/.local/bin)
#   SNARK_TOKEN=...         also save the API token (otherwise run `snark login` afterwards)
set -eu
URL="__SNARK_DEFAULT_URL__"
DIR="${SNARK_INSTALL_DIR:-$HOME/.local/bin}"
case "$(uname -s)-$(uname -m)" in
    Linux-x86_64 | Linux-amd64) P=linux-x86_64 ;;
    Linux-aarch64 | Linux-arm64) P=linux-aarch64 ;;
    Darwin-arm64) P=darwin-arm64 ;;
    Darwin-x86_64) P=darwin-x86_64 ;;
    *)
        echo "no prebuilt snark for $(uname -s)-$(uname -m); use the bash client instead:" >&2
        echo "  curl -fsSL $URL/snark.sh -o $DIR/snark && chmod +x $DIR/snark" >&2
        exit 1 ;;
esac
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }
mkdir -p "$DIR"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
for B in snark snark-tui; do
    curl -fsSL "$URL/dl/$P/$B" -o "$TMP/$B"
    WANT=$(curl -fsSL "$URL/dl/$P/$B.sha256" | cut -d' ' -f1)
    [ "$WANT" = "$(sha256 "$TMP/$B")" ] || { echo "checksum mismatch for $B" >&2; exit 1; }
    chmod 755 "$TMP/$B"
    mv -f "$TMP/$B" "$DIR/$B"
done
LIC="${XDG_DATA_HOME:-$HOME/.local/share}/snark/licenses"
mkdir -p "$LIC"
for F in LICENSE NOTICE THIRD-PARTY-LICENSES; do curl -fsSL "$URL/dl/$F" -o "$LIC/$F" || true; done
CFG="${XDG_CONFIG_HOME:-$HOME/.config}/snark"
mkdir -p "$CFG" && chmod 700 "$CFG"
printf '%s\n' "$URL" > "$CFG/url"
if [ -n "${SNARK_TOKEN:-}" ]; then (umask 077 && printf '%s\n' "$SNARK_TOKEN" > "$CFG/token"); fi
echo "installed snark + snark-tui ($P) to $DIR, server $URL (licenses: $LIC)"
case ":$PATH:" in *":$DIR:"*) ;; *) echo "note: $DIR is not on your PATH" ;; esac
[ -s "$CFG/token" ] || echo "next: snark login     (paste the API token)"
