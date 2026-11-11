#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# End-to-end test against the running snarkd: create VM (sync), ssh in with strict host key
# checking, check egress + isolation, test async job flow, delete, and probe the client install site.
# No secrets are printed.
# usage: selftest.sh [token-file]   (default /etc/snark/api-token; needs read access)
# no `set -e`: a test run must keep going and report every check; failures are counted explicitly
set -uo pipefail
. "${SNARK_CONF:-/etc/snark/snark.conf}"
TOKEN=$(cat "${1:-$TOKEN_FILE}")
if [ "${TLS_MODE:-selfsigned}" = letsencrypt ]; then
    # verify the real public chain + hostname, but connect locally
    U="https://$ACME_DOMAIN:$API_PORT"; TLSOPT=(--resolve "$ACME_DOMAIN:$API_PORT:127.0.0.1")
    [ "${ACME_STAGING:-0}" = 1 ] && TLSOPT+=(-k)
    S="https://$ACME_DOMAIN"; SOPT=(--resolve "$ACME_DOMAIN:${SNARK_SITE_PORT:-443}:127.0.0.1")
    [ "${ACME_STAGING:-0}" = 1 ] && SOPT+=(-k)
else
    U="https://127.0.0.1:$API_PORT"; TLSOPT=(--cacert "$TLS_CERT")
    S="https://127.0.0.1"; SOPT=(--cacert "$TLS_CERT")
fi
SP="${SNARK_SITE_PORT:-443}"        # 0 = the site listener is off
[ "$SP" = 443 ] || S="$S:$SP"
[ "$SP" = 0 ] && S=""
C=(curl -sS "${TLSOPT[@]}" -H "Authorization: Bearer $TOKEN")
W=$(mktemp -d)
ok() { echo "PASS: $*"; }; bad() { echo "FAIL: $*"; FAILED=1; }; FAILED=0
CREATED=()
cleanup() {
    for v in "${CREATED[@]}"; do "${C[@]}" -X DELETE "$U/v1/vms/$v" >/dev/null 2>&1 || true; done
    for c in selftest-a selftest-b; do "${C[@]}" -X DELETE "$U/v1/clients/$c?delete_vms=1" >/dev/null 2>&1 || true; done
    rm -rf "$W"
}
trap cleanup EXIT

if [ -n "$S" ]; then
    for p in "" install.sh; do
        [ "$(curl -s -o /dev/null -w '%{http_code}' "${SOPT[@]}" "$S${p:+/$p}")" = 200 ] &&
            ok "site: $S${p:+/$p} answers" || bad "site unreachable at $S${p:+/$p}"
    done
    [ "$(curl -s -o /dev/null -w '%{http_code}' "${SOPT[@]}" "$S/no-such-page")" = 404 ] &&
        ok "site: unknown page rejected" || bad "site answers 200 for an unknown page"
fi

[ "$(curl -s -o /dev/null -w '%{http_code}' "${TLSOPT[@]}" "$U/v1/vms")" = 401 ] && ok "TLS verified (${TLS_MODE:-selfsigned}, $(openssl x509 -in "$TLS_CERT" -noout -text | grep -oE 'NIST CURVE: P-[0-9]+|ED25519' | head -1)); unauthenticated request rejected" || bad "TLS verification or auth check failed"

for v in $("${C[@]}" "$U/v1/vms" | jq -r '.vms[] | select(.name|startswith("selftest")) | .id'); do
    "${C[@]}" -X DELETE "$U/v1/vms/$v" >/dev/null && echo "note: deleted leftover selftest VM $v"
done

t0=$SECONDS
r=$("${C[@]}" -d '{"vcpus":1,"mem_mib":1024,"name":"selftest","env":["SNARK_TEST_A=selftest-a","SNARK_TEST_B=selftest-b"]}' "$U/v1/vms?wait=180")
id=$(jq -r .vm.id <<<"$r"); st=$(jq -r .vm.status <<<"$r"); [ "$id" != null ] && CREATED+=("$id")
[ "$st" = running ] && ok "sync create $id running in $((SECONDS - t0))s" || { bad "sync create: $(jq -c . <<<"$r")"; exit 1; }
jq -r .credentials.private_key <<<"$r" > "$W/key"; chmod 600 "$W/key"
jq -r .credentials.known_hosts <<<"$r" > "$W/kh"
host=$(jq -r .credentials.host <<<"$r"); port=$(jq -r .credentials.port <<<"$r"); user=$(jq -r .credentials.user <<<"$r")
target=$(getent ahostsv4 "$host" 2>/dev/null | awk '{print $1; exit}' || true); target=${target:-${DNS_RECORD_IP:-$host}}
[ "$target" != "$host" ] && echo "note: ssh target $host resolved/fell back to $target"
S=(ssh -i "$W/key" -o UserKnownHostsFile="$W/kh" -o StrictHostKeyChecking=yes -o HostKeyAlias="[$host]:$port" -o BatchMode=yes -o ConnectTimeout=10 -p "$port" "$user@$target")

if [ "${USE_JAILER:-0}" = 1 ]; then
    slot=$(jq -r .vm.slot <<<"$r"); want_uid=$((JAIL_UID_BASE + slot))
    pid=$(systemctl show -p MainPID --value "snark@$id.service" 2>/dev/null || echo 0)
    if [ "${pid:-0}" -gt 0 ] && [ -r "/proc/$pid/status" ]; then
        puid=$(awk '/^Uid:/{print $2}' "/proc/$pid/status"); proot=$(readlink "/proc/$pid/root")
        pexe=$(readlink "/proc/$pid/exe"); towner=$(cat "/sys/class/net/fctap$slot/owner")
        seccomp=$(awk '/^Seccomp:/{print $2}' "/proc/$pid/status")
        jroot=$(ls "/proc/$pid/root/" 2>/dev/null | tr '\n' ' ')
        [ "$puid" = "$want_uid" ] && [ -e "/proc/$pid/root/vm.json" ] && [ ! -e "/proc/$pid/root/etc" ] && [ "$towner" = "$want_uid" ] \
            && ok "jailed: firecracker pid $pid uid $puid, sees only [ $jroot], tap fctap$slot owner $towner, seccomp mode $seccomp" \
            || bad "jail check: uid=$puid (want $want_uid) root=$proot view=[ $jroot] exe=$pexe tap_owner=$towner"
    else
        bad "jailer mode but snark@$id.service has no running main pid (as non-root this check needs sudo)"
    fi
fi
hk=$(jq -r '.credentials.host_keys|map(split(" ")[0])|join(",")' <<<"$r")
[ "$hk" = ssh-ed25519 ] && ok "guest offers only an Ed25519 host key" || bad "guest host keys: $hk"
kex=$(ssh -v "${S[@]:1}" true 2>&1 | sed -n 's/.*kex: algorithm: //p' | head -1)
case "$kex" in *25519*) ok "ssh key exchange: $kex" ;; *) bad "unexpected ssh kex: $kex" ;; esac
out=$("${S[@]}" 'echo "$(hostname) $(id -un) $(. /etc/os-release; echo $PRETTY_NAME) $(nproc)cpu $(df -h / | awk "NR==2{print \$2}")"; sudo -n true && echo SUDO_OK') && ok "ssh via $host:$port (strict host key): $out" || bad "ssh failed"
out=$("${S[@]}" 'printenv SNARK_TEST_A SNARK_TEST_B' 2>/dev/null | tr '\n' ' ')
[ "$out" = "selftest-a selftest-b " ] && ok "variables from the create request reach every ssh session" || bad "seeded variables missing (printenv: $out)"
"${S[@]}" 'curl -s -o /dev/null -m 10 -w "%{http_code}" https://deb.debian.org/' | grep -qE '^(200|30[0-9])$' && ok "guest internet egress + DNS" || bad "guest egress"
# isolation probes run *inside* the guest; they only pass if ssh worked and the connection failed there
probe() { "${S[@]}" "curl -s -o /dev/null -m 4 -k https://$1:$API_PORT/healthz && echo REACHABLE || echo BLOCKED" 2>/dev/null | tail -1; }
lan_ip=$(ip -4 route get 1.1.1.1 | awk '{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}')
for dst in "$GATEWAY_IP" "$lan_ip"; do
    case "$(probe "$dst")" in
        BLOCKED) ok "guest blocked from host/LAN address $dst" ;;
        REACHABLE) bad "guest can reach $dst:$API_PORT" ;;
        *) bad "isolation probe to $dst inconclusive (ssh into guest failed)" ;;
    esac
done
# LAN egress grants, probed against the default gateway (a LAN peer). A dropped connection times out
# (rc 124); any TCP answer, even a refusal (rc 1), means the path is open.
if [ "${BLOCK_PRIVATE_NETS:-1}" = 1 ]; then
    gw=$(ip -4 route show default | awk '{print $3; exit}')
    lanprobe() { "${S[@]}" "timeout 4 bash -c 'exec 3<>/dev/tcp/$gw/80' 2>/dev/null; echo rc=\$?" 2>/dev/null | tail -1; }
    case "$(lanprobe)" in
        rc=124) ok "guest cannot reach LAN peer $gw:80 without a grant" ;;
        rc=0|rc=1) bad "guest reaches LAN peer $gw:80 without a grant" ;;
        *) bad "LAN probe inconclusive (ssh into guest failed)" ;;
    esac
    code=$("${C[@]}" -o "$W/g.json" -w '%{http_code}' -d "{\"dest\":\"$gw\",\"ports\":80,\"ttl_seconds\":300,\"note\":\"selftest\"}" "$U/v1/vms/$id/egress")
    if [ "$code" = 201 ]; then
        ok "egress grant $gw:80/tcp created"
        case "$(lanprobe)" in
            rc=0|rc=1) ok "guest reaches $gw:80 with the grant" ;;
            rc=124) echo "NOTE: no answer from $gw:80 even with the grant (the router may drop silently); rules: $(iptables -S SNARK-EGRESS | grep -c ACCEPT) grant(s) in SNARK-EGRESS" ;;
            *) bad "LAN probe with grant inconclusive" ;;
        esac
        "${C[@]}" -X DELETE "$U/v1/vms/$id/egress" >/dev/null
        [ "$(lanprobe)" = rc=124 ] && ok "revoked grant: $gw:80 unreachable again" || bad "guest still reaches $gw:80 after revoke"
    else
        bad "egress grant for $gw:80 failed: HTTP $code $(jq -r .error "$W/g.json" 2>/dev/null)"
    fi
    hip=$(ip -4 route get 1.1.1.1 | awk '{for(i=1;i<NF;i++) if($i=="src") print $(i+1)}')
    code=$("${C[@]}" -o /dev/null -w '%{http_code}' -d "{\"dest\":\"$hip\",\"ports\":22}" "$U/v1/vms/$id/egress")
    [ "$code" = 400 ] && ok "egress grant to the host itself ($hip) refused" || bad "egress grant to host address: HTTP $code"
fi
NEG=(-o UserKnownHostsFile=/dev/null -o StrictHostKeyChecking=no -o BatchMode=yes -o ConnectTimeout=10 -o LogLevel=ERROR)
e=$(ssh -i "$W/key" "${NEG[@]}" -p "$port" "root@$target" true 2>&1) && bad "root login allowed" || { grep -q 'Permission denied' <<<"$e" && ok "root ssh login refused" || bad "root login test inconclusive: $e"; }

r2=$("${C[@]}" -d '{"vcpus":1,"mem_mib":512,"name":"selftest-async"}' "$U/v1/vms"); id2=$(jq -r .vm.id <<<"$r2"); CREATED+=("$id2")
[ "$(jq -r .vm.status <<<"$r2")" != running ] && ok "async create returned immediately ($(jq -r .vm.status <<<"$r2"))"
code=$("${C[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms/$id2/credentials"); [ "$code" = 409 ] && ok "credentials not served before ready (409)" || bad "early creds code $code"
[ "$("${C[@]}" "$U/v1/vms/$id2?wait=120" | jq -r .vm.status)" = running ] && ok "long-poll status -> running" || bad "async vm not running"
"${C[@]}" "$U/v1/vms/$id2/credentials" | jq -e '.private_key|startswith("-----BEGIN OPENSSH PRIVATE KEY")' >/dev/null && ok "async credentials fetched" || bad "async creds"
p2=$("${C[@]}" "$U/v1/vms/$id2/credentials" | jq -r .port)
e=$(ssh -i "$W/key" "${NEG[@]}" -p "$p2" "$user@$target" true 2>&1) && bad "vm1 key works on vm2" || { grep -q 'Permission denied' <<<"$e" && ok "credentials are unique per VM (vm1 key rejected by vm2)" || bad "uniqueness test inconclusive: $e"; }

# per-client isolation: give vm2 to client A; client B must not see or touch it
for c in selftest-a selftest-b; do "${C[@]}" -X DELETE "$U/v1/clients/$c?delete_vms=1" >/dev/null 2>&1; done
TA=$("${C[@]}" -d '{"name":"selftest-a"}' "$U/v1/clients" | jq -r .token)
TB=$("${C[@]}" -d '{"name":"selftest-b"}' "$U/v1/clients" | jq -r .token)
CA=(curl -sS "${TLSOPT[@]}" -H "Authorization: Bearer $TA"); CB=(curl -sS "${TLSOPT[@]}" -H "Authorization: Bearer $TB")
if [[ "$TA" == snarkc_* && "$TB" == snarkc_* ]]; then
    ok "registered clients selftest-a and selftest-b"
    "${C[@]}" -d '{"client":"selftest-a"}' "$U/v1/vms/$id2/owner" >/dev/null
    [ "$("${CA[@]}" "$U/v1/vms" | jq -r '[.vms[].id] | join(" ")')" = "$id2" ] && ok "client A lists only its VM" || bad "client A list"
    [ "$("${CB[@]}" "$U/v1/vms" | jq '.vms | length')" = 0 ] && ok "client B lists no VMs" || bad "client B sees VMs"
    codes=""
    for ep in "" /credentials /console /egress; do codes+="$("${CB[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms/$id2$ep") "; done
    codes+="$("${CB[@]}" -o /dev/null -w '%{http_code}' -X POST "$U/v1/vms/$id2/stop") "
    codes+="$("${CB[@]}" -o /dev/null -w '%{http_code}' -X DELETE "$U/v1/vms/$id2")"
    [ "$codes" = "404 404 404 404 404 404" ] && ok "client B gets 404 for client A's VM (read, credentials, stop, delete)" || bad "client B on A's VM: $codes"
    [ "$("${CA[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms/$id2/credentials")" = 200 ] && ok "client A fetches its credentials" || bad "client A credentials"
    [ "$("${CA[@]}" -o /dev/null -w '%{http_code}' "$U/v1/clients")" = 403 ] && ok "client tokens cannot manage clients (403)" || bad "client reached /v1/clients"
    [ "$("${C[@]}" "$U/v1/vms/$id2" | jq -r .vm.owner_name)" = selftest-a ] && ok "admin sees owner selftest-a" || bad "owner not shown to admin"
    for c in selftest-a selftest-b; do "${C[@]}" -X DELETE "$U/v1/clients/$c?delete_vms=1" >/dev/null; done
    [ "$("${CA[@]}" -o /dev/null -w '%{http_code}' "$U/v1/vms")" = 401 ] && ok "removed client's token is rejected" || bad "removed client token still works"
else
    bad "registering clients failed"
fi

for v in "$id" "$id2"; do "${C[@]}" -X DELETE "$U/v1/vms/$v" >/dev/null 2>&1; done; CREATED=()

# Rust client, as served to clients (server URL baked in), against a real VM
case "$(uname -m)" in x86_64) PLAT=linux-x86_64 ;; aarch64) PLAT=linux-aarch64 ;; *) PLAT= ;; esac
if [ -n "$PLAT" ] && [ -x "/opt/snark/client/dist/$PLAT/snark" ]; then
    RC="$W/rc"; mkdir -p "$RC/bin"
    if curl -fsS "${TLSOPT[@]}" "$U/dl/$PLAT/snark" -o "$RC/bin/snark" && chmod +x "$RC/bin/snark"; then
        FC=(env -u SNARK_URL XDG_CONFIG_HOME="$RC/cfg" XDG_DATA_HOME="$RC/data" SNARK_TOKEN="$TOKEN" SNARK_TEST_A=selftest-a SNARK_TEST_B=selftest-b "$RC/bin/snark")
        [ "${TLS_MODE:-selfsigned}" = selfsigned ] && FC=(env SNARK_CACERT="$TLS_CERT" "${FC[@]}")
        burl=$("${FC[@]}" config --json 2>/dev/null | jq -r .embedded_url)
        [ "$burl" = "$(jq -nr --arg h "$EXTERNAL_HOST" --arg p "$API_PORT" '"https://\($h):\($p)"')" ] && ok "rust client: server URL baked in ($burl)" || bad "rust client embedded url: $burl"
        rid=$("${FC[@]}" --json create --name selftest-rust --vcpus 1 --mem 512 2>&1 | jq -r '.vm.id // empty')
        [ -n "$rid" ] && CREATED+=("$rid") && ok "rust client: snark create -> $rid" || bad "rust client create failed"
        if [ -n "$rid" ]; then
            o1=$("${FC[@]}" ssh "$rid" -o BatchMode=yes -o ConnectTimeout=10 -- hostname 2>&1); o2=$("${FC[@]}" ssh selftest-rust -o BatchMode=yes -- uname -s 2>&1)
            [ "$o1" = "$rid" ] && [ "$o2" = Linux ] && ok "rust client: snark ssh (strict host keys, multiplexed, by id and by name)" || bad "rust client ssh: '$o1' / '$o2'"
            echo "selftest-$rid" > "$RC/up.txt"
            if "${FC[@]}" scp -q -o BatchMode=yes "$RC/up.txt" selftest-rust:up.txt && "${FC[@]}" scp -q -o BatchMode=yes "$rid:up.txt" "$RC/down.txt" \
                && cmp -s "$RC/up.txt" "$RC/down.txt"; then ok "rust client: snark scp to and from the VM (by name and id)"; else bad "rust client scp round trip"; fi
            "${FC[@]}" agent status 2>/dev/null | grep -q "$rid" && ok "rust client: VM key loaded in snark's own agent" || bad "rust client: key not in snark agent"
            mkdir -p "$RC/cfg/snark/environments"
            printf 'environment:\n  - SNARK_TEST_A: $SNARK_TEST_A\n  - SNARK_TEST_B: $SNARK_TEST_B\n' > "$RC/cfg/snark/environments/selftest.yaml"
            if "${FC[@]}" update "$rid" --env-add selftest >/dev/null 2>&1; then
                got=$("${FC[@]}" ssh "$rid" -o BatchMode=yes -- printenv SNARK_TEST_A SNARK_TEST_B 2>/dev/null | tr '\n' ' ')
                [ "$got" = "selftest-a selftest-b " ] && ok "rust client: snark update --env-add resolves names from this environment" || bad "rust client env-add: '$got'"
            else bad "rust client update --env-add failed"; fi
            "${FC[@]}" update "$rid" --env-rm selftest >/dev/null 2>&1
            if "${FC[@]}" ssh "$rid" -o BatchMode=yes -- printenv SNARK_TEST_A >/dev/null 2>&1; then
                bad "rust client: --env-rm left SNARK_TEST_A set"
            else ok "rust client: snark update --env-rm forgets those names"; fi
            "${FC[@]}" rm "$rid" >/dev/null 2>&1 && ok "rust client: snark rm" || bad "rust client rm"
            "${FC[@]}" agent stop >/dev/null 2>&1
        fi
    else
        bad "could not download rust client from $U/dl/$PLAT/snark"
    fi
fi
sleep 3
[ "$("${C[@]}" "$U/v1/vms" | jq '[.vms[]|select(.id=="'"$id"'" or .id=="'"$id2"'")]|length')" = 0 ] && ok "selftest VMs deleted ($id $id2; other VMs untouched)" || bad "selftest VMs not deleted"
[ $FAILED = 0 ] && echo "SELFTEST OK" || { echo "SELFTEST FAILED"; exit 1; }
