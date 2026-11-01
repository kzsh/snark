#!/bin/bash
# End-to-end test against the running fcvmd: create VM (sync), ssh in with strict host key
# checking, check egress + isolation, test async job flow, delete. No secrets are printed.
# usage: selftest.sh [token-file]   (default /etc/microvm/api-token; needs read access)
set -euo pipefail
. /etc/microvm/microvm.conf
TOKEN=$(cat "${1:-$TOKEN_FILE}")
if [ "${TLS_MODE:-selfsigned}" = letsencrypt ]; then
    # verify the real public chain + hostname, but connect locally
    U="https://$ACME_DOMAIN:$API_PORT"; TLSOPT=(--resolve "$ACME_DOMAIN:$API_PORT:127.0.0.1")
    [ "${ACME_STAGING:-0}" = 1 ] && TLSOPT+=(-k)
else
    U="https://127.0.0.1:$API_PORT"; TLSOPT=(--cacert "$TLS_CERT")
fi
C=(curl -sS "${TLSOPT[@]}" -H "Authorization: Bearer $TOKEN")
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
ok() { echo "PASS: $*"; }; bad() { echo "FAIL: $*"; FAILED=1; }; FAILED=0

[ "$(curl -s -o /dev/null -w '%{http_code}' "${TLSOPT[@]}" "$U/v1/vms")" = 401 ] && ok "TLS verified ($TLS_MODE, $(openssl x509 -in "$TLS_CERT" -noout -text | grep -oE 'NIST CURVE: P-[0-9]+|ED25519' | head -1)); unauthenticated request rejected" || bad "TLS verification or auth check failed"

t0=$SECONDS
r=$("${C[@]}" -d '{"vcpus":1,"mem_mib":1024,"name":"selftest"}' "$U/v1/vms?wait=180")
id=$(jq -r .vm.id <<<"$r"); st=$(jq -r .vm.status <<<"$r")
[ "$st" = running ] && ok "sync create $id running in $((SECONDS - t0))s" || { bad "sync create: $(jq -c . <<<"$r")"; exit 1; }
jq -r .credentials.private_key <<<"$r" > "$W/key"; chmod 600 "$W/key"
jq -r .credentials.known_hosts <<<"$r" > "$W/kh"
host=$(jq -r .credentials.host <<<"$r"); port=$(jq -r .credentials.port <<<"$r"); user=$(jq -r .credentials.user <<<"$r")
target=$(getent ahostsv4 "$host" | awk '{print $1; exit}'); target=${target:-${DNS_RECORD_IP:-$host}}
S=(ssh -i "$W/key" -o UserKnownHostsFile="$W/kh" -o StrictHostKeyChecking=yes -o HostKeyAlias="[$host]:$port" -o BatchMode=yes -o ConnectTimeout=10 -p "$port" "$user@$target")

if [ "${USE_JAILER:-0}" = 1 ]; then
    slot=$(jq -r .vm.slot <<<"$r"); want_uid=$((JAIL_UID_BASE + slot))
    pid=$(systemctl show -p MainPID --value "microvm@$id.service" 2>/dev/null || echo 0)
    if [ "${pid:-0}" -gt 0 ] && [ -r "/proc/$pid/status" ]; then
        puid=$(awk '/^Uid:/{print $2}' "/proc/$pid/status"); proot=$(readlink "/proc/$pid/root")
        pexe=$(readlink "/proc/$pid/exe"); towner=$(cat "/sys/class/net/fctap$slot/owner")
        seccomp=$(awk '/^Seccomp:/{print $2}' "/proc/$pid/status")
        jroot=$(ls "/proc/$pid/root/" 2>/dev/null | tr '\n' ' ')
        [ "$puid" = "$want_uid" ] && [ -e "/proc/$pid/root/vm.json" ] && [ ! -e "/proc/$pid/root/etc" ] && [ "$towner" = "$want_uid" ] \
            && ok "jailed: firecracker pid $pid uid $puid, sees only [ $jroot], tap fctap$slot owner $towner, seccomp mode $seccomp" \
            || bad "jail check: uid=$puid (want $want_uid) root=$proot view=[ $jroot] exe=$pexe tap_owner=$towner"
    else
        bad "jailer mode but microvm@$id.service has no running main pid (as non-root this check needs sudo)"
    fi
fi
hk=$(jq -r '.credentials.host_keys|map(split(" ")[0])|join(",")' <<<"$r")
[ "$hk" = ssh-ed25519 ] && ok "guest offers only an Ed25519 host key" || bad "guest host keys: $hk"
kex=$(ssh -v "${S[@]:1}" true 2>&1 | sed -n 's/.*kex: algorithm: //p' | head -1)
case "$kex" in *25519*) ok "ssh key exchange: $kex" ;; *) bad "unexpected ssh kex: $kex" ;; esac
out=$("${S[@]}" 'echo "$(hostname) $(id -un) $(. /etc/os-release; echo $PRETTY_NAME) $(nproc)cpu $(df -h / | awk "NR==2{print \$2}")"; sudo -n true && echo SUDO_OK') && ok "ssh via $host:$port (strict host key): $out" || bad "ssh failed"
"${S[@]}" 'curl -s -o /dev/null -m 10 -w "%{http_code}" https://deb.debian.org/' | grep -qE '^(200|30[0-9])$' && ok "guest internet egress + DNS" || bad "guest egress"
"${S[@]}" "curl -s -m 4 -k https://$GATEWAY_IP:$API_PORT/healthz" >/dev/null 2>&1 && bad "guest can reach host API" || ok "guest blocked from host services"
"${S[@]}" "curl -s -m 4 -k https://$EXTERNAL_HOST:$API_PORT/healthz" >/dev/null 2>&1 && bad "guest can reach LAN/host IP" || ok "guest blocked from LAN ($EXTERNAL_HOST)"
NEG=(-o UserKnownHostsFile=/dev/null -o StrictHostKeyChecking=no -o BatchMode=yes -o ConnectTimeout=10 -o LogLevel=ERROR)
e=$(ssh -i "$W/key" "${NEG[@]}" -p "$port" "root@$target" true 2>&1) && bad "root login allowed" || { grep -q 'Permission denied' <<<"$e" && ok "root ssh login refused" || bad "root login test inconclusive: $e"; }

r2=$("${C[@]}" -d '{"vcpus":1,"mem_mib":512}' "$U/v1/vms"); id2=$(jq -r .vm.id <<<"$r2")
[ "$(jq -r .vm.status <<<"$r2")" != running ] && ok "async create returned immediately ($(jq -r .vm.status <<<"$r2"))"
code=$("${C[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms/$id2/credentials"); [ "$code" = 409 ] && ok "credentials not served before ready (409)" || bad "early creds code $code"
[ "$("${C[@]}" "$U/v1/vms/$id2?wait=120" | jq -r .vm.status)" = running ] && ok "long-poll status -> running" || bad "async vm not running"
"${C[@]}" "$U/v1/vms/$id2/credentials" | jq -e '.private_key|startswith("-----BEGIN OPENSSH PRIVATE KEY")' >/dev/null && ok "async credentials fetched" || bad "async creds"
p2=$("${C[@]}" "$U/v1/vms/$id2/credentials" | jq -r .port)
e=$(ssh -i "$W/key" "${NEG[@]}" -p "$p2" "$user@$target" true 2>&1) && bad "vm1 key works on vm2" || { grep -q 'Permission denied' <<<"$e" && ok "credentials are unique per VM (vm1 key rejected by vm2)" || bad "uniqueness test inconclusive: $e"; }

for v in "$id" "$id2"; do "${C[@]}" -X DELETE "$U/v1/vms/$v" >/dev/null; done
sleep 3
[ "$("${C[@]}" "$U/v1/vms" | jq '[.vms[]|select(.id=="'"$id"'" or .id=="'"$id2"'")]|length')" = 0 ] && ok "VMs deleted" || bad "VMs not deleted"
[ $FAILED = 0 ] && echo "SELFTEST OK" || { echo "SELFTEST FAILED"; exit 1; }
