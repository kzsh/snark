#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# One-time (re-runnable) installer. Run as root from the repo:  sudo ./setup/install.sh [--no-selftest]
# Installs to /opt/microvm, config in /etc/microvm, state in /var/lib/microvm, service user 'microvm'.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "run as root: sudo $0" >&2; exit 1; }
SRC=$(cd "$(dirname "$0")/.." && pwd)
FC_VERSION=v1.17.0
SELFTEST=1; [ "${1:-}" = --no-selftest ] && SELFTEST=0
say() { echo -e "\n==> $*"; }

say "service user"
id microvm >/dev/null 2>&1 || useradd --system --home-dir /var/lib/microvm --shell /usr/sbin/nologin microvm
usermod -aG kvm microvm

say "files -> /opt/microvm"
install -d -m 0755 /opt/microvm/{bin,scripts,service,guest,setup,client}
command -v setfacl >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y -q acl >/dev/null
install -m 0755 "$SRC"/scripts/*.sh /opt/microvm/scripts/
install -m 0644 "$SRC"/scripts/vm-lib.sh /opt/microvm/scripts/
install -m 0755 "$SRC"/service/fcvmd.py /opt/microvm/service/
install -m 0644 "$SRC"/guest/* /opt/microvm/guest/
install -m 0755 "$SRC"/setup/*.sh /opt/microvm/setup/
install -m 0755 "$SRC"/setup/cf-dns-upsert.py /opt/microvm/setup/
install -m 0644 "$SRC"/setup/jail-common.sh /opt/microvm/setup/
install -m 0644 "$SRC"/LICENSE "$SRC"/NOTICE /opt/microvm/
install -m 0755 "$SRC"/client/snark.sh "$SRC"/client/install.sh /opt/microvm/client/
rm -f /opt/microvm/client/fcvm /opt/microvm/client/fcvm.sh   # old bash client names (now served as /snark.sh)
if [ -d "$SRC/client/dist" ]; then
    rm -rf /opt/microvm/client/dist.new
    cp -r "$SRC/client/dist" /opt/microvm/client/dist.new
    chmod -R a+rX /opt/microvm/client/dist.new
    rm -rf /opt/microvm/client/dist && mv /opt/microvm/client/dist.new /opt/microvm/client/dist
else
    echo "NOTE: no prebuilt Rust clients (client/dist); build with client-rs/build-dist.sh. /install.sh will 404 binaries."
fi
if [ -x "$SRC/bin/firecracker" ] && "$SRC/bin/firecracker" --version | grep -q "${FC_VERSION#v}"; then
    install -m 0755 "$SRC/bin/firecracker" /opt/microvm/bin/firecracker
    install -m 0755 "$SRC/bin/jailer" /opt/microvm/bin/jailer
else
    say "downloading firecracker $FC_VERSION"
    t=$(mktemp -d)
    curl -fsSL "https://github.com/firecracker-microvm/firecracker/releases/download/$FC_VERSION/firecracker-$FC_VERSION-x86_64.tgz" | tar -xz -C "$t"
    (cd "$t/release-$FC_VERSION-x86_64" && sha256sum -c --ignore-missing SHA256SUMS >/dev/null)
    install -m 0755 "$t/release-$FC_VERSION-x86_64/firecracker-$FC_VERSION-x86_64" /opt/microvm/bin/firecracker
    install -m 0755 "$t/release-$FC_VERSION-x86_64/jailer-$FC_VERSION-x86_64" /opt/microvm/bin/jailer
    rm -rf "$t"
fi
/opt/microvm/bin/firecracker --version | head -1
if [ -x "$SRC/bin/fcvm-top" ]; then
    install -m 0755 "$SRC/bin/fcvm-top" /opt/microvm/bin/fcvm-top
    ln -sfn /opt/microvm/bin/fcvm-top /usr/local/bin/fcvm-top
    echo "fcvm-top installed (run: sudo fcvm-top)"
fi

say "config -> /etc/microvm"
install -d -m 0755 /etc/microvm
if [ ! -f /etc/microvm/microvm.conf ]; then
    EXT=$(ip -4 route get 1.1.1.1 | awk '{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}')
    sed "s/^EXTERNAL_HOST=.*/EXTERNAL_HOST=$EXT/" "$SRC/config/microvm.conf" > /etc/microvm/microvm.conf
    echo "created /etc/microvm/microvm.conf (EXTERNAL_HOST=$EXT)"
else
    echo "keeping existing /etc/microvm/microvm.conf"
    # add settings introduced since it was created (defaults from the repo), never touching existing keys
    added=""
    while IFS= read -r line; do
        key=${line%%=*}
        grep -q "^$key=" /etc/microvm/microvm.conf || added+="$line"$'\n'
    done < <(grep -E '^[A-Z_]+=' "$SRC/config/microvm.conf")
    if [ -n "$added" ]; then
        printf '\n# --- added by install.sh %s (new settings, repo defaults) ---\n%s' "$(date -u +%F)" "$added" >> /etc/microvm/microvm.conf
        echo "added new settings: $(echo -n "$added" | cut -d= -f1 | tr '\n' ' ')"
    fi
fi
. /etc/microvm/microvm.conf
if [ ! -s "$TOKEN_FILE" ]; then
    (umask 027; openssl rand -hex 32 > "$TOKEN_FILE")
    echo "generated API token"
fi
chown root:microvm "$TOKEN_FILE"; chmod 0640 "$TOKEN_FILE"
if [ -s "$TLS_KEY" ] && { ! openssl pkey -in "$TLS_KEY" -noout -text 2>/dev/null | grep -q 'NIST CURVE: P-384' ||
    { [ "${TLS_MODE:-selfsigned}" = selfsigned ] && openssl x509 -in "$TLS_CERT" -noout -ext basicConstraints 2>/dev/null | grep -q 'CA:TRUE'; }; }; then
    # (rustls/webpki clients reject a CA:TRUE certificate used as the server certificate)
    echo "existing TLS cert/key needs regenerating (P-384, non-CA) - clients must re-fetch cert.pem"
    mv -f "$TLS_KEY" "$TLS_KEY.old"; mv -f "$TLS_CERT" "$TLS_CERT.old" 2>/dev/null || true
fi
install -d -m 0755 "$(dirname "$TLS_KEY")"
if [ ! -s "$TLS_KEY" ]; then
    SAN="DNS:localhost,DNS:$(hostname),IP:127.0.0.1"
    for a in $(ip -4 -o addr show scope global | awk '{print $4}' | cut -d/ -f1) $EXTERNAL_HOST; do
        case ",$SAN," in *",IP:$a,"*) ;; *) SAN="$SAN,IP:$a" ;; esac
    done
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:secp384r1 -sha384 -nodes -days 3650 \
        -subj "/CN=fcvmd $(hostname)" -addext "subjectAltName=$SAN" \
        -addext "basicConstraints=critical,CA:FALSE" -addext "keyUsage=critical,digitalSignature" \
        -addext "extendedKeyUsage=serverAuth" \
        -keyout "$TLS_KEY" -out "$TLS_CERT" 2>/dev/null
    echo "generated self-signed ECDSA P-384 TLS cert ($SAN)"
fi
chown root:microvm "$TLS_KEY" "$TLS_CERT"; chmod 0640 "$TLS_KEY"; chmod 0644 "$TLS_CERT"
if [ "${TLS_MODE:-selfsigned}" = letsencrypt ]; then
    say "Let's Encrypt certificate for $ACME_DOMAIN (DNS-01 via Cloudflare)"
    /opt/microvm/setup/tls-letsencrypt.sh
    [ "$EXTERNAL_HOST" = "$ACME_DOMAIN" ] || echo "NOTE: EXTERNAL_HOST=$EXTERNAL_HOST; set it to $ACME_DOMAIN so clients connect by name"
fi

say "state -> $STATE_DIR"
install -d -m 0750 -o microvm -g microvm "$STATE_DIR" "$STATE_DIR/vms" "$STATE_DIR/images" "$STATE_DIR/tmp" \
    "$STATE_DIR/jail" "$STATE_DIR/jail/firecracker" "$STATE_DIR/egress"
IMG="$STATE_DIR/images/$DEFAULT_IMAGE"
SRCIMG="$SRC/build/images/$DEFAULT_IMAGE"
if [ ! -f "$IMG/rootfs.ext4" ] || { [ -f "$SRCIMG/built-at" ] && ! cmp -s "$SRCIMG/built-at" "$IMG/built-at"; }; then
    if [ -f "$SRCIMG/rootfs.ext4" ]; then
        echo "installing prebuilt $DEFAULT_IMAGE image (built $(cat "$SRCIMG/built-at")); existing VMs keep their own disks"
        install -d -o microvm -g microvm "$IMG"
        cp --sparse=always "$SRC/build/images/$DEFAULT_IMAGE/"{rootfs.ext4,vmlinux,built-at} "$IMG/"
        chown -R microvm:microvm "$IMG"
    else
        echo "building $DEFAULT_IMAGE image (downloads ~3 GB)"
        runuser -u microvm -- env TMPDIR="$STATE_DIR/tmp" MICROVM_CONF=/etc/microvm/microvm.conf \
            /opt/microvm/scripts/build-image.sh "$DEFAULT_IMAGE"
    fi
fi

say "systemd units"
install -m 0644 "$SRC"/systemd/microvm-net.service "$SRC"/systemd/fcvmd.service \
    "$SRC"/systemd/microvm-egress.service /etc/systemd/system/
sed "s#/var/lib/microvm#$STATE_DIR#g" "$SRC/systemd/microvm@.service" > /etc/systemd/system/microvm@.service
sed -i "s#^ExecStop=\(.*\)#Environment=STOP_GRACE_SECONDS=${STOP_GRACE_SECONDS:-15}\nExecStop=\1#" /etc/systemd/system/microvm@.service
install -d -m 0755 /etc/polkit-1/rules.d
install -m 0644 "$SRC/polkit/50-microvm.rules" /etc/polkit-1/rules.d/50-microvm.rules
systemctl try-reload-or-restart polkit.service 2>/dev/null || true
systemctl daemon-reload
systemctl enable microvm-net.service fcvmd.service >/dev/null 2>&1
systemctl restart microvm-net.service
systemctl restart fcvmd.service

if command -v ufw >/dev/null && ufw status | grep -q 'Status: active'; then
    say "ufw: allowing API port and VM ssh port range"
    ufw allow "$API_PORT/tcp" comment 'fcvmd API' >/dev/null
    ufw allow "$SSH_PORT_BASE:$((SSH_PORT_BASE + SLOT_COUNT - 1))/tcp" comment 'microVM ssh' >/dev/null
fi

for _ in $(seq 50); do curl -sfk "https://127.0.0.1:$API_PORT/healthz" >/dev/null && break; sleep 0.2; done
systemctl --no-pager --lines=5 status fcvmd.service | sed -n '1,12p'

if [ $SELFTEST = 1 ]; then
    say "self-test (log: /var/log/microvm-selftest.log)"
    /opt/microvm/setup/selftest.sh 2>&1 | tee /var/log/microvm-selftest.log || echo "!! self-test reported failures (see above)"
    chmod 0644 /var/log/microvm-selftest.log
fi

FP=$(openssl x509 -in "$TLS_CERT" -noout -fingerprint -sha256 | cut -d= -f2)
if [ "${TLS_MODE:-selfsigned}" = letsencrypt ]; then
    TLSMSG="Let's Encrypt ($(openssl x509 -in "$TLS_CERT" -noout -issuer | sed 's/.*CN *= *//'), auto-renewing) - clients need nothing extra"
else
    TLSMSG="self-signed P-384: $TLS_CERT  (give to clients; sha256 $FP)"
fi
cat <<EOF

==> done
API:           https://$EXTERNAL_HOST:$API_PORT
Token:         sudo cat $TOKEN_FILE      (send as: Authorization: Bearer <token>)
TLS:           $TLSMSG
Monitor:       sudo fcvm-top
Clients:       curl -fsSL https://$EXTERNAL_HOST:$API_PORT/install.sh | sh   (snark + fcvm-tui)
VM ssh ports:  $SSH_PORT_BASE-$((SSH_PORT_BASE + SLOT_COUNT - 1)) on $EXTERNAL_HOST
EOF
