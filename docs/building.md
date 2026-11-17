# Building and testing

**Guest image** (no root needed; normally done by the installer):

```sh
STATE_DIR=$PWD/build SNARK_CONF=/dev/null scripts/build-image.sh debian-13
```

The installer uses `build/images/<image>` if present instead of building again.

**Rust binaries**: `client-rs/build-dist.sh` builds `snark` and `snark-tui` for all client platforms
into `client/dist/`, and `snark-top` for the build host into `bin/`. It needs rustup with the
`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin` and
`x86_64-apple-darwin` targets, [zig](https://ziglang.org/) and
[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild), and
[cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cargo install cargo-about --features cli`)
to generate `THIRD-PARTY-LICENSES`. Run the installer afterwards to publish the binaries. For development, `cargo build`, `cargo test` and `cargo clippy` work as usual
in `client-rs/`.

`service/site.html` is the page shell the documentation pages are rendered into: `__TITLE__`,
`__NAV__` and `__BODY__` are filled per request, and `docs/*.md` are read on every request, so a
`systemctl restart snarkd` publishes documentation edited under `/opt/snark/docs`.

**Testing**: `tests/firewall.sh` checks the firewall rules (isolation, LAN grants, revocation) with
real connections between network namespaces; it changes nothing on the host and runs without root if
bubblewrap is installed. `SNARK_TEST_LAN_IP` sets the host's LAN address in the test (private, outside
the VM subnet), e.g. `SNARK_TEST_LAN_IP=192.168.77.10 tests/firewall.sh`; with sudo, pass it after
`sudo`. `sudo /opt/snark/setup/selftest.sh` runs the end-to-end test against the
installed service, including a LAN grant to the default gateway. It only deletes VMs it created (and leftovers from interrupted runs, which it recognises
by names starting with `selftest`). `tests/env.sh` checks the per-VM variables without starting
anything: what `snark` writes into a disk image it has not mounted, what ssh needs before it will
trust a VM, and what `snarkd` accepts and keeps in a VM's `/etc/environment`. `tests/daemon/lifecycle.py`
checks the states `snarkd` records for a VM: what it takes as startable, and what it notices when
something else started or stopped a VM. It imports the daemon and starts no VM.

## Repository layout

| path | contents |
|---|---|
| `config/snark.conf` | configuration template with all settings |
| `service/snarkd.py`, `service/site.html` | API daemon, documentation site and its page shell |
| `scripts/` | image build and per-VM lifecycle scripts (run unprivileged) |
| `guest/` | files added to the guest image: init script, readiness unit, sshd configuration, variables to seed |
| `setup/install.sh`, `setup/selftest.sh` | installer and end-to-end test |
| `setup/net-up.sh`, `setup/net-down.sh` | bridge, tap devices and firewall rules (root) |
| `setup/egress-apply.sh`, `systemd/snark-egress.service` | applies per-VM LAN grants (root) |
| `setup/jail-*.sh`, `systemd/snark@.service`, `polkit/` | per-VM jailer units (root) |
| `setup/tls-*.sh`, `setup/cf-*.py` | Let's Encrypt via Cloudflare DNS-01 |
| `systemd/` | unit files |
| `client/` | client installer and the bash client served by snarkd |
| `docs/` | documentation, served on the site (`SNARK_SITE_PORT`) |
| `client-rs/` | Rust clients and the host monitor |
| `tests/` | unit tests and the firewall test in network namespaces |
