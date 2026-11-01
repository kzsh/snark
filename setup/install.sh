#!/bin/bash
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
install -m 0755 "$SRC"/scripts/*.sh /opt/microvm/scripts/
install -m 0644 "$SRC"/scripts/vm-lib.sh /opt/microvm/scripts/
install -m 0755 "$SRC"/service/fcvmd.py /opt/microvm/service/
install -m 0644 "$SRC"/guest/* /opt/microvm/guest/
install -m 0755 "$SRC"/setup/*.sh /opt/microvm/setup/
install -m 0755 "$SRC"/client/fcvm /opt/microvm/client/
if [ -x "$SRC/bin/firecracker" ] && "$SRC/bin/firecracker" --version | grep -q "${FC_VERSION#v}"; then
    install -m 0755 "$SRC/bin/firecracker" /opt/microvm/bin/firecracker
else
    say "downloading firecracker $FC_VERSION"
    t=$(mktemp -d)
    curl -fsSL "https://github.com/firecracker-microvm/firecracker/releases/download/$FC_VERSION/firecracker-$FC_VERSION-x86_64.tgz" | tar -xz -C "$t"
    (cd "$t/release-$FC_VERSION-x86_64" && sha256sum -c --ignore-missing SHA256SUMS >/dev/null)
    install -m 0755 "$t/release-$FC_VERSION-x86_64/firecracker-$FC_VERSION-x86_64" /opt/microvm/bin/firecracker
    rm -rf "$t"
fi
/opt/microvm/bin/firecracker --version | head -1

say "config -> /etc/microvm"
install -d -m 0755 /etc/microvm
if [ ! -f /etc/microvm/microvm.conf ]; then
    EXT=$(ip -4 route get 1.1.1.1 | awk '{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}')
    sed "s/^EXTERNAL_HOST=.*/EXTERNAL_HOST=$EXT/" "$SRC/config/microvm.conf" > /etc/microvm/microvm.conf
    echo "created /etc/microvm/microvm.conf (EXTERNAL_HOST=$EXT)"
else
    echo "keeping existing /etc/microvm/microvm.conf"
fi
. /etc/microvm/microvm.conf
if [ ! -s "$TOKEN_FILE" ]; then
    (umask 027; openssl rand -hex 32 > "$TOKEN_FILE")
    echo "generated API token"
fi
chown root:microvm "$TOKEN_FILE"; chmod 0640 "$TOKEN_FILE"
if [ ! -s "$TLS_KEY" ]; then
    install -d -m 0750 -g microvm "$(dirname "$TLS_KEY")"
    SAN="DNS:localhost,DNS:$(hostname),IP:127.0.0.1"
    for a in $(ip -4 -o addr show scope global | awk '{print $4}' | cut -d/ -f1) $EXTERNAL_HOST; do
        case ",$SAN," in *",IP:$a,"*) ;; *) SAN="$SAN,IP:$a" ;; esac
    done
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
        -subj "/CN=fcvmd $(hostname)" -addext "subjectAltName=$SAN" \
        -keyout "$TLS_KEY" -out "$TLS_CERT" 2>/dev/null
    echo "generated self-signed TLS cert ($SAN)"
fi
chown root:microvm "$TLS_KEY" "$TLS_CERT"; chmod 0640 "$TLS_KEY"; chmod 0644 "$TLS_CERT"

say "state -> $STATE_DIR"
install -d -m 0750 -o microvm -g microvm "$STATE_DIR" "$STATE_DIR/vms" "$STATE_DIR/images" "$STATE_DIR/tmp"
IMG="$STATE_DIR/images/$DEFAULT_IMAGE"
if [ ! -f "$IMG/rootfs.ext4" ]; then
    if [ -f "$SRC/build/images/$DEFAULT_IMAGE/rootfs.ext4" ]; then
        echo "copying prebuilt $DEFAULT_IMAGE image"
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
install -m 0644 "$SRC"/systemd/microvm-net.service "$SRC"/systemd/fcvmd.service /etc/systemd/system/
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
    /opt/microvm/setup/selftest.sh 2>&1 | tee /var/log/microvm-selftest.log
    chmod 0644 /var/log/microvm-selftest.log
fi

FP=$(openssl x509 -in "$TLS_CERT" -noout -fingerprint -sha256 | cut -d= -f2)
cat <<EOF

==> done
API:           https://$EXTERNAL_HOST:$API_PORT
Token:         sudo cat $TOKEN_FILE      (send as: Authorization: Bearer <token>)
TLS cert:      $TLS_CERT  (give to clients; sha256 $FP)
Client CLI:    /opt/microvm/client/fcvm
VM ssh ports:  $SSH_PORT_BASE-$((SSH_PORT_BASE + SLOT_COUNT - 1)) on $EXTERNAL_HOST
EOF
