# Status and limitations

- Developed and tested on one machine: Ubuntu 24.04, x86_64, kernel 6.11, with Docker and ufw also
  installed. Other distributions and architectures have not been tried.
- `setup/install.sh` assumes a Debian/Ubuntu host (`apt-get` is used to install `acl` and, for
  Let's Encrypt, `certbot`).
- The guest kernel is downloaded from the Firecracker project's CI artifact bucket. Those artifacts
  are intended for Firecracker's own testing and may move or disappear; neither the kernel nor the
  Debian image download is currently checksum-verified.
- Client computers are isolated from each other's VMs, but there are no per-client quotas: one
  client can use all slots and the whole memory budget. There is no audit log beyond snarkd's journal.
- Private keys of VMs stay on the host and can be fetched again until the VM is deleted.
- The API server is Python's `http.server` with TLS, authentication and rate limits. It has been
  used on a LAN; for exposure to the internet a reverse proxy in front of it is advisable.
- Outbound internet access from guests is not restricted yet. LAN access is per destination; IPv6
  is not supported for guests.
- Only Debian images are supported (`debian-13` by default, `debian-12` can be built).
- There is no snapshotting, live migration, GPU support or resizing of existing VMs.
- The end-to-end test (`setup/selftest.sh`) needs root and KVM. There is no CI yet.
