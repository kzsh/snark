#!/bin/bash
# End-to-end test against the running fcvmd: create VM (sync), ssh in with strict host key
# checking, check egress + isolation, test async job flow, delete. No secrets are printed.
# usage: selftest.sh [token-file]   (default /etc/microvm/api-token; needs read access)
set -euo pipefail
. /etc/microvm/microvm.conf
TOKEN=$(cat "${1:-$TOKEN_FILE}")
U="https://127.0.0.1:$API_PORT"
C=(curl -sS --cacert "$TLS_CERT" -H "Authorization: Bearer $TOKEN")
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
ok() { echo "PASS: $*"; }; bad() { echo "FAIL: $*"; FAILED=1; }; FAILED=0

[ "$(curl -s -o /dev/null -w '%{http_code}' --cacert "$TLS_CERT" "$U/v1/vms")" = 401 ] && ok "unauthenticated request rejected" || bad "auth not enforced"

t0=$SECONDS
r=$("${C[@]}" -d '{"vcpus":1,"mem_mib":1024,"name":"selftest"}' "$U/v1/vms?wait=180")
id=$(jq -r .vm.id <<<"$r"); st=$(jq -r .vm.status <<<"$r")
[ "$st" = running ] && ok "sync create $id running in $((SECONDS - t0))s" || { bad "sync create: $(jq -c . <<<"$r")"; exit 1; }
jq -r .credentials.private_key <<<"$r" > "$W/key"; chmod 600 "$W/key"
jq -r .credentials.known_hosts <<<"$r" > "$W/kh"
host=$(jq -r .credentials.host <<<"$r"); port=$(jq -r .credentials.port <<<"$r"); user=$(jq -r .credentials.user <<<"$r")
S=(ssh -i "$W/key" -o UserKnownHostsFile="$W/kh" -o StrictHostKeyChecking=yes -o BatchMode=yes -o ConnectTimeout=10 -p "$port" "$user@$host")

out=$("${S[@]}" 'echo "$(hostname) $(id -un) $(. /etc/os-release; echo $PRETTY_NAME) $(nproc)cpu $(df -h / | awk "NR==2{print \$2}")"; sudo -n true && echo SUDO_OK') && ok "ssh via $host:$port (strict host key): $out" || bad "ssh failed"
"${S[@]}" 'curl -s -o /dev/null -m 10 -w "%{http_code}" https://deb.debian.org/' | grep -qE '^(200|30[0-9])$' && ok "guest internet egress + DNS" || bad "guest egress"
"${S[@]}" "curl -s -m 4 -k https://$GATEWAY_IP:$API_PORT/healthz" >/dev/null 2>&1 && bad "guest can reach host API" || ok "guest blocked from host services"
"${S[@]}" "curl -s -m 4 -k https://$EXTERNAL_HOST:$API_PORT/healthz" >/dev/null 2>&1 && bad "guest can reach LAN/host IP" || ok "guest blocked from LAN ($EXTERNAL_HOST)"
ssh -i "$W/key" -o UserKnownHostsFile="$W/kh" -o BatchMode=yes -o PasswordAuthentication=no -p "$port" "root@$host" true 2>/dev/null && bad "root login allowed" || ok "root ssh login refused"

r2=$("${C[@]}" -d '{"vcpus":1,"mem_mib":512}' "$U/v1/vms"); id2=$(jq -r .vm.id <<<"$r2")
[ "$(jq -r .vm.status <<<"$r2")" != running ] && ok "async create returned immediately ($(jq -r .vm.status <<<"$r2"))"
code=$("${C[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms/$id2/credentials"); [ "$code" = 409 ] && ok "credentials not served before ready (409)" || bad "early creds code $code"
[ "$("${C[@]}" "$U/v1/vms/$id2?wait=120" | jq -r .vm.status)" = running ] && ok "long-poll status -> running" || bad "async vm not running"
"${C[@]}" "$U/v1/vms/$id2/credentials" | jq -e '.private_key|startswith("-----BEGIN OPENSSH PRIVATE KEY")' >/dev/null && ok "async credentials fetched" || bad "async creds"
p2=$("${C[@]}" "$U/v1/vms/$id2/credentials" | jq -r .port)
ssh -i "$W/key" -o UserKnownHostsFile=/dev/null -o StrictHostKeyChecking=no -o BatchMode=yes -p "$p2" "$user@$host" true 2>/dev/null && bad "vm1 key works on vm2" || ok "credentials are unique per VM"

for v in "$id" "$id2"; do "${C[@]}" -X DELETE "$U/v1/vms/$v" >/dev/null; done
sleep 3
[ "$("${C[@]}" "$U/v1/vms" | jq '[.vms[]|select(.id=="'"$id"'" or .id=="'"$id2"'")]|length')" = 0 ] && ok "VMs deleted" || bad "VMs not deleted"
[ $FAILED = 0 ] && echo "SELFTEST OK" || { echo "SELFTEST FAILED"; exit 1; }
