# microvm-host

HTTP(S) API that boots **Debian 13 Firecracker microVMs** on this host, generates a unique SSH
keypair per VM, installs it in the guest, and hands the credentials back to the caller.
Boot to ssh-ready takes about 6 s.

```
client ──HTTPS + Bearer token──▶ fcvmd (python, user "microvm", unprivileged)
                                   │ runs scripts/vm-{create,start,stop,destroy}.sh
                                   │ systemctl start microvm@<id>   (allowed by a narrow polkit rule)
                                   ▼
            systemd unit microvm@<id> ─▶ jailer (root) ─▶ firecracker (uid 900000+slot, chroot, seccomp)
                                   │ tap fctapN (owned by that uid only) on bridge fcbr0, NAT egress
host:22000+N ──DNAT──▶ 172.30.0.(10+N):22
```

## Why not an existing framework
* **NVIDIA OpenShell**: a policy-enforcing sandbox runtime for AI agents, with its own gateway and CLI. It doesn't
  provide "plain Debian VM + SSH creds over a simple authenticated HTTP API".
* **Weave Ignite / flintlock**: archived or unmaintained.
* **firecracker-containerd / Kata**: container runtimes, not "give me a VM with SSH".
* **E2B**: the open-source infra needs Nomad, Consul and GCP.

So this repo is small and purpose-built, modelled on fly.io Machines:
* a per-host daemon with a persistent state machine;
* async create plus `?wait=` long-poll;
* a tiny guest init driven by injected config.

## Layout
| path | what |
|---|---|
| `setup/install.sh` | one-time root install (user, files, token, TLS, systemd, ufw, self-test) |
| `setup/tls-letsencrypt.sh`, `tls-deploy-hook.sh` | root: ACME DNS-01 (Cloudflare) issuance, renewal install and hot reload |
| `setup/jail-{run,stop,clean}.sh`, `systemd/microvm@.service`, `polkit/50-microvm.rules` | root side of the per-VM jailer units |
| `setup/net-up.sh` / `net-down.sh` | root: bridge, tap pool owned by `microvm`, NAT/DNAT, isolation |
| `scripts/build-image.sh` | **unprivileged**: Debian genericcloud image to Firecracker rootfs (debugfs, no mounts) |
| `scripts/vm-*.sh` | per-VM create/start/stop/destroy (unprivileged) |
| `guest/` | `fcvm-init` (sets IP, user, authorized_keys and host keys from kernel cmdline `fcvm.*`), readiness unit |
| `service/fcvmd.py` | the API daemon (stdlib only) |
| `client-rs/` | Rust clients: `fcvm-core` (lib), `fcvm` (CLI), `fcvm-tui` (dashboard); `build-dist.sh` |
| `client/install.sh`, `client/fcvm.sh` | served client installer; legacy bash client |

Installed paths:
* code: `/opt/microvm`
* config: `/etc/microvm/microvm.conf`
* token: `/etc/microvm/api-token`
* TLS cert: `/etc/microvm/tls/`
* state: `/var/lib/microvm/{images,vms}`

## Install
```
sudo ./setup/install.sh          # runs an end-to-end self-test at the end
sudo cat /etc/microvm/api-token  # the expected "Authorization: Bearer <token>"
```
### Publicly trusted TLS (Let's Encrypt, no client cert distribution)
This uses DNS-01 via Cloudflare, so no inbound port 80 is needed. The name may point at a LAN IP.

1. Create a Cloudflare API token with **Zone → DNS → Edit** on the zone.
2. Put it in a root-only file:
   ```
   sudo install -m 600 /dev/null /etc/microvm/cloudflare.ini
   echo 'dns_cloudflare_api_token = <token>' | sudo tee /etc/microvm/cloudflare.ini >/dev/null
   ```
3. Edit `/etc/microvm/microvm.conf`:
   ```
   TLS_MODE=letsencrypt
   ACME_DOMAIN=snark.example.com
   ACME_EMAIL=admin@example.com
   EXTERNAL_HOST=snark.example.com
   DNS_RECORD_IP=192.0.2.10       # optional: setup creates/updates the A record (DNS-only)
   ```
4. Re-run `sudo ./setup/install.sh`.

The result:
* an ECDSA P-384 certificate with an ECDSA chain;
* auto-renewal via `certbot.timer`;
* the renewal hook hot-reloads fcvmd (`systemctl reload fcvmd`), so VMs are untouched.

Rotate the token with `openssl rand -hex 32 | sudo tee /etc/microvm/api-token && sudo systemctl restart fcvmd`.

## API
Every `/v1` route needs the header `Authorization: Bearer <token>`.

TLS uses TLS 1.3 with X25519 key exchange and an ECDSA P-384 certificate:
* `TLS_MODE=selfsigned`: give clients `/etc/microvm/tls/cert.pem` (`curl --cacert`).
* `TLS_MODE=letsencrypt`: clients need nothing extra.

| method | path | notes |
|---|---|---|
| POST | `/v1/vms?wait=300` | sync: blocks until ready, returns `201 {vm, credentials}` |
| POST | `/v1/vms` | async job: `202 {vm}` with `status: queued/provisioning` |
| GET | `/v1/vms/{id}?wait=60` | long-polls until not transitional |
| GET | `/v1/vms/{id}/credentials[?wait=N]` | `409` until running |
| GET | `/v1/vms` | list |
| GET | `/v1/vms/{id}/console` | provisioning log plus serial console (debugging) |
| POST | `/v1/vms/{id}/stop` or `/start` | VM keeps its disk, credentials and ssh port |
| DELETE | `/v1/vms/{id}` | kill and delete everything (also works mid-provisioning) |
| GET | `/v1/images`, `/healthz` | `/healthz` needs no auth |
| GET | `/install.sh`, `/dl/...`, `/fcvm.sh` | client installer, binaries, legacy bash client (no auth) |

The create body is optional:

```json
{"vcpus":2,"mem_mib":2048,"disk_gib":10,"ttl_seconds":3600,"name":"ci-42","image":"debian-13"}
```

Defaults and limits are in `microvm.conf`. A VM with `ttl_seconds` set is deleted automatically when it expires.

States:
* `queued` → `provisioning` → `running`, or `failed` (the error is in `.error` and `/console`);
* `stopping` → `stopped` → `starting` → `running`;
* `deleting` → gone.

A credentials response looks like:

```json
{"vm_id":"vm-…","user":"debian","host":"192.0.2.10","port":22000,
 "private_key":"-----BEGIN OPENSSH PRIVATE KEY-----…","public_key":"ssh-ed25519 …",
 "host_keys":["ssh-ed25519 …"],"known_hosts":"[192.0.2.10]:22000 ssh-ed25519 …\n",
 "ssh_command":"ssh -i vm-….key -o UserKnownHostsFile=vm-….known_hosts -p 22000 debian@192.0.2.10"}
```

`known_hosts` contains the guest's own host keys. The guest reports them over the serial console at
first boot, so clients can use `StrictHostKeyChecking=yes` without trust-on-first-use.

### Clients: `fcvm` (CLI) and `fcvm-tui` (live dashboard)
Rust, in `client-rs/`, as a workspace of three crates:

| crate | binary | what |
|---|---|---|
| `fcvm-core` | (lib) | config resolution, HTTPS client (rustls + Mozilla roots, `--cacert`/`--insecure`), API types, credential cache, `ssh_config` generation |
| `fcvm-cli` | `fcvm` | `create`, `ls`, `status --wait`, `creds`, `ssh`, `ssh-config`, `console`, `start`, `stop`, `rm`, `images`, `login`, `config`; `--json` everywhere |
| `fcvm-tui` | `fcvm-tui` | auto-refreshing VM/job table with states (1s while anything is busy); create form, delete, start/stop, console viewer; Enter = ssh |

Install on a client (Linux x86_64/aarch64 static, macOS arm64/x86_64). The server publishes them
without auth; downloaded binaries already know the server URL:
```
curl -fsSL https://snark.example.com:8443/install.sh | sh     # -> ~/.local/bin/{fcvm,fcvm-tui}, verifies sha256
fcvm login                                              # paste token -> ~/.config/fcvm/token (0600)
fcvm create --name web            # waits, caches creds in ~/.local/share/fcvm/vms/<id>/
fcvm ssh web                      # by name or id; multiplexed; strict host-key checking
fcvm ssh web uname -a             # remote command
fcvm ssh web -L 8080:localhost:80 # ssh options
fcvm-tui                          # dashboard
```
For plain `ssh`, `scp` and `rsync`, add `Include ~/.local/share/fcvm/ssh_config` to `~/.ssh/config`.
Then `ssh web` and `rsync -a dir/ web:` work.

Other endpoints:
* `GET /dl` lists platforms and checksums.
* `GET /dl/<platform>/<fcvm|fcvm-tui>[.sha256]` serves one binary or its checksum.
* `GET /fcvm.sh` is the legacy bash client, a fallback for other platforms.

Server-side builds need rustup, zig and cargo-zigbuild (all user-local), then `client-rs/build-dist.sh`,
then `setup/install.sh`.

### Examples### Examples
```
curl --cacert cert.pem -H "Authorization: Bearer $TOKEN" -d '{}' "https://192.0.2.10:8443/v1/vms?wait=300"

fcvm create --vcpus 2 --mem 2048 --disk 20 --ttl 3600
fcvm --json create --no-wait --name job1; fcvm status job1 --wait 120; fcvm creds job1
fcvm rm job1
```

## Guests
* Image: Debian 13 genericcloud with cloud-init disabled. Kernel: the Firecracker CI 6.1 build.
* User: `debian`, with passwordless sudo.
* SSH: password login and root login are disabled.
* Disk: root fs grows to `disk_gib` on first boot.
* Network egress: NAT to the internet.
* Isolation: guests can't reach the host, the LAN, RFC1918 ranges or other guests (`BLOCK_PRIVATE_NETS=1`).
* Rebuild or add images as the service user. Running VMs are unaffected:
  ```
  sudo -u microvm env TMPDIR=/var/lib/microvm/tmp /opt/microvm/scripts/build-image.sh debian-13
  sudo -u microvm env TMPDIR=/var/lib/microvm/tmp /opt/microvm/scripts/build-image.sh debian-12
  ```

## Monitoring: `sudo fcvm-top`
A btop-style live view of the host, run on the server. It's the fourth crate in `client-rs/`.
It reads `/proc`, `/sys`, systemd, the journal and the state dir directly, so it keeps working when
fcvmd is down.

* **Host:** CPU total, per-core and history; memory, including RAM committed to VMs; swap; load; disk
  usage of the state dir and of VM disks; throughput on the LAN interface and on `fcbr0`, with history.
* **Services:** state and restarts of `fcvmd`, `microvm-net` and `certbot.timer`; API liveness and
  latency; days left on the TLS cert and the next renewal check; slots and memory budget used; auth
  failures and 429s in the last hour.
* **VMs:** status, slot, port, Firecracker PID, jailed uid, CPU%, RSS, threads, real vs. allocated disk,
  per-VM network rates from the tap, established SSH connections (if conntrack procfs exists), uptime
  and TTL.
* **Orphans:** Firecracker processes without a state dir are flagged as `orphan`.
* **Panes:** details for the selected VM with a CPU sparkline, or its live serial console (Tab), plus a
  streaming event journal of fcvmd and the VM units (`a` toggles HTTP access lines).
* **Actions:** `s` stop/start, `R` restart, `d` delete, through the API with the server's token.

## Operations
* `systemctl restart fcvmd`: VMs keep running (`KillMode=process`) and are re-adopted.
* After a host reboot, VMs that were running restart automatically (`AUTOSTART=1`) with the same IP, port and keys.
* Logs: `journalctl -u fcvmd` and `journalctl -u 'microvm@*'`; `systemctl list-units 'microvm@*'` lists running VMs. Per-VM files: `/var/lib/microvm/vms/<id>/{provision.log,console.log}`.
* Capacity: `SLOT_COUNT` (64) concurrent VMs, plus a `MAX_TOTAL_MEM_MIB` memory budget.
* External access: clients connect to `EXTERNAL_HOST:22000-22063` and `:8443`. For access from outside the
  LAN, forward those ports on the router (or set `EXTERNAL_HOST` to a public name or IP).
* Uninstall: `systemctl disable --now fcvmd microvm-net && /opt/microvm/setup/net-down.sh`.

## Rate limiting (agent-friendly)
LLM agents often drive VMs with many short `ssh host cmd` connections, which looks like a brute-force
pattern. So:

* **VM ssh** is key-only (Ed25519) and can't be brute-forced, so there is no throttling. There is only a
  kernel-level flood ceiling of `NET_SSH_NEWCONN_PER_MIN=1200` new connections per minute, counted per
  source IP per VM.
* Guest sshd allows `MaxStartups 100:30:300` and `MaxSessions 64`.
* `fcvm ssh` multiplexes over one connection (ControlMaster, 10 min). Agents should do the same:
  `-o ControlMaster=auto -o ControlPersist=10m -o ControlPath=~/.ssh/cm-%C`.
* **API failed auth:** after `AUTH_FAIL_LIMIT` failures per `AUTH_FAIL_WINDOW`, *invalid* requests from
  that IP get `429` with `Retry-After`. Requests with the valid token are never blocked, so agents
  behind the same NAT keep working.
* **API authenticated budget:** `REQ_RATE_PER_SEC=20` with burst 200 per IP. Use `?wait=` long-polls
  instead of tight polling.
* **API connections:** `MAX_CONN_PER_IP=64`, `MAX_CONN_TOTAL=512`, plus a kernel flood ceiling
  (`NET_API_NEWCONN_PER_MIN`).

## Security notes
* **Firecracker jailer** (`USE_JAILER=1`, the default). Each VM runs in its own systemd unit
  `microvm@<id>.service`:
  * The jailer builds a chroot (`/var/lib/microvm/jail/firecracker/<id>/root`) with only the VM's disk,
    kernel and config, plus `/dev/kvm` and `/dev/net/tun`.
  * It pivots into a private mount namespace and drops to a per-VM uid/gid (`JAIL_UID_BASE+slot`).
    Firecracker's seccomp filters then apply.
  * The VM's tap is owned by that uid only, so a compromised VMM can't open another VM's network.
    It also can't read another VM's disk or any host files.
  * The daemon stays unprivileged. A polkit rule (`/etc/polkit-1/rules.d/50-microvm.rules`) lets user
    `microvm` start, stop and kill only `microvm@vm-<10 hex>.service`. All root-side helpers
    (`setup/jail-*.sh`) validate the VM id and treat the state dir as untrusted.
  * Not used: `--new-pid-ns` (doesn't fit a systemd service; per-VM uid plus no `/proc` in the jail
    covers it) and jailer cgroups (the units sit in systemd's cgroups).
  * Host shutdown stops each VM unit gracefully (Ctrl-Alt-Del, `STOP_GRACE_SECONDS`).
* All keys are elliptic curve:
  * per-VM client keys are Ed25519;
  * each guest's SSH host key is Ed25519 only, generated in the guest at first boot;
  * the TLS key is ECDSA P-384.
* Guest sshd accepts only Ed25519 keys and Curve25519 key exchange, preferring the post-quantum hybrids
  `mlkem768x25519` and `sntrup761x25519`. Ciphers are AEAD only.
* Private keys live in `/var/lib/microvm/vms/<id>/` (mode 0600, dir 0700). They can be re-fetched
  until the VM is deleted.
* The API token is compared in constant time. Failed attempts are delayed 250 ms.
