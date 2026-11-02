#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Root-only. Obtain/renew a publicly trusted ECDSA P-384 certificate for ACME_DOMAIN from Let's Encrypt
# using the DNS-01 challenge on Cloudflare, optionally upserting the A record first.
# Renewal: certbot.timer (from the certbot package) runs `certbot renew`; the saved deploy hook
# copies the new cert into /etc/microvm/tls and reloads fcvmd (no restart, VMs unaffected).
set -euo pipefail
. "${MICROVM_CONF:-/etc/microvm/microvm.conf}"
: "${ACME_DOMAIN:?set ACME_DOMAIN in microvm.conf}" "${ACME_EMAIL:?set ACME_EMAIL in microvm.conf}"
CF=${CLOUDFLARE_CREDENTIALS:-/etc/microvm/cloudflare.ini}
[ -f "$CF" ] || { echo "missing $CF (dns_cloudflare_api_token = ...)" >&2; exit 1; }
chown root:root "$CF"; chmod 0600 "$CF"
grep -q '^[[:space:]]*dns_cloudflare_api_token[[:space:]]*=' "$CF" || { echo "$CF has no dns_cloudflare_api_token line" >&2; exit 1; }

if ! command -v certbot >/dev/null || ! python3 -c 'import certbot_dns_cloudflare' 2>/dev/null; then
    echo "installing certbot + cloudflare plugin"
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q certbot python3-certbot-dns-cloudflare >/dev/null
fi

if [ -n "${DNS_RECORD_IP:-}" ]; then
    "$(dirname "$0")/cf-dns-upsert.py" "$CF" "$ACME_DOMAIN" "$DNS_RECORD_IP"
fi

args=(certonly --non-interactive --agree-tos -m "$ACME_EMAIL"
      --cert-name microvm -d "$ACME_DOMAIN"
      --key-type ecdsa --elliptic-curve secp384r1
      --dns-cloudflare --dns-cloudflare-credentials "$CF" --dns-cloudflare-propagation-seconds 30
      --deploy-hook /opt/microvm/setup/tls-deploy-hook.sh --keep-until-expiring)
[ "${ACME_STAGING:-0}" = 1 ] && args+=(--staging --break-my-certs)
certbot "${args[@]}"

# certbot only runs the deploy hook when it actually issues; make sure the current cert is installed
RENEWED_LINEAGE=/etc/letsencrypt/live/microvm /opt/microvm/setup/tls-deploy-hook.sh
systemctl enable --now certbot.timer >/dev/null 2>&1 || true
openssl x509 -in "$TLS_CERT" -noout -subject -issuer -enddate | sed 's/^/  /'
