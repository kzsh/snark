# HTTP API

All `/v1` routes require `Authorization: Bearer <token>`, either the admin token or a client token
(see [Client computers and tokens](client-computers.md)). With a client token, the VM
routes only cover that client's VMs; other VMs answer `404` as if they did not exist. Responses are
JSON.

| method | path | description |
|---|---|---|
| `POST` | `/v1/vms` | create a VM; returns `202 {vm}` immediately |
| `POST` | `/v1/vms?wait=SECONDS` | create and wait; returns `201 {vm, credentials}` when running, `500 {vm, error}` on failure, `202 {vm}` if the wait ran out |
| `GET` | `/v1/vms` | list VMs |
| `GET` | `/v1/vms/{id}[?wait=SECONDS]` | one VM; with `wait`, blocks while the VM is in a transitional state |
| `GET` | `/v1/vms/{id}/credentials[?wait=SECONDS]` | SSH credentials; `409` until the VM is running |
| `GET` | `/v1/vms/{id}/console` | provisioning log and serial console (last 64 KiB each) |
| `POST` | `/v1/vms/{id}/environment` | seed or forget variables in the VM's `/etc/environment`; `409` while the VM is provisioning or switching |
| `POST` | `/v1/vms/{id}/stop` | graceful shutdown; disk, keys and port are kept |
| `POST` | `/v1/vms/{id}/start` | start a stopped VM |
| `DELETE` | `/v1/vms/{id}` | stop and delete everything, also during provisioning |
| `GET` | `/v1/vms/{id}/egress` | LAN grants, egress policy and grantable networks |
| `POST` | `/v1/vms/{id}/egress` | grant access to a LAN IP and port (range); `201`, or `200` if an identical grant existed (its TTL and note are updated) |
| `DELETE` | `/v1/vms/{id}/egress/{grant_id}` | revoke one grant |
| `DELETE` | `/v1/vms/{id}/egress` | revoke all grants of the VM |
| `GET` | `/v1/images` | available images and the default |
| `GET` | `/v1/whoami` | `{"role": "admin"}` or `{"role": "client", "client": {...}}` |
| `GET` | `/v1/clients` | admin: registered clients, with VM counts and last use |
| `POST` | `/v1/clients` | admin: `{"name": "laptop", "replace": false}` registers a client; the response contains its token, shown only this once. `replace` issues a new token to an existing client |
| `DELETE` | `/v1/clients/{id or name}[?delete_vms=1]` | admin: remove a client; `409` while it owns VMs unless `delete_vms=1` |
| `POST` | `/v1/vms/{id}/owner` | admin: `{"client": "laptop"}` transfers a VM (`null` = admin) |
| `GET` | `/healthz` | liveness, no authentication |

The maximum `wait` is 600 seconds.

Create request body (all fields optional):

```json
{"name": "ci-42", "image": "debian-13", "vcpus": 2, "mem_mib": 2048, "disk_gib": 10, "ttl_seconds": 3600,
 "env": ["GITHUB_TOKEN=ghp_…", "GIT_EMAIL=me@example.com"]}
```

VM states:

- `queued` → `provisioning` → `running`, or `failed` (reason in `error` and in `/console`)
- `running` → `stopping` → `stopped` → `starting` → `running`
- any → `deleting` → removed

A VM whose guest shuts itself down becomes `stopped`. After a host reboot, VMs that were running
are started again (`AUTOSTART=1`) with the same address, port and keys.

Credentials response:

```json
{
  "vm_id": "vm-3f9c1a02b7",
  "user": "debian",
  "host": "vm.example.com",
  "port": 22000,
  "private_key": "-----BEGIN OPENSSH PRIVATE KEY-----\n...",
  "public_key": "ssh-ed25519 AAAA... debian@vm-3f9c1a02b7",
  "host_keys": ["ssh-ed25519 AAAA..."],
  "known_hosts": "[vm.example.com]:22000 ssh-ed25519 AAAA...\n",
  "ssh_command": "ssh -i vm-3f9c1a02b7.key -o UserKnownHostsFile=vm-3f9c1a02b7.known_hosts -p 22000 debian@vm.example.com"
}
```

Grant request (`proto` defaults to `tcp`, `ttl_seconds` to 0 = until revoked or the VM is deleted):

```json
{"dest": "192.168.1.20", "ports": "445", "proto": "tcp", "ttl_seconds": 7200, "note": "file share"}
```

Egress response (the `POST` response also contains the `grant`):

```json
{
  "vm_id": "vm-3f9c1a02b7",
  "guest_ip": "172.30.0.10",
  "grants": [{"id": "g-5be0c2a1", "proto": "tcp", "dest": "192.168.1.20", "ports": "445",
              "created_at": 1767312000.0, "expires_at": 1767319200.0, "note": "file share"}],
  "policy": {"internet": "open", "private": "grants"},
  "grantable": ["192.168.1.0/24"],
  "max_grants": 32
}
```

`known_hosts` contains the host key the guest generated and reported at first boot, so clients can
connect with `StrictHostKeyChecking=yes`.

Example with curl:

```sh
curl -H "Authorization: Bearer $TOKEN" -d '{"ttl_seconds": 3600}' \
     "https://vm.example.com:8443/v1/vms?wait=300"
```

Error responses have the form `{"error": "..."}`. Rate-limited requests get `429` with a
`Retry-After` header.

## Install files and documentation

`GET /healthz` answers `{"ok": true}` on both listeners without a token. Everything else below
`SNARK_SITE_PORT` (443) is public, so a computer with no server URL still knows what to run:

| method | path | description |
|---|---|---|
| `GET` | `/` | what to run on a new client computer: the installer, the token file, the TLS mode and the VM ssh port range |
| `GET` | `/docs`, `/docs/{page}` | these pages, rendered from `docs/` on the server |
| `GET` | `/cert.pem` | the server certificate, for clients behind `curl --cacert` and `snark --cacert` (self-signed mode only) |
| `GET` | `/install.sh`, `/snark.sh[.sha256]` | installers, with this server's API URL substituted |
| `GET` | `/dl[/<platform>/<bin>[.sha256]]`, `/snark[.sha256]` | `snark` and `snark-tui` for every platform, the licenses, and the checksums |

All of these answer on `API_PORT` (8443) too, for hosts that already know the URL; those paths are
the API's public half.
