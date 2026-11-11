# TLS

The API and the documentation site listen on HTTPS only (TLS 1.2 minimum; in practice TLS 1.3 with
X25519). Certificates are ECDSA P-384.

**Self-signed** (`TLS_MODE=selfsigned`, the default): the installer creates a certificate for the
host's names and addresses. Clients need `/etc/snark/tls/cert.pem` (`curl --cacert`,
`snark --cacert`, or add it to their trust store); the site serves it at `/cert.pem`, so a computer
that does not trust the certificate yet can fetch it with `curl -k -o cert.pem https://host/cert.pem`.

**Let's Encrypt** (`TLS_MODE=letsencrypt`): requires a domain whose DNS is hosted on Cloudflare.
Validation uses the DNS-01 challenge, so the host does not need to be reachable from the internet,
and the name may point at a private address.

1. Create a Cloudflare API token with the permission *Zone → DNS → Edit* for the zone. If you
   restrict the token by client IP, include the host's public IPv4 address (the host may not have
   IPv6). `setup/cf-check.py <zone>` checks a token.
2. Store it:
   ```sh
   sudo install -m 600 /dev/null /etc/snark/cloudflare.ini
   sudoedit /etc/snark/cloudflare.ini    # dns_cloudflare_api_token = <token>
   ```
3. Set in `/etc/snark/snark.conf`:
   ```sh
   TLS_MODE=letsencrypt
   ACME_DOMAIN=vm.example.com
   ACME_EMAIL=admin@example.com
   EXTERNAL_HOST=vm.example.com
   DNS_RECORD_IP=192.0.2.10    # optional: create/update this A record (not proxied)
   ```
4. Re-run `sudo ./setup/install.sh`.

certbot's timer renews the certificate; a deploy hook copies it to `/etc/snark/tls/` and reloads
snarkd without restarting it. Note that the record and the certificate name are public (DNS and
Certificate Transparency logs).
