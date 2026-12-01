#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# End-to-end lifecycle test against an installed snark server: every action a client can ask for,
# tried against one VM, which it then deletes. It complements setup/selftest.sh rather than
# repeating it: create, list, images, start, stop, delete, credentials, console, environment
# (running and stopped), allow, revoke, grants - nothing selftest already pins (ssh reachability,
# egress reachability, per-client isolation, the Rust client) is tried again here.
# usage: lifecycle.sh [token-file]   (default /etc/snark/api-token; needs read access)
# env:   SNARK_TEST_TOKEN the token itself (wins over any file); SNARK_TEST_PORT the API port
# no `set -e`: a test run must keep going and report every check; failures are counted explicitly
set -uo pipefail
. "${SNARK_CONF:-/etc/snark/snark.conf}"
TOKEN=${SNARK_TEST_TOKEN:-}; [ -n "$TOKEN" ] || TOKEN=$(cat "${1:-$TOKEN_FILE}")
if [ "${TLS_MODE:-selfsigned}" = letsencrypt ]; then
    # verify the real public chain + hostname, but connect locally
    U="https://$ACME_DOMAIN:${SNARK_TEST_PORT:-$API_PORT}"; TLSOPT=(--resolve "$ACME_DOMAIN:${SNARK_TEST_PORT:-$API_PORT}:127.0.0.1")
    [ "${ACME_STAGING:-0}" = 1 ] && TLSOPT+=(-k)
else
    U="https://127.0.0.1:${SNARK_TEST_PORT:-$API_PORT}"; TLSOPT=(--cacert "$TLS_CERT")
fi
C=(curl -sS "${TLSOPT[@]}" -H "Authorization: Bearer $TOKEN")
ok() { echo "PASS: $*"; }; bad() { echo "FAIL: $*"; FAILED=1; }; FAILED=0
W=$(mktemp -d); CREATED=()
cleanup() {
    for v in "${CREATED[@]}"; do "${C[@]}" -X DELETE "$U/v1/vms/$v" >/dev/null 2>&1 || true; done
    rm -rf "$W"
}
trap cleanup EXIT

for v in $("${C[@]}" "$U/v1/vms" | jq -r '.vms[] | select(.name|startswith("lifecycle")) | .id'); do
    "${C[@]}" -X DELETE "$U/v1/vms/$v" >/dev/null && echo "note: deleted leftover lifecycle VM $v"
done

t0=$SECONDS
r=$("${C[@]}" -d '{"vcpus":1,"mem_mib":512,"name":"lifecycle","env":["SNARK_TEST_L=first"]}' "$U/v1/vms?wait=180")
id=$(jq -r .vm.id <<<"$r"); [ "$id" != null ] && CREATED+=("$id")
[ "$(jq -r .vm.status <<<"$r")" = running ] && ok "create $id running in $((SECONDS - t0))s" || { bad "create: $(jq -c . <<<"$r")"; exit 1; }
[ "$("${C[@]}" "$U/v1/vms" | jq -r --arg i "$id" '[.vms[].id]|index($i)')" != null ] && ok "list shows $id" || bad "list omits $id"
[ "$("${C[@]}" "$U/v1/images" | jq '.images|length')" -gt 0 ] && ok "images listed" || bad "no images listed"
"${C[@]}" "$U/v1/vms/$id/console" | grep -q '^SNARK-READY' && ok "console reports the guest ready" || bad "console log has no ready marker"

code=$("${C[@]}" -o /dev/null -w '%{http_code}' -d '{"add":["SNARK_TEST_M=live"],"rm":[]}' "$U/v1/vms/$id/environment")
[ "$code" = 200 ] && ok "environment changed while running" || bad "environment while running: HTTP $code"

"${C[@]}" -X POST "$U/v1/vms/$id/stop" >/dev/null
[ "$("${C[@]}" "$U/v1/vms/$id?wait=60" | jq -r .vm.status)" = stopped ] && ok "stop -> stopped" || bad "still not stopped"
code=$("${C[@]}" -o /dev/null -w '%{http_code}' -d '{"add":["SNARK_TEST_L=second"],"rm":[]}' "$U/v1/vms/$id/environment")
[ "$code" = 200 ] && ok "environment changed while stopped" || bad "environment while stopped: HTTP $code"

"${C[@]}" -X POST "$U/v1/vms/$id/start" >/dev/null
r=$("${C[@]}" "$U/v1/vms/$id?wait=180")
[ "$(jq -r .vm.status <<<"$r")" = running ] && ok "start after stop -> running" || bad "stopped vm refused: $(jq -c .vm <<<"$r")"

r=$("${C[@]}" "$U/v1/vms/$id/credentials")
jq -r .private_key <<<"$r" > "$W/key"; chmod 600 "$W/key"
jq -r .known_hosts <<<"$r" > "$W/kh"
host=$(jq -r .host <<<"$r"); port=$(jq -r .port <<<"$r"); user=$(jq -r .user <<<"$r")
target=$(getent ahostsv4 "$host" 2>/dev/null | awk '{print $1; exit}' || true); target=${target:-${DNS_RECORD_IP:-$host}}
[ "$(jq -r .vm_id <<<"$r")" = "$id" ] && ok "credentials fetched" || bad "credentials for the wrong vm"
S=(ssh -i "$W/key" -o UserKnownHostsFile="$W/kh" -o StrictHostKeyChecking=yes -o HostKeyAlias="[$host]:$port" -o BatchMode=yes -o ConnectTimeout=10 -p "$port" "$user@$target")
out=$("${S[@]}" 'printenv SNARK_TEST_L SNARK_TEST_M' 2>/dev/null | tr '\n' ' ')
[ "$out" = "second live " ] && ok "variables written while running and while stopped both reach the guest" || bad "printenv: $out"

gw=$(ip -4 route show default | awk '{print $3; exit}')
code=$("${C[@]}" -o "$W/g.json" -w '%{http_code}' -d "{\"dest\":\"$gw\",\"ports\":22,\"ttl_seconds\":300,\"note\":\"lifecycle\"}" "$U/v1/vms/$id/egress")
[ "$code" = 201 ] && ok "grant to $gw:22 created" || bad "grant failed: HTTP $code $(jq -r .error "$W/g.json" 2>/dev/null)"
[ "$("${C[@]}" "$U/v1/vms/$id/egress" | jq '.grants|length')" = 1 ] && ok "grant listed" || bad "grants list"
"${C[@]}" -X DELETE "$U/v1/vms/$id/egress" >/dev/null
[ "$("${C[@]}" "$U/v1/vms/$id/egress" | jq '.grants|length')" = 0 ] && ok "revoked all grants" || bad "grants remain after revoke"

"${C[@]}" -X DELETE "$U/v1/vms/$id" >/dev/null
for _ in $(seq 60); do [ "$("${C[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms/$id")" = 404 ] && break; sleep 1; done
[ "$("${C[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms/$id")" = 404 ] && ok "deleted, now 404" || bad "deleted vm still answers"
CREATED=()

[ $FAILED = 0 ] && echo "LIFECYCLE OK" || { echo "LIFECYCLE FAILED"; exit 1; }
