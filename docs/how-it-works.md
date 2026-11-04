# How it works

```
client ── HTTPS + bearer token ──▶ snarkd  (Python, unprivileged user "snark")
                                     │  runs scripts/vm-{create,start,stop,destroy}.sh
                                     │  systemctl start snark@<id>   (allowed by a polkit rule)
                                     ▼
               systemd unit snark@<id> ─▶ jailer (root) ─▶ firecracker (uid 900000+slot, chroot, seccomp)
                                     │  tap fctapN, owned by that uid, on bridge fcbr0, NAT to the internet
host:22000+N ── DNAT ──▶ 172.30.0.(10+N):22
```

- **snarkd** (`service/snarkd.py`) is the API daemon. It uses only the Python standard library and
  runs as an unprivileged user. Each VM is a job with a persisted state machine; clients either wait
  on the create request or poll/long-poll its status. The daemon does no VM work itself: it calls
  the shell scripts in `scripts/`.
- **Each VM** runs inside the Firecracker jailer, in its own systemd unit `snark@<id>.service`.
  A polkit rule lets the daemon's user start and stop only those units. The jailer chroots
  Firecracker, puts it in a private mount namespace and drops it to a uid derived from the VM's slot.
- **Networking** is set up once at boot by root (`setup/net-up.sh`): a bridge, a fixed pool of tap
  devices (one per slot, each owned by that slot's uid), NAT for guest egress, and a DNAT rule per
  slot so that host port `22000+N` reaches the SSH server of the VM in slot `N`. Guests can reach
  the internet but not private networks, except for individual LAN addresses and ports granted per
  VM through the API ([LAN access](lan-access.md)).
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
| `/opt/snark` | code (scripts, daemon, Firecracker binaries, client binaries) |
| `/etc/snark/snark.conf` | configuration |
| `/etc/snark/api-token` | API token (root:snark 0640) |
| `/etc/snark/tls/` | TLS certificate and key |
| `/var/lib/snark/images/` | base images (kernel + root filesystem) |
| `/var/lib/snark/vms/<id>/` | per-VM state, SSH keypair, logs |
| `/var/lib/snark/jail/firecracker/<id>/root/` | per-VM chroot: disk, kernel, Firecracker config |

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
sudo -u snark env TMPDIR=/var/lib/snark/tmp /opt/snark/scripts/build-image.sh debian-13
sudo -u snark env TMPDIR=/var/lib/snark/tmp /opt/snark/scripts/build-image.sh debian-12
```
