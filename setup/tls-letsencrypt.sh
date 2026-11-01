#!/bin/bash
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
TOKEN=$(sed -n 's/^[[:space:]]*dns_cloudflare_api_token[[:space:]]*=[[:space:]]*//p' "$CF" | tr -d '[:space:]')
[ -n "$TOKEN" ] || { echo "$CF has no dns_cloudflare_api_token" >&2; exit 1; }

if ! command -v certbot >/dev/null || ! python3 -c 'import certbot_dns_cloudflare' 2>/dev/null; then
    echo "installing certbot + cloudflare plugin"
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q certbot python3-certbot-dns-cloudflare >/dev/null
fi

cfapi() { curl -fsS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' "$@"; }

if [ -n "${DNS_RECORD_IP:-}" ]; then
    # find the zone: try the longest suffix of ACME_DOMAIN that is a zone the token can see
    zone_id=""; d=$ACME_DOMAIN
    while [ -z "$zone_id" ] && [[ "$d" == *.* ]]; do
        zone_id=$(cfapi "https://api.cloudflare.com/client/v4/zones?name=$d" | python3 -c 'import json,sys; r=json.load(sys.stdin)["result"]; print(r[0]["id"] if r else "")')
        [ -n "$zone_id" ] || d=${d#*.}
    done
    [ -n "$zone_id" ] || { echo "no Cloudflare zone found for $ACME_DOMAIN with this token" >&2; exit 1; }
    rec=$(cfapi "https://api.cloudflare.com/client/v4/zones/$zone_id/dns_records?type=A&name=$ACME_DOMAIN" |
          python3 -c 'import json,sys; r=json.load(sys.stdin)["result"]; print(r[0]["id"]+" "+r[0]["content"] if r else "")')
    body=$(printf '{"type":"A","name":"%s","content":"%s","ttl":300,"proxied":false,"comment":"microvm-host"}' "$ACME_DOMAIN" "$DNS_RECORD_IP")
    if [ -z "$rec" ]; then
        cfapi -X POST -d "$body" "https://api.cloudflare.com/client/v4/zones/$zone_id/dns_records" >/dev/null
        echo "created DNS A $ACME_DOMAIN -> $DNS_RECORD_IP (zone $d)"
    elif [ "${rec#* }" != "$DNS_RECORD_IP" ]; then
        cfapi -X PUT -d "$body" "https://api.cloudflare.com/client/v4/zones/$zone_id/dns_records/${rec%% *}" >/dev/null
        echo "updated DNS A $ACME_DOMAIN -> $DNS_RECORD_IP (was ${rec#* })"
    else
        echo "DNS A $ACME_DOMAIN -> $DNS_RECORD_IP already set"
    fi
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
