#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# certbot deploy hook: install the renewed cert where fcvmd (user microvm) can read it, then hot-reload.
set -euo pipefail
. "${MICROVM_CONF:-/etc/microvm/microvm.conf}"
L=${RENEWED_LINEAGE:-/etc/letsencrypt/live/microvm}
install -d -m 0755 "$(dirname "$TLS_CERT")"
install -m 0644 -o root -g root "$L/fullchain.pem" "$TLS_CERT.new"
install -m 0640 -o root -g microvm "$L/privkey.pem" "$TLS_KEY.new"
mv -f "$TLS_CERT.new" "$TLS_CERT"
mv -f "$TLS_KEY.new" "$TLS_KEY"
systemctl reload fcvmd.service 2>/dev/null || true
echo "installed $(openssl x509 -in "$TLS_CERT" -noout -subject -enddate | tr '\n' ' ')"
