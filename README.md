# snark

A small single-host service that runs Debian 13 virtual machines on [Firecracker](https://firecracker-microvm.github.io/)
and gives each one its own SSH credentials. Clients ask an authenticated HTTPS API for a VM; the
service boots it, generates an Ed25519 keypair, installs the public key in the guest, and returns
the private key, the host and port to connect to, and the guest's SSH host key. On the machine it
was developed on, a VM is reachable over SSH about 6 seconds after the request.

It is meant for one machine dedicated to the task, for example to hand out disposable Linux
machines to people, CI jobs or LLM agents on a LAN. It is not a cluster scheduler, a container
runtime or a general-purpose VM manager.

## Contents

- [How it works](#how-it-works)
- [Status and limitations](#status-and-limitations)
- [Requirements](#requirements)
- [Installation](#installation)
- [Configuration](#configuration)
- [TLS](#tls)
- [HTTP API](#http-api)
- [Clients](#clients)
- [Client computers and tokens](#client-computers-and-tokens)
- [Monitoring](#monitoring)
- [Guests](#guests)
- [LAN access](#lan-access)
- [Security model](#security-model)
- [Rate limiting](#rate-limiting)
- [Operations](#operations)
- [Building](#building)
- [Repository layout](#repository-layout)
- [Related projects](#related-projects)
- [License](#license)

## How it works

```
client ── HTTPS + bearer token ──▶ fcvmd  (Python, unprivileged user "microvm")
                                     │  runs scripts/vm-{create,start,stop,destroy}.sh
                                     │  systemctl start microvm@<id>   (allowed by a polkit rule)
                                     ▼
               systemd unit microvm@<id> ─▶ jailer (root) ─▶ firecracker (uid 900000+slot, chroot, seccomp)
                                     │  tap fctapN, owned by that uid, on bridge fcbr0, NAT to the internet
host:22000+N ── DNAT ──▶ 172.30.0.(10+N):22
```

- **fcvmd** (`service/fcvmd.py`) is the API daemon. It uses only the Python standard library and
  runs as an unprivileged user. Each VM is a job with a persisted state machine; clients either wait
  on the create request or poll/long-poll its status. The daemon does no VM work itself: it calls
  the shell scripts in `scripts/`.
- **Each VM** runs inside the Firecracker jailer, in its own systemd unit `microvm@<id>.service`.
  A polkit rule lets the daemon's user start and stop only those units. The jailer chroots
  Firecracker, puts it in a private mount namespace and drops it to a uid derived from the VM's slot.
- **Networking** is set up once at boot by root (`setup/net-up.sh`): a bridge, a fixed pool of tap
  devices (one per slot, each owned by that slot's uid), NAT for guest egress, and a DNAT rule per
  slot so that host port `22000+N` reaches the SSH server of the VM in slot `N`. Guests can reach
  the internet but not private networks, except for individual LAN addresses and ports granted per
  VM through the API ([LAN access](#lan-access)).
- **The guest image** is built without root from the official Debian genericcloud image
  (`scripts/build-image.sh`): the root partition is extracted and modified offline with `debugfs`.
  cloud-init is disabled; instead a small init script reads per-VM settings (IP, user, public key,
  hostname) from the kernel command line, generates the guest's SSH host key, and prints the host key
  and a ready marker on the serial console. The host reads the console to know when the VM is ready
  and which host key to put in the returned `known_hosts`.
- **Disks** are sparse copies of the base image, grown to the requested size; the guest grows its
  filesystem on first boot.

Default paths on the host:

| path | contents |
|---|---|
| `/opt/microvm` | code (scripts, daemon, Firecracker binaries, client binaries) |
| `/etc/microvm/microvm.conf` | configuration |
| `/etc/microvm/api-token` | API token (root:microvm 0640) |
| `/etc/microvm/tls/` | TLS certificate and key |
| `/var/lib/microvm/images/` | base images (kernel + root filesystem) |
| `/var/lib/microvm/vms/<id>/` | per-VM state, SSH keypair, logs |
| `/var/lib/microvm/jail/firecracker/<id>/root/` | per-VM chroot: disk, kernel, Firecracker config |

## Status and limitations

- Developed and tested on one machine: Ubuntu 24.04, x86_64, kernel 6.11, with Docker and ufw also
  installed. Other distributions and architectures have not been tried.
- `setup/install.sh` assumes a Debian/Ubuntu host (`apt-get` is used to install `acl` and, for
  Let's Encrypt, `certbot`).
- The guest kernel is downloaded from the Firecracker project's CI artifact bucket. Those artifacts
  are intended for Firecracker's own testing and may move or disappear; neither the kernel nor the
  Debian image download is currently checksum-verified.
- Client computers are isolated from each other's VMs, but there are no per-client quotas: one
  client can use all slots and the whole memory budget. There is no audit log beyond fcvmd's journal.
- Private keys of VMs stay on the host and can be fetched again until the VM is deleted.
- The API server is Python's `http.server` with TLS, authentication and rate limits. It has been
  used on a LAN; for exposure to the internet a reverse proxy in front of it is advisable.
- Outbound internet access from guests is not restricted yet. LAN access is per destination; IPv6
  is not supported for guests.
- Only Debian images are supported (`debian-13` by default, `debian-12` can be built).
- There is no snapshotting, live migration, GPU support or resizing of existing VMs.
- The end-to-end test (`setup/selftest.sh`) needs root and KVM. There is no CI yet.

## Requirements

Host:

- Linux on x86_64 with KVM (`/dev/kvm`)
- systemd 248 or newer, polkit with JavaScript rules (0.106 or newer)
- iptables (the nftables backend works), iproute2
- Python 3 (tested with 3.12)
- e2fsprogs (`debugfs`, `e2fsck`), util-linux (`sfdisk`), openssh-client (`ssh-keygen`), curl, jq,
  openssl, acl (installed by the installer if missing)
- Root access once, for installation
- Internet access during installation to download Firecracker, the guest kernel and the Debian image

Clients only need network access to the API port and to the SSH port range.

## Installation

```sh
git clone <this repository> snark
cd snark
sudo ./setup/install.sh
sudo cat /etc/microvm/api-token
```

The installer:

1. creates the system user `microvm` (member of `kvm`);
2. installs the code to `/opt/microvm`, plus Firecracker and the jailer: from `bin/` in the checkout
   if present, otherwise downloaded from the Firecracker release (checksums are verified);
3. creates `/etc/microvm/microvm.conf` from `config/microvm.conf` if it does not exist, setting
   `EXTERNAL_HOST` to the address of the default-route interface. On later runs it keeps the file and
   only appends settings that are new;
4. generates the API token (`openssl rand -hex 32`) and a self-signed TLS certificate if none exist;
5. builds the Debian image as the `microvm` user (downloads about 3 GB), unless a prebuilt image is
   present in `build/images/`;
6. installs and starts `microvm-net.service` and `fcvmd.service`, the `microvm@.service` template and
   the polkit rule; opens the API port and SSH port range in ufw if ufw is active;
7. runs `setup/selftest.sh`, which creates VMs, connects to them, checks isolation and the jail, and
   deletes them again.

Re-running the installer is the upgrade path. It does not stop or delete existing VMs; the daemon
restarts and picks them up again. The network setup is re-applied, which briefly (about a second)
interrupts new connections to VMs.

## Configuration

Everything is in `/etc/microvm/microvm.conf` (shell syntax, read by the scripts and the daemon).
The file in `config/` documents every setting. The ones most likely to need changing:

| setting | default | meaning |
|---|---|---|
| `EXTERNAL_HOST` | detected at install | host name or IP returned to clients in credentials |
| `API_PORT` | `8443` | HTTPS port of the API |
| `SSH_PORT_BASE` | `22000` | VM in slot N is reachable on host port `SSH_PORT_BASE + N` |
| `SLOT_COUNT` | `64` | maximum number of VMs (one tap device and one port each) |
| `SUBNET_PREFIX` | `172.30.0` | /24 used for guests on the bridge |
| `GUEST_DNS` | `1.1.1.1,9.9.9.9` | resolvers configured in guests |
| `BLOCK_PRIVATE_NETS` | `1` | guests cannot reach the host, RFC 1918 ranges or link-local, except through LAN grants |
| `EGRESS_GRANT_NETS` | `lan` | networks LAN grants may point into; `lan` = the host's local subnets, or CIDRs |
| `EGRESS_MAX_GRANTS_PER_VM` | `32` | LAN grants per VM |
| `DEFAULT_VCPUS` / `DEFAULT_MEM_MIB` / `DEFAULT_DISK_GIB` | `2` / `2048` / `10` | VM size when not requested |
| `MAX_VCPUS` / `MAX_MEM_MIB` / `MAX_DISK_GIB` | `8` / `16384` / `100` | per-VM limits |
| `MAX_TOTAL_MEM_MIB` | `30720` | sum of memory across all VMs (`0` = unlimited) |
| `DEFAULT_TTL_SECONDS` / `MAX_TTL_SECONDS` | `0` / `0` | automatic deletion (`0` = never / no cap) |
| `USE_JAILER` | `1` | run Firecracker in the jailer (change only while no VMs exist) |
| `AUTOSTART` | `1` | restart VMs that should be running when fcvmd starts |
| `TLS_MODE` | `selfsigned` | `selfsigned` or `letsencrypt`, see [TLS](#tls) |

After editing, restart the daemon (`sudo systemctl restart fcvmd`) or, for network settings,
re-run the installer.

To rotate the admin token (client tokens are not affected):

```sh
openssl rand -hex 32 | sudo tee /etc/microvm/api-token >/dev/null && sudo systemctl restart fcvmd
```

## TLS

The API only listens on HTTPS (TLS 1.2 minimum; in practice TLS 1.3 with X25519). Certificates are
ECDSA P-384.

**Self-signed** (`TLS_MODE=selfsigned`, the default): the installer creates a certificate for the
host's names and addresses. Clients need `/etc/microvm/tls/cert.pem` (`curl --cacert`,
`snark --cacert`, or add it to their trust store).

**Let's Encrypt** (`TLS_MODE=letsencrypt`): requires a domain whose DNS is hosted on Cloudflare.
Validation uses the DNS-01 challenge, so the host does not need to be reachable from the internet,
and the name may point at a private address.

1. Create a Cloudflare API token with the permission *Zone → DNS → Edit* for the zone. If you
   restrict the token by client IP, include the host's public IPv4 address (the host may not have
   IPv6). `setup/cf-check.py <zone>` checks a token.
2. Store it:
   ```sh
   sudo install -m 600 /dev/null /etc/microvm/cloudflare.ini
   sudoedit /etc/microvm/cloudflare.ini    # dns_cloudflare_api_token = <token>
   ```
3. Set in `/etc/microvm/microvm.conf`:
   ```sh
   TLS_MODE=letsencrypt
   ACME_DOMAIN=vm.example.com
   ACME_EMAIL=admin@example.com
   EXTERNAL_HOST=vm.example.com
   DNS_RECORD_IP=192.0.2.10    # optional: create/update this A record (not proxied)
   ```
4. Re-run `sudo ./setup/install.sh`.

certbot's timer renews the certificate; a deploy hook copies it to `/etc/microvm/tls/` and reloads
fcvmd without restarting it. Note that the record and the certificate name are public (DNS and
Certificate Transparency logs).

## HTTP API

All `/v1` routes require `Authorization: Bearer <token>`, either the admin token or a client token
(see [Client computers and tokens](#client-computers-and-tokens)). With a client token, the VM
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
{"name": "ci-42", "image": "debian-13", "vcpus": 2, "mem_mib": 2048, "disk_gib": 10, "ttl_seconds": 3600}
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

## Clients

The `client-rs/` directory is a Cargo workspace:

| crate | binary | description |
|---|---|---|
| `fcvm-core` | library | configuration lookup, HTTPS client (rustls with built-in Mozilla roots), API types, local credential cache, `ssh_config` generation |
| `fcvm-cli` | `snark` | command-line client |
| `fcvm-tui` | `fcvm-tui` | terminal UI that lists VMs and their states, refreshing every 2 s (every 1 s while a VM is changing state) |
| `fcvm-top` | `fcvm-top` | host monitor, runs on the server; see [Monitoring](#monitoring) |

The server publishes prebuilt `snark` and `fcvm-tui` binaries (static Linux x86_64 and aarch64,
macOS arm64 and x86_64) without authentication, together with an installer:

```sh
curl -fsSL https://vm.example.com:8443/install.sh | sh   # installs to ~/.local/bin, verifies checksums
snark login                                             # paste a token; see below
```

Binaries downloaded from a server have that server's URL written into them (macOS arm64 binaries
are code-signed and left unmodified; the installer writes the URL to `~/.config/fcvm/url` instead),
so no further configuration is needed. The URL can be overridden with `--url` or `FCVM_URL`; for a self-signed
server use `--cacert` / `FCVM_CACERT`.

`snark` commands:

```sh
snark create [--name N] [--vcpus N] [--mem MiB] [--disk GiB] [--ttl SECONDS] [--no-wait]
snark ls
snark status <vm> [--wait SECONDS]
snark creds [<vm>]                  # save credentials (all running VMs if none given)
snark ssh <vm> [ssh options] [-- command]
snark scp <scp arguments>           # VM ids/names as hosts: snark scp -r src web:
snark rsync <rsync arguments>       # snark rsync -av --delete src/ web:src/
snark agent [start [--lifetime 8h] | status | load | env | stop]
snark agent install [--lifetime 8h] | uninstall     # run the agent as a systemd user service
snark ssh-config [<vm>]
snark console <vm>
snark start|stop <vm>
snark allow <vm> IP:PORT[-PORT][/udp]... [--ttl 2h] [--note TEXT]  # prompts for targets if none given
snark revoke <vm> <grant-id|IP:PORT[/udp]>... | --all
snark grants <vm>
snark rm <vm>...
snark login [--name N] [--replace] [--adopt] [--admin]
snark whoami
snark clients [ls | add <name> [--replace] | rm <name> [--delete-vms]]  # admin token
snark transfer <vm> <client|admin>                                      # admin token
snark images | config
```

`<vm>` is an ID or a unique name. Every command accepts `--json`.

**SSH, scp and rsync.** snark keeps its SSH state apart from `~/.ssh`, in
`~/.local/share/fcvm/ssh/` (0700): each VM's key pair and host key in `<vm-id>/`, a generated
`config` with a `Host` entry per VM (its id, and its name if unique and without dots), and the
socket of snark's own ssh-agent, which holds only VM keys. `snark ssh`, `snark scp` and `snark rsync`
fetch missing credentials, start that agent if needed, and run the real `ssh`, `scp` or `rsync`
with `-F ~/.local/share/fcvm/ssh/config` (rsync: `-e "ssh -F …"`). All other arguments are passed
through unchanged; in `scp`/`rsync` arguments, `VM:path` and `user@VM:path` refer to VMs by name or
id. Because of `-F`, neither `~/.ssh/config`, `~/.ssh/known_hosts`, the system ssh config nor your own
agent or keys are involved, and host keys are checked strictly against the ones the server reported.
SSH connections are multiplexed per VM (`ControlMaster`, kept for 10 minutes).

```sh
snark ssh web                             # interactive shell
snark ssh web -L 8080:localhost:80        # ssh options before the command
snark scp -r ./project web:               # copy a working copy, no repository access needed
snark rsync -a --exclude target/ ./project/ web:project/
snark rsync -a web:project/out/ ./out/    # and back
```

rsync must be installed in the VM (`snark ssh web sudo apt-get install -y rsync`); scp needs nothing
extra. For other tools, `eval "$(snark agent env)"` points `SSH_AUTH_SOCK` at snark's agent in the
current shell, and `Include "~/.local/share/fcvm/ssh/config"` in `~/.ssh/config` makes plain
`ssh <vm>` work. Credentials cached by older versions in `~/.local/share/fcvm/vms/` are moved
automatically.

By default `snark` starts the agent on first use and it runs until `snark agent stop` or logout of the
machine. On Linux, `snark agent install` runs it instead as the systemd user service
`fcvm-agent.service` (`~/.config/systemd/user/`), started with your session and restarted if it
dies; it loads all saved VM keys when it starts. `snark agent start`/`stop` then start and stop that
service, and `snark agent uninstall` removes it. The unit refers to the `snark` binary by its current
path, so run `snark agent install` again if the binary moves. macOS has no systemd; there the agent
is started on demand.

`fcvm-tui` keys: arrows or `j`/`k` select, `c` create, `s` start/stop, `d` delete, `a` LAN access
(list, add and revoke grants), `l` console,
`Enter` SSH into the selected VM (the TUI resumes afterwards), `r` refresh, `?` help, `q` quit.

`client/snark.sh` is an older bash client (needs curl and jq), served at `/snark.sh` for platforms
without a prebuilt binary.

Other public download endpoints: `GET /dl` (platforms and checksums),
`GET /dl/<platform>/<snark|fcvm-tui>[.sha256]`, and `GET /snark` (the Linux x86_64 CLI).

## Client computers and tokens

Several computers can share one server without seeing or changing each other's VMs. Each client
computer has its own token; the token in `/etc/microvm/api-token` is the **admin** token.

- A **client token** (`fcvmc_…`) sees only the VMs created with it: listing, status, credentials,
  console, start/stop, delete and LAN grants. Other clients' VMs answer `404`.
- The **admin token** sees every VM, with its owner, and manages clients and ownership. VMs created
  with the admin token are owned by the admin.

Registering a computer: run `snark login` on it and paste the admin token. The client registers
itself under its hostname (or `--name`), stores only its own token in `~/.config/fcvm/token`, and
discards the admin token. If VMs owned by the admin exist, it offers to take them over (`--adopt`
does so without asking). Logging in again under a name that exists requires `--replace`, which
issues a new token and invalidates the old one; the VMs stay with the client.

Without handing the admin token to the computer: run `snark clients add <name>` where the admin token
is available, and on the new computer `snark login` with the printed token.

```sh
snark clients                     # id, name, VM count, last use, last IP
snark clients add ci-runner       # prints the new client's token once
snark clients rm old-laptop       # refused while it owns VMs; --delete-vms deletes them
snark transfer web laptop         # or: snark transfer web admin
snark whoami
```

On a computer logged in as a client, these commands ask for the admin token (or read
`FCVM_ADMIN_TOKEN`). `snark login --admin` stores the admin token itself, for an administrator's
machine.

fcvmd keeps clients in `/var/lib/microvm/clients.json` (0600) with only a SHA-256 hash of each
token. `fcvm-top` on the server shows each VM's owner. The bash client `client/snark.sh` works with
either kind of token but cannot register clients.

## Monitoring

`sudo fcvm-top` shows the state of the host in a terminal UI. It reads `/proc`, `/sys`, systemd,
the journal and the state directory directly, so it also works while fcvmd is not running.

- host: CPU (total, per core, history), memory and the memory committed to VMs, swap, load, disk
  usage of the state directory, network throughput of the uplink and the bridge
- services: state of `fcvmd`, `microvm-net` and `certbot.timer`, API response time, certificate
  expiry, slots and memory budget in use, failed authentications and `429` responses in the last hour
- per VM: state, slot, port, Firecracker PID and uid, CPU, resident memory, allocated and used disk,
  network rates from its tap device, established SSH connections (when the kernel exposes the
  conntrack table), LAN grants, uptime, TTL; Firecracker processes without a VM record are listed as `orphan`
- the selected VM's details or live serial console (`Tab`), and the fcvmd and VM unit journal (`a`
  shows HTTP access lines)
- `s` stop/start, `R` restart, `d` delete (via the API, using the server's token)

## Guests

- Debian 13 (trixie) genericcloud image with cloud-init disabled; Firecracker CI kernel 6.1
- user `debian` with passwordless sudo; no password login, no root login over SSH
- a single Ed25519 SSH host key, generated in the guest at first boot
- static IP on the bridge, DNS from `GUEST_DNS`, outbound internet through NAT
- no access to the host, other guests, or private and link-local ranges (with `BLOCK_PRIVATE_NETS=1`),
  except LAN destinations granted to the VM
- the root filesystem grows to the requested disk size on first boot

Images can be rebuilt or added while VMs are running; existing VMs keep their own disks:

```sh
sudo -u microvm env TMPDIR=/var/lib/microvm/tmp /opt/microvm/scripts/build-image.sh debian-13
sudo -u microvm env TMPDIR=/var/lib/microvm/tmp /opt/microvm/scripts/build-image.sh debian-12
```

## LAN access

By default a guest can reach the internet but nothing on the host's local network. Access to
individual LAN machines is granted per VM, per destination IP, protocol (TCP or UDP) and port or
port range, and can be revoked at any time:

```sh
snark allow web 192.168.1.20:445 --ttl 2h --note "file share"
snark allow web 192.168.1.30:8000-8100 192.168.1.30:5353/udp
snark grants web
snark revoke web 192.168.1.20:445       # or a grant id, or --all
```

`snark allow <vm>` without targets lists the current grants and prompts for new ones; in `fcvm-tui`,
`a` opens the same view for the selected VM.

- Destinations must lie in `EGRESS_GRANT_NETS`, by default the subnets of the host's default-route
  interfaces. The host's own addresses and the network and broadcast addresses are refused.
- Grants take effect immediately and are checked on every packet the guest sends, so revoking one
  (or its TTL expiring) also cuts connections that are already open.
- Grants are kept while the VM is stopped and removed when it is deleted. They survive restarts of
  fcvmd and of the host.
- Guest traffic is NATed: LAN machines see connections from the host's address. A service that
  trusts clients by IP will trust the VM like the host itself.
- Broadcast and multicast (mDNS, SSDP, NetBIOS discovery) do not reach guests; address peers by IP
  or by names resolvable through `GUEST_DNS`.

fcvmd, which is unprivileged, writes all grants to `/var/lib/microvm/egress/rules` and starts
`microvm-egress.service` (allowed by the polkit rule). That unit runs `setup/egress-apply.sh` as
root, which validates the file and atomically replaces the `FCVM-EGRESS` firewall chain; an invalid
file revokes all grants.

## Security model

The threat model is: the holder of the admin token is trusted with everything; a client token holder
is trusted with that client's VMs only; users of a VM have root inside that VM and are not trusted
beyond it.

- **Host processes.** fcvmd and the scripts run as the unprivileged user `microvm`. The only root
  components are the network setup at boot, the per-VM jailer units and their helper scripts
  (`setup/jail-*.sh`), which validate the VM ID and treat everything under the state directory as
  untrusted input. The polkit rule allows the `microvm` user to start, stop and kill only units named
  `microvm@vm-<10 hex digits>.service`, and to start `microvm-egress.service`.
- **VM isolation.** Each Firecracker process runs with its own uid and gid, in a chroot containing
  only that VM's disk, kernel and configuration plus `/dev/kvm` and `/dev/net/tun`, in a private mount
  namespace, with Firecracker's seccomp filters. Its tap device can only be opened by its uid. The
  daemon grants the jailed uid access to the VM's files with ACLs. The jailer's PID namespace and
  cgroup features are not used; the units live in systemd's cgroups.
- **Network.** Guests can reach the internet but not the host, other guests (bridge ports are
  isolated) or private ranges, except LAN destinations explicitly granted to that VM (checked per
  packet, revocable). The root helper that applies grants treats the grants file as untrusted.
  Only TCP port 22 of each guest is reachable from outside, through the host's DNAT port for that
  slot. Note that this port is reachable by anyone on the network; SSH keys, not the API, protect it.
- **Keys.** All keys are elliptic-curve: per-VM client keys and guest host keys are Ed25519, the TLS
  key is ECDSA P-384. Guest sshd accepts only Ed25519 public keys, uses Curve25519 key exchange
  (preferring the `mlkem768x25519` and `sntrup761x25519` hybrids) and AEAD ciphers.
- **Secrets on the host.** The admin token is in `/etc/microvm/api-token` (root:microvm 0640);
  client tokens are stored only as SHA-256 hashes in `/var/lib/microvm/clients.json` (0600). VM
  private keys are in `/var/lib/microvm/vms/<id>/` (directory 0700, key 0600) until the VM is deleted.
  The Cloudflare token, if used, is root-only.
- **API.** The admin token is compared in constant time, client tokens are looked up by their
  SHA-256 hash; failed attempts are delayed and rate-limited per client IP. Client tokens carry no
  admin rights and cannot see that other clients' VMs exist.

## Rate limiting

The limits are designed around clients that open many short connections, such as agents that run
each command through a separate `ssh host command`.

- **SSH to VMs** is key-only, so there is no login throttling. A kernel-level ceiling drops new
  connections above `NET_SSH_NEWCONN_PER_MIN` (default 1200 per minute, per source IP and VM). Guest
  sshd allows `MaxStartups 100:30:300` and `MaxSessions 64`. Reusing connections
  (`-o ControlMaster=auto -o ControlPersist=10m -o ControlPath=~/.ssh/cm-%C`, as `snark ssh`,
  `snark scp` and `snark rsync` do)
  avoids most new connections altogether.
- **API, failed authentication**: after `AUTH_FAIL_LIMIT` (10) failures within `AUTH_FAIL_WINDOW`
  (300 s), further requests with an invalid token from that IP get `429`. Requests with a valid
  token are not affected, so clients sharing an IP keep working.
- **API, authenticated requests**: a per-IP budget of `REQ_RATE_PER_SEC` (20) with bursts of
  `REQ_BURST` (200). Long-polling with `?wait=` counts as one request.
- **API connections**: at most `MAX_CONN_PER_IP` (64) and `MAX_CONN_TOTAL` (512) concurrent
  connections, plus a kernel-level ceiling on new connections (`NET_API_NEWCONN_PER_MIN`).

## Operations

- **Logs**: `journalctl -u fcvmd`, `journalctl -u 'microvm@*'`; per VM in
  `/var/lib/microvm/vms/<id>/provision.log` and `console.log`.
- **Running VMs**: `systemctl list-units 'microvm@*'`, `sudo fcvm-top`, or `snark ls`.
- **Restarts**: restarting fcvmd does not affect running VMs. Stopping a `microvm@<id>` unit shuts
  the guest down (Ctrl-Alt-Del, then a kill after `STOP_GRACE_SECONDS`); this also happens on host
  shutdown.
- **Reaching VMs from elsewhere**: clients connect to `EXTERNAL_HOST` on the API port and on ports
  `SSH_PORT_BASE` to `SSH_PORT_BASE + SLOT_COUNT - 1`. For access from outside a NAT, forward those
  ports and set `EXTERNAL_HOST` to the public name.
- **Docker and ufw**: the firewall rules are inserted at the top of the `FORWARD` and `INPUT` chains
  and coexist with both.
- **Uninstall**:
  ```sh
  sudo systemctl stop 'microvm@*'
  sudo systemctl disable --now fcvmd microvm-net
  sudo /opt/microvm/setup/net-down.sh
  sudo rm -f /etc/systemd/system/{fcvmd,microvm-net,microvm-egress,microvm@}.service \
             /etc/polkit-1/rules.d/50-microvm.rules /usr/local/bin/fcvm-top
  sudo systemctl daemon-reload
  sudo certbot delete --cert-name microvm           # if Let's Encrypt was used
  sudo rm -rf /opt/microvm /etc/microvm /var/lib/microvm
  sudo userdel microvm
  # if ufw is active, remove the "fcvmd API" and "microVM ssh" rules (sudo ufw status numbered)
  ```

## Building

**Guest image** (no root needed; normally done by the installer):

```sh
STATE_DIR=$PWD/build MICROVM_CONF=/dev/null scripts/build-image.sh debian-13
```

The installer uses `build/images/<image>` if present instead of building again.

**Rust binaries**: `client-rs/build-dist.sh` builds `snark` and `fcvm-tui` for all client platforms
into `client/dist/`, and `fcvm-top` for the build host into `bin/`. It needs rustup with the
`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin` and
`x86_64-apple-darwin` targets, [zig](https://ziglang.org/) and
[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild), and
[cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cargo install cargo-about --features cli`)
to generate `THIRD-PARTY-LICENSES`. Run the installer afterwards to publish the binaries. For development, `cargo build`, `cargo test` and `cargo clippy` work as usual
in `client-rs/`.

**Testing**: `tests/firewall.sh` checks the firewall rules (isolation, LAN grants, revocation) with
real connections between network namespaces; it changes nothing on the host and runs without root if
bubblewrap is installed. `SNARK_TEST_LAN_IP` sets the host's LAN address in the test (private, outside
the VM subnet), e.g. `SNARK_TEST_LAN_IP=192.168.77.10 tests/firewall.sh`; with sudo, pass it after
`sudo`. `sudo /opt/microvm/setup/selftest.sh` runs the end-to-end test against the
installed service, including a LAN grant to the default gateway. It only deletes VMs it created (and leftovers from interrupted runs, which it recognises
by names starting with `selftest`).

## Repository layout

| path | contents |
|---|---|
| `config/microvm.conf` | configuration template with all settings |
| `service/fcvmd.py` | API daemon |
| `scripts/` | image build and per-VM lifecycle scripts (run unprivileged) |
| `guest/` | files added to the guest image: init script, readiness unit, sshd configuration |
| `setup/install.sh`, `setup/selftest.sh` | installer and end-to-end test |
| `setup/net-up.sh`, `setup/net-down.sh` | bridge, tap devices and firewall rules (root) |
| `setup/egress-apply.sh`, `systemd/microvm-egress.service` | applies per-VM LAN grants (root) |
| `setup/jail-*.sh`, `systemd/microvm@.service`, `polkit/` | per-VM jailer units (root) |
| `setup/tls-*.sh`, `setup/cf-*.py` | Let's Encrypt via Cloudflare DNS-01 |
| `systemd/` | unit files |
| `client/` | client installer and the bash client served by fcvmd |
| `client-rs/` | Rust clients and the host monitor |
| `tests/` | firewall test in network namespaces |

## Related projects

These cover overlapping ground and may fit some needs better:

- [ejc3/fcvm](https://github.com/ejc3/fcvm) runs Podman containers inside Firecracker or Cloud
  Hypervisor VMs, with snapshot-based fast starts, VM cloning and an HTTP API. It works with
  container images rather than full Debian systems reached over SSH.
- [NVIDIA OpenShell](https://github.com/NVIDIA/OpenShell) is a policy-enforcing sandbox runtime for
  AI agents, with its own gateway and CLI.
- [firecracker-containerd](https://github.com/firecracker-microvm/firecracker-containerd) and
  [Kata Containers](https://katacontainers.io/) run containers in microVMs through container
  runtimes.
- [E2B](https://github.com/e2b-dev/infra) is an open-source sandbox platform built on Firecracker,
  designed for multi-node deployments.
- [Fly.io Machines](https://fly.io/docs/machines/) is a hosted service whose API design (asynchronous
  create with a wait endpoint, a per-host daemon with a persisted state machine) influenced this one.

## License

Apache License 2.0, see [LICENSE](LICENSE) and [NOTICE](NOTICE).

The repository contains only this project's own code. Things it downloads or builds at install time
keep their own licenses: Firecracker (Apache-2.0), the Debian image (various free licenses) and the
guest kernel (GPL-2.0). These are used on the host and not redistributed by this project; if you
publish built images, their licenses apply to you.

The prebuilt client binaries statically link Rust crates, the Rust standard library and, on Linux,
musl libc, all under permissive licenses (Apache-2.0, MIT, ISC, BSD-3-Clause, Zlib, Unicode-3.0,
CDLA-Permissive-2.0). `client-rs/build-dist.sh` generates `THIRD-PARTY-LICENSES` with
[cargo-about](https://github.com/EmbarkStudios/cargo-about); fcvmd serves it with `LICENSE` and
`NOTICE` under `/dl/`, and the client installer saves all three to `~/.local/share/fcvm/licenses/`.
