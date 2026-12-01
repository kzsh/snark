# Getting started

snark runs on one Linux host with KVM and hands out Debian microVMs over an HTTPS API. You install
the server once from a checkout; client computers then install the `snark` CLI from that server.

## Requirements

Host:

- Linux on x86_64 with KVM (`/dev/kvm`)
- systemd 248 or newer, polkit with JavaScript rules (0.106 or newer)
- iptables (the nftables backend works), iproute2
- Python 3 (tested with 3.12)
- e2fsprogs (`debugfs`, `e2fsck`), fdisk (`sfdisk`), openssh-client (`ssh-keygen`), curl, jq,
  openssl, acl (installed by the installer if missing). `setup/install.sh` checks for these before
  downloading anything and names the apt package of any that are missing
- Root access once, for installation
- Internet access during installation to download Firecracker, the guest kernel and the Debian image

Clients only need network access to the API and site ports and to the SSH port range.

## Install the server

```sh
curl -fsSL https://raw.githubusercontent.com/kzsh/snark/main/install.sh | sh
sudo cat /etc/snark/api-token
```

That clones the repository, asks where the checkout goes (default `/usr/local/src/snark`; answer `n`
or a path, or set `SNARK_SRC` to skip the question, which a non-interactive run needs), and runs
`setup/install.sh` from it with sudo. With a checkout you already have, run that script directly:
`sudo ./setup/install.sh`.

The installer:

1. creates the system user `snark` (member of `kvm`);
2. installs the code to `/opt/snark`, plus Firecracker and the jailer: from `bin/` in the checkout
   if present, otherwise downloaded from the Firecracker release (checksums are verified);
3. creates `/etc/snark/snark.conf` from `config/snark.conf` if it does not exist, setting
   `EXTERNAL_HOST` to the address of the default-route interface. On later runs it keeps the file and
   only appends settings that are new;
4. generates the API token (`openssl rand -hex 32`) and a self-signed TLS certificate if none exist;
5. builds the Debian image as the `snark` user (downloads about 3 GB), unless a prebuilt image is
   present in `build/images/`;
6. installs and starts `snark-net.service` and `snarkd.service`, the `snark@.service` template and
   the polkit rule; opens the API port, the site port and the SSH port range in ufw if ufw is active;
7. runs `setup/selftest.sh`, which creates VMs, connects to them, checks isolation and the jail, and
   deletes them again.

Re-running the installer is the upgrade path. It does not stop or delete existing VMs; the daemon
restarts and picks them up again. The network setup is re-applied, which briefly (about a second)
interrupts new connections to VMs.

The installer prints the API URL, the admin token location and, for a self-signed certificate, the
certificate clients need. Clients get the same from `https://EXTERNAL_HOST/`, which also serves these
pages; the routes are in [HTTP API](http-api.md). TLS options are in [TLS](tls.md), all settings in
[Configuration](configuration.md).

## Install a client

On each computer that should create VMs:

```sh
curl -fsSL https://vm.example.com/install.sh | sh   # snark and snark-tui into ~/.local/bin
snark login                                             # paste the admin token
```

With a self-signed certificate, copy `/etc/snark/tls/cert.pem` from the server first; the installer
downloads with `curl` too, so give the certificate to both:

```sh
curl --cacert cert.pem -fsSL https://vm.example.com/install.sh | CURL_CA_BUNDLE=$PWD/cert.pem sh
export SNARK_CACERT=$PWD/cert.pem    # for snark itself (or pass --cacert)
```

A server answering `snark for linux-x86_64 is not available on this server` has no `client/dist`:
those binaries are built, not cloned. Build them with the steps in
[Building and testing](building.md) and re-run `sudo ./setup/install.sh`, or install the bash client,
which the server serves with no build at all:

```sh
curl --cacert cert.pem -fsSL https://vm.example.com/snark.sh -o ~/.local/bin/snark
chmod +x ~/.local/bin/snark
```

`snark login` registers the computer as a client under its hostname and keeps only the client's own
token; see [Client computers and tokens](client-computers.md).

## First VM

```sh
snark create --name web        # waits until the VM is reachable over SSH
snark ssh web                  # interactive shell as user debian, passwordless sudo
snark scp -r ./project web:    # copy files in
snark rm web
```

Names and IDs can be shortened to any unambiguous prefix (`snark ssh w`). The full command set is in
[Clients](clients.md); the API behind it is in [HTTP API](http-api.md).
