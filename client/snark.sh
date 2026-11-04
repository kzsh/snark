#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# snark - client for the snarkd microVM API.
#   install: curl -fsSL https://<server>:8443/snark.sh -o ~/.local/bin/snark && chmod +x ~/.local/bin/snark
#   auth:    export SNARK_TOKEN=<token>   (or put it in ~/.config/snark/token, mode 600)
#   server:  SNARK_URL defaults to the server this copy was downloaded from; override with SNARK_URL=...
#            self-signed server: SNARK_CACERT=cert.pem (or SNARK_INSECURE=1)
#   snark create [vcpus] [mem_mib] [disk_gib] [ttl_seconds]   # waits, saves ./<id>.key + ./<id>.known_hosts
#   snark create-async [...]         # returns immediately with job/vm id
#   snark status <id> [wait_seconds] # long-polls while provisioning
#   snark creds <id>                 # fetch credentials, save key + known_hosts
#   snark ssh <id> [cmd...]          # ssh using saved files (connection is multiplexed/reused for 10 min)
#   snark list | images | console <id> | start <id> | stop <id> | delete <id>
set -euo pipefail
usage() { awk 'NR>1 && /^#/ {if (/SPDX-License-Identifier/) next; sub(/^# ?/, ""); print; next} NR>1 {exit}' "$0"; }
SNARK_DEFAULT_URL="__SNARK_DEFAULT_URL__"   # filled in by the server when downloaded from /snark.sh
cmd=${1:-help}; shift || true
case "$cmd" in help|-h|--help) usage; exit 0 ;; esac
if [ -z "${SNARK_URL:-}" ]; then
    case "$SNARK_DEFAULT_URL" in __*) echo "set SNARK_URL (e.g. https://vm.example.com:8443)" >&2; exit 1 ;; esac
    SNARK_URL=$SNARK_DEFAULT_URL
fi
TOKEN_FILE=${SNARK_TOKEN_FILE:-${XDG_CONFIG_HOME:-$HOME/.config}/snark/token}
if [ -z "${SNARK_TOKEN:-}" ] && [ -r "$TOKEN_FILE" ]; then SNARK_TOKEN=$(tr -d '[:space:]' < "$TOKEN_FILE"); fi
: "${SNARK_TOKEN:?set SNARK_TOKEN or write it to $TOKEN_FILE}"
CURL=(curl -sS --fail-with-body -H "Authorization: Bearer $SNARK_TOKEN")
[ -n "${SNARK_CACERT:-}" ] && CURL+=(--cacert "$SNARK_CACERT")
[ "${SNARK_INSECURE:-0}" = 1 ] && CURL+=(-k)

body() { jq -nc --argjson v "${1:-null}" --argjson m "${2:-null}" --argjson d "${3:-null}" --argjson t "${4:-null}" \
    '{vcpus:$v,mem_mib:$m,disk_gib:$d,ttl_seconds:$t}|with_entries(select(.value!=null))'; }

save_creds() { # json on stdin
    local j id; j=$(cat); id=$(jq -r .vm_id <<<"$j")
    umask 077
    jq -r .private_key <<<"$j" > "$id.key"
    jq -r .known_hosts <<<"$j" > "$id.known_hosts"
    jq -r '"\(.user) \(.host) \(.port)"' <<<"$j" > "$id.target"
    echo "saved $id.key $id.known_hosts" >&2
    echo "ssh -i $id.key -o UserKnownHostsFile=$id.known_hosts -o StrictHostKeyChecking=yes -p $(jq -r .port <<<"$j") $(jq -r .user <<<"$j")@$(jq -r .host <<<"$j")"
}

case "$cmd" in
    create)
        r=$("${CURL[@]}" -H 'Content-Type: application/json' -d "$(body "$@")" "$SNARK_URL/v1/vms?wait=300")
        if jq -e .credentials >/dev/null <<<"$r"; then jq -c .vm <<<"$r" >&2; jq .credentials <<<"$r" | save_creds
        else jq . <<<"$r"; fi ;;
    create-async) "${CURL[@]}" -H 'Content-Type: application/json' -d "$(body "$@")" "$SNARK_URL/v1/vms" | jq . ;;
    status)  "${CURL[@]}" "$SNARK_URL/v1/vms/$1?wait=${2:-0}" | jq . ;;
    creds)   "${CURL[@]}" "$SNARK_URL/v1/vms/$1/credentials?wait=${2:-300}" | save_creds ;;
    ssh)     # multiplexed: repeated `snark ssh <id> cmd` calls reuse one TCP/ssh connection (fast, flood-limit friendly)
             id=$1; shift; read -r u h p < "$id.target"; mkdir -p "${XDG_RUNTIME_DIR:-/tmp}/snark-ssh"
             exec ssh -i "$id.key" -o UserKnownHostsFile="$id.known_hosts" -o StrictHostKeyChecking=yes \
                 -o ControlMaster=auto -o ControlPersist=10m -o ControlPath="${XDG_RUNTIME_DIR:-/tmp}/snark-ssh/%C" \
                 -o ServerAliveInterval=30 -p "$p" "$u@$h" "$@" ;;
    list)    "${CURL[@]}" "$SNARK_URL/v1/vms" | jq -r '.vms[] | [.id, .status, .name, "\(.ssh_host):\(.ssh_port)", "\(.vcpus)cpu/\(.mem_mib)M/\(.disk_gib)G"] | @tsv' ;;
    images)  "${CURL[@]}" "$SNARK_URL/v1/images" | jq . ;;
    console) "${CURL[@]}" "$SNARK_URL/v1/vms/$1/console" ;;
    start|stop) "${CURL[@]}" -X POST "$SNARK_URL/v1/vms/$1/$cmd" | jq . ;;
    delete)  "${CURL[@]}" -X DELETE "$SNARK_URL/v1/vms/$1" | jq . ; rm -f "$1.key" "$1.known_hosts" "$1.target" ;;
    url)     echo "$SNARK_URL" ;;
    *) usage; exit 1 ;;
esac
