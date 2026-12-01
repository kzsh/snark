#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# One-time (re-runnable) installer. Run as root from the repo:  sudo ./setup/install.sh [--no-selftest]
# Installs to /opt/snark, config in /etc/snark, state in /var/lib/snark, service user 'snark'.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "run as root: sudo $0" >&2; exit 1; }
SRC=$(cd "$(dirname "$0")/.." && pwd)
FC_VERSION=v1.17.0
SELFTEST=1; [ "${1:-}" = --no-selftest ] && SELFTEST=0
say() { echo -e "\n==> $*"; }

say "required commands"
# A host missing one of these otherwise fails part-way through the ~3 GB image build, so name the apt
# packages before anything is downloaded. sfdisk is in `fdisk` on Debian and Ubuntu, not util-linux.
command -v setfacl >/dev/null ||
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q acl >/dev/null || true
missing=
for c in sfdisk:fdisk debugfs:e2fsprogs e2fsck:e2fsprogs ip:iproute2 iptables:iptables \
         ssh-keygen:openssh-client curl:curl jq:jq openssl:openssl python3:python3 \
         runuser:util-linux setfacl:acl; do
    cmd=${c%%:*}; pkg=${c#*:}
    if ! command -v "$cmd" >/dev/null; then
        echo "  $cmd -> apt install $pkg" >&2
        case " $missing " in *" $pkg "*) ;; *) missing="$missing $pkg" ;; esac
    fi
done
if [ -n "$missing" ]; then
    echo "snark install: install the packages above, then re-run:" >&2
    echo "  sudo apt-get install -y$missing" >&2
    exit 1
fi

say "service user"
id snark >/dev/null 2>&1 || useradd --system --home-dir /var/lib/snark --shell /usr/sbin/nologin snark
usermod -aG kvm snark

say "files -> /opt/snark"
install -d -m 0755 /opt/snark/{bin,scripts,service,guest,setup,client,docs}
install -m 0755 "$SRC"/scripts/*.sh /opt/snark/scripts/
install -m 0644 "$SRC"/scripts/vm-lib.sh /opt/snark/scripts/
install -m 0755 "$SRC"/service/snarkd.py /opt/snark/service/
install -m 0644 "$SRC"/service/site.html /opt/snark/service/
install -m 0644 "$SRC"/docs/*.md /opt/snark/docs/
install -m 0644 "$SRC"/guest/* /opt/snark/guest/
install -m 0755 "$SRC"/setup/*.sh /opt/snark/setup/
install -m 0755 "$SRC"/setup/cf-dns-upsert.py /opt/snark/setup/
install -m 0644 "$SRC"/setup/jail-common.sh /opt/snark/setup/
install -m 0644 "$SRC"/LICENSE "$SRC"/NOTICE /opt/snark/
install -m 0755 "$SRC"/client/snark.sh "$SRC"/client/install.sh /opt/snark/client/
if [ -d "$SRC/client/dist" ]; then
    rm -rf /opt/snark/client/dist.new
    cp -r "$SRC/client/dist" /opt/snark/client/dist.new
    chmod -R a+rX /opt/snark/client/dist.new
    rm -rf /opt/snark/client/dist && mv /opt/snark/client/dist.new /opt/snark/client/dist
else
    echo "NOTE: no prebuilt Rust clients in client/dist, so /install.sh and /dl will 404 binaries."
    echo "      Build them with client-rs/build-dist.sh (docs/building.md) and re-run this installer,"
    echo "      or have clients install the bash client, which needs no build:"
    echo "        curl -fsSL https://<server>/snark.sh -o ~/.local/bin/snark && chmod +x ~/.local/bin/snark"
fi
if [ -x "$SRC/bin/firecracker" ] && "$SRC/bin/firecracker" --version | grep -q "${FC_VERSION#v}"; then
    install -m 0755 "$SRC/bin/firecracker" /opt/snark/bin/firecracker
    install -m 0755 "$SRC/bin/jailer" /opt/snark/bin/jailer
else
    say "downloading firecracker $FC_VERSION"
    t=$(mktemp -d)
    curl -fsSL "https://github.com/firecracker-microvm/firecracker/releases/download/$FC_VERSION/firecracker-$FC_VERSION-x86_64.tgz" | tar -xz -C "$t"
    (cd "$t/release-$FC_VERSION-x86_64" && sha256sum -c --ignore-missing SHA256SUMS >/dev/null)
    install -m 0755 "$t/release-$FC_VERSION-x86_64/firecracker-$FC_VERSION-x86_64" /opt/snark/bin/firecracker
    install -m 0755 "$t/release-$FC_VERSION-x86_64/jailer-$FC_VERSION-x86_64" /opt/snark/bin/jailer
    rm -rf "$t"
fi
/opt/snark/bin/firecracker --version | head -1
if [ -x "$SRC/bin/snark-top" ]; then
    install -m 0755 "$SRC/bin/snark-top" /opt/snark/bin/snark-top
    ln -sfn /opt/snark/bin/snark-top /usr/local/bin/snark-top
    echo "snark-top installed (run: sudo snark-top)"
fi

say "config -> /etc/snark"
install -d -m 0755 /etc/snark
if [ ! -f /etc/snark/snark.conf ]; then
    EXT=$(ip -4 route get 1.1.1.1 | awk '{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}')
    sed "s/^EXTERNAL_HOST=.*/EXTERNAL_HOST=$EXT/" "$SRC/config/snark.conf" > /etc/snark/snark.conf
    echo "created /etc/snark/snark.conf (EXTERNAL_HOST=$EXT)"
else
    echo "keeping existing /etc/snark/snark.conf"
    # add settings introduced since it was created (defaults from the repo), never touching existing keys
    added=""
    while IFS= read -r line; do
        key=${line%%=*}
        grep -q "^$key=" /etc/snark/snark.conf || added+="$line"$'\n'
    done < <(grep -E '^[A-Z_]+=' "$SRC/config/snark.conf")
    if [ -n "$added" ]; then
        printf '\n# --- added by install.sh %s (new settings, repo defaults) ---\n%s' "$(date -u +%F)" "$added" >> /etc/snark/snark.conf
        echo "added new settings: $(echo -n "$added" | cut -d= -f1 | tr '\n' ' ')"
    fi
fi
. /etc/snark/snark.conf
if [ ! -s "$TOKEN_FILE" ]; then
    (umask 027; openssl rand -hex 32 > "$TOKEN_FILE")
    echo "generated API token"
fi
chown root:snark "$TOKEN_FILE"; chmod 0640 "$TOKEN_FILE"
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
        -subj "/CN=snarkd $(hostname)" -addext "subjectAltName=$SAN" \
        -addext "basicConstraints=critical,CA:FALSE" -addext "keyUsage=critical,digitalSignature" \
        -addext "extendedKeyUsage=serverAuth" \
        -keyout "$TLS_KEY" -out "$TLS_CERT" 2>/dev/null
    echo "generated self-signed ECDSA P-384 TLS cert ($SAN)"
fi
chown root:snark "$TLS_KEY" "$TLS_CERT"; chmod 0640 "$TLS_KEY"; chmod 0644 "$TLS_CERT"
if [ "${TLS_MODE:-selfsigned}" = letsencrypt ]; then
    say "Let's Encrypt certificate for $ACME_DOMAIN (DNS-01 via Cloudflare)"
    /opt/snark/setup/tls-letsencrypt.sh
    [ "$EXTERNAL_HOST" = "$ACME_DOMAIN" ] || echo "NOTE: EXTERNAL_HOST=$EXTERNAL_HOST; set it to $ACME_DOMAIN so clients connect by name"
fi

say "state -> $STATE_DIR"
install -d -m 0750 -o snark -g snark "$STATE_DIR" "$STATE_DIR/vms" "$STATE_DIR/images" "$STATE_DIR/tmp" \
    "$STATE_DIR/jail" "$STATE_DIR/jail/firecracker" "$STATE_DIR/egress"
IMG="$STATE_DIR/images/$DEFAULT_IMAGE"
SRCIMG="$SRC/build/images/$DEFAULT_IMAGE"
if [ ! -f "$IMG/rootfs.ext4" ] || { [ -f "$SRCIMG/built-at" ] && ! cmp -s "$SRCIMG/built-at" "$IMG/built-at"; }; then
    if [ -f "$SRCIMG/rootfs.ext4" ]; then
        echo "installing prebuilt $DEFAULT_IMAGE image (built $(cat "$SRCIMG/built-at")); existing VMs keep their own disks"
        install -d -o snark -g snark "$IMG"
        cp --sparse=always "$SRC/build/images/$DEFAULT_IMAGE/"{rootfs.ext4,vmlinux,built-at} "$IMG/"
        chown -R snark:snark "$IMG"
    else
        echo "building $DEFAULT_IMAGE image (downloads ~3 GB)"
        runuser -u snark -- env TMPDIR="$STATE_DIR/tmp" SNARK_CONF=/etc/snark/snark.conf \
            /opt/snark/scripts/build-image.sh "$DEFAULT_IMAGE"
    fi
fi

say "systemd units"
install -m 0644 "$SRC"/systemd/snark-net.service "$SRC"/systemd/snarkd.service \
    "$SRC"/systemd/snark-egress.service /etc/systemd/system/
sed "s#/var/lib/snark#$STATE_DIR#g" "$SRC/systemd/snark@.service" > /etc/systemd/system/snark@.service
sed -i "s#^ExecStop=\(.*\)#Environment=STOP_GRACE_SECONDS=${STOP_GRACE_SECONDS:-15}\nExecStop=\1#" /etc/systemd/system/snark@.service
install -d -m 0755 /etc/polkit-1/rules.d
install -m 0644 "$SRC/polkit/50-snark.rules" /etc/polkit-1/rules.d/50-snark.rules
systemctl try-reload-or-restart polkit.service 2>/dev/null || true
systemctl daemon-reload
systemctl enable snark-net.service snarkd.service >/dev/null 2>&1
systemctl restart snark-net.service
systemctl restart snarkd.service

if command -v ufw >/dev/null && ufw status | grep -q 'Status: active'; then
    say "ufw: allowing API and site ports and the VM ssh port range"
    ufw allow "$API_PORT/tcp" comment 'snarkd API' >/dev/null
    [ "${SNARK_SITE_PORT:-443}" = 0 ] || ufw allow "$SNARK_SITE_PORT/tcp" comment 'snark docs' >/dev/null
    ufw allow "$SSH_PORT_BASE:$((SSH_PORT_BASE + SLOT_COUNT - 1))/tcp" comment 'microVM ssh' >/dev/null
fi

for _ in $(seq 50); do curl -sfk "https://127.0.0.1:$API_PORT/healthz" >/dev/null && break; sleep 0.2; done
if [ "${SNARK_SITE_PORT:-443}" != 0 ]; then
    # the daemon binds 443 as an unprivileged user; unreachable means CAP_NET_BIND_SERVICE is missing
    SITE_UP=0
    for _ in $(seq 50); do curl -sfk "https://127.0.0.1:$SNARK_SITE_PORT/" >/dev/null && { SITE_UP=1; break; }
        sleep 0.2
    done
    [ "$SITE_UP" = 1 ] || echo "!! site unreachable on port $SNARK_SITE_PORT (CAP_NET_BIND_SERVICE?)"
fi
systemctl --no-pager --lines=5 status snarkd.service | sed -n '1,12p'

if [ $SELFTEST = 1 ]; then
    say "self-test (log: /var/log/snark-selftest.log)"
    /opt/snark/setup/selftest.sh 2>&1 | tee /var/log/snark-selftest.log || echo "!! self-test reported failures (see above)"
    chmod 0644 /var/log/snark-selftest.log
fi

if [ "${SNARK_SITE_PORT:-443}" = 0 ]; then
    SITE="off (SNARK_SITE_PORT=0); clients install from https://$EXTERNAL_HOST:$API_PORT/install.sh"
    INSTALL_URL="https://$EXTERNAL_HOST:$API_PORT"
else
    SITE="https://$EXTERNAL_HOST  (documentation and client install)"
    INSTALL_URL="https://$EXTERNAL_HOST"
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
Monitor:       sudo snark-top
Docs:          $SITE
Clients:       curl -fsSL $INSTALL_URL/install.sh | sh   (snark + snark-tui)
VM ssh ports:  $SSH_PORT_BASE-$((SSH_PORT_BASE + SLOT_COUNT - 1)) on $EXTERNAL_HOST
Uninstall:     sudo /opt/snark/setup/uninstall.sh && sudo rm -rf $SRC
EOF
