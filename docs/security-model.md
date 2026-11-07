# Security model

The threat model is: the holder of the admin token is trusted with everything; a client token holder
is trusted with that client's VMs only; users of a VM have root inside that VM and are not trusted
beyond it.

- **Host processes.** snarkd and the scripts run as the unprivileged user `snark`. The only root
  components are the network setup at boot, the per-VM jailer units and their helper scripts
  (`setup/jail-*.sh`), which validate the VM ID and treat everything under the state directory as
  untrusted input. The polkit rule allows the `snark` user to start, stop and kill only units named
  `snark@vm-<10 hex digits>.service`, and to start `snark-egress.service`.
- **VM isolation.** Each Firecracker process runs with its own uid and gid, in a chroot containing
  only that VM's disk, kernel and configuration plus `/dev/kvm` and `/dev/net/tun`, in a private mount
  namespace, with Firecracker's seccomp filters. Its tap device can only be opened by its uid. The
  daemon grants the jailed uid access to the VM's files with ACLs. The jailer's PID namespace and
  cgroup features are not used; the units live in systemd's cgroups.
- **Host escape.** Root inside a VM can reach the host through the host kernel's IPv4 checksum
  path. Guest-supplied checksum metadata can rewrite an IPv4 header while the host processes the
  frame from that guest, disclosing and writing host physical memory
  ([PwnEscape](https://pwn.ai/blog/pwnescape), CVE-2026-99999). Kernel commit 6785011f8b16
  (`ipv4: validate checksum_start before completing checksum`) fixes it; no Firecracker setting
  closes it. With that primitive, guest root maps host RAM through `/dev/mem` and writes
  the serial port through `/dev/port` to pick the registers the vCPU thread restores when it
  returns from `KVM_RUN`, then calls Firecracker's own code with them. The jailer's uid, gid and
  chroot cap that at one unprivileged VMM process. The seccomp filters confine it to the
  calls Firecracker itself makes, and a call outside that set kills the VMM instead.
- **Network.** Guests can reach the internet but not the host, other guests (bridge ports are
  isolated) or private ranges, except LAN destinations explicitly granted to that VM (checked per
  packet, revocable). The root helper that applies grants treats the grants file as untrusted.
  Only TCP port 22 of each guest is reachable from outside, through the host's DNAT port for that
  slot. Note that this port is reachable by anyone on the network; SSH keys, not the API, protect it.
- **Keys.** All keys are elliptic-curve: per-VM client keys and guest host keys are Ed25519, the TLS
  key is ECDSA P-384. Guest sshd accepts only Ed25519 public keys, uses Curve25519 key exchange
  (preferring the `mlkem768x25519` and `sntrup761x25519` hybrids) and AEAD ciphers.
- **Secrets on the host.** The admin token is in `/etc/snark/api-token` (root:snark 0640);
  client tokens are stored only as SHA-256 hashes in `/var/lib/snark/clients.json` (0600). VM
  private keys are in `/var/lib/snark/vms/<id>/` (directory 0700, key 0600) until the VM is deleted.
  The Cloudflare token, if used, is root-only.
- **API.** The admin token is compared in constant time, client tokens are looked up by their
  SHA-256 hash; failed attempts are delayed and rate-limited per client IP. Client tokens carry no
  admin rights and cannot see that other clients' VMs exist.
