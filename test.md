# Pending test: `snark generalize`

Status: written, never compiled or run. The machine it was written on had no `cargo` or `shellcheck`.

Code under test:

- `client-rs/snark-cli/src/main.rs`: `Cmd::Generalize` (definition and handler)
- `client-rs/snark-cli/src/generalize/snark.sh`: snark state, login user
- `client-rs/snark-cli/src/generalize/general.sh`: identity, apt, logs, tmp, history, zero-fill

## Static checks

```sh
cd client-rs
cargo fmt --check
cargo clippy --all --benches --tests --examples --all-features
shellcheck snark-cli/src/generalize/*.sh
cargo build -p snark-cli
```

## Build a template

```sh
snark create --name tmpl --disk 4      # small disk: it becomes the image's minimum size
snark ssh tmpl sudo apt-get update
snark ssh tmpl sudo apt-get install -y git
snark ssh tmpl 'echo marker > ~/marker'
snark ssh tmpl cat /etc/machine-id; snark --json creds tmpl | grep -A2 host_keys   # record for comparison
snark generalize tmpl
```

Expect `<id> stopped` and the reminder line. `snark ls` should show the VM stopped, and the local
cache for it should be gone (`~/.local/share/snark/ssh`).

## Import as an image

On the server, with `USE_JAILER=1` (the default in `config/snark.conf`) the disk is at
`/var/lib/snark/jail/firecracker/<id>/root/rootfs.ext4`. With `USE_JAILER=0` it is at
`/var/lib/snark/vms/<id>/rootfs.ext4`.

```sh
img=/var/lib/snark/images/debian-13-git
sudo -u snark mkdir "$img"
sudo -u snark cp --sparse=always /var/lib/snark/jail/firecracker/<id>/root/rootfs.ext4 "$img/"
sudo -u snark ln /var/lib/snark/images/debian-13/vmlinux "$img/"
du -h --apparent-size "$img/rootfs.ext4"; du -h "$img/rootfs.ext4"   # used should be far below apparent
```

`snark images` should list `debian-13-git`.

## Verify a clone

```sh
snark create --name clone --image debian-13-git
snark ssh clone git --version
```

| Check | Command | Expect |
| --- | --- | --- |
| SSH works | `snark ssh clone true` | exit 0 |
| new host key | `snark --json creds clone \| grep -A2 host_keys` | differs from template |
| new machine-id | `snark ssh clone cat /etc/machine-id` | non-empty, differs from template |
| fresh home | `snark ssh clone ls ~/marker` | absent |
| env seed gone | `snark ssh clone cat /etc/environment` | empty, unless the clone used `--env-add` |
| sudo | `snark ssh clone sudo true` | exit 0 (`snark-init` rewrites `90-snark`) |
| apt | `snark ssh clone sudo apt-get install -y curl` | fails until `apt-get update` (lists removed) |
| logs | `snark ssh clone sudo journalctl --list-boots` | one boot only |
| disk growth | `snark ssh clone df -h /` | the requested size |

Repeat with `snark generalize tmpl --keep-user` on a fresh template: `~/marker` survives,
`~/.ssh/authorized_keys` holds only the clone's key.

## Failure paths

- Make `sudo` fail (e.g. generalize a VM whose sudoers entry was removed): the command should error
  with "VM left running" and not stop the VM.
- Run `snark generalize` against a stopped VM: `cached_or_fetch` waits up to 300 s for it to run.
  Decide whether that is the wanted behavior.

## Open items

- Docker group: a recreated user gets only `sudo`. Clones of a Docker template need `sudo docker`
  until `snark-init` adds the user to `docker` when that group exists.
- Kernel support for Docker and Kubernetes in the Firecracker CI kernel is unverified.
- `userdel -rf` runs inside the user's own ssh session. Confirm it removes the home and the session
  still exits cleanly; if not, defer it with `systemd-run --on-active`.
