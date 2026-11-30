# Clients

The `client-rs/` directory is a Cargo workspace:

| crate | binary | description |
|---|---|---|
| `snark-core` | library | configuration lookup, HTTPS client (rustls with built-in Mozilla roots), API types, local credential cache, `ssh_config` generation |
| `snark-cli` | `snark` | command-line client |
| `snark-tui` | `snark-tui` | terminal UI that lists VMs and their states, refreshing every 2 s (every 1 s while a VM is changing state) |
| `snark-top` | `snark-top` | host monitor, runs on the server; see [Monitoring](monitoring.md) |

The server publishes prebuilt `snark` and `snark-tui` binaries (static Linux x86_64 and aarch64,
macOS arm64 and x86_64) without authentication, together with an installer:

```sh
curl -fsSL https://vm.example.com:8443/install.sh | sh   # installs to ~/.local/bin, verifies checksums
snark login                                             # paste a token; see below
```

Binaries downloaded from a server have that server's URL written into them (macOS arm64 binaries
are code-signed and left unmodified; the installer writes the URL to `~/.config/snark/url` instead),
so no further configuration is needed. The URL can be overridden with `--url` or `SNARK_URL`; for a self-signed
server use `--cacert` / `SNARK_CACERT`.

`snark` commands:

```sh
snark create [--name N] [--vcpus N] [--mem MiB] [--disk GiB] [--ttl SECONDS] [--no-wait]
             [--env-add NAME]...
snark update <vm> [--env-add NAME]... [--env-rm NAME]...   # variables from the VM's environment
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
snark generalize <vm> [--keep-user]   # strip for imaging, then stop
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

`<vm>` is an ID or a name. As with docker, a unique prefix of either is enough (`snark ssh w`); an
exact ID or name wins over a prefix, and an ambiguous prefix is an error listing the matches. For
`scp`/`rsync` hosts only exact IDs and names count, so real hosts are never mistaken for VMs.
Every command accepts `--json`.

**Environment files.** `--env-add` names a file in `~/.config/snark/environments`, whose variables
reach the VM before its first shell starts:

```yaml
# ~/.config/snark/environments/gh.yaml
environment:
  - GITHUB_TOKEN: $GITHUB_TOKEN
  - GIT_EMAIL: $GIT_EMAIL
```

`$NAME` (or `${NAME}`) resolves from this machine's environment when the file loads and `$$` stands
for a literal `$`, so the VM receives literals: its `/etc/environment`, the file `pam_env` reads for
every ssh, scp and rsync session rather than only login shells, expands nothing at all. A name
repeated within a file or across `--env-add` arguments takes the last value written.
`snark update <vm> --env-rm NAME` forgets the names one file lists, whatever the VM holds for them
now, and edits only what snark wrote there: whatever else sets the same variable keeps its value.
`/etc/environment` belongs to snark, so hand edits there are replaced at the next boot. Values the VM
cannot hold fail here instead: `#`, where the VM cuts a line; matching quotes around a value, which it
strips; whitespace inside a value or at its edges; and a name that is not letters, digits and `_`.

**Shell completion** completes subcommands, flags, VM IDs and names (listed from the server, or from
the local credential cache if the server does not answer within 2 seconds), and the names in
`~/.config/snark/environments`. Load it at shell startup, so it always matches the installed binary:

```sh
echo 'source <(COMPLETE=bash snark)' >> ~/.bashrc
echo 'source <(COMPLETE=zsh snark)' >> ~/.zshrc
echo 'COMPLETE=fish snark | source' >> ~/.config/fish/completions/snark.fish
```

Completion reads the server URL from the environment and `~/.config/snark`, not from `--url` on the
command line being completed.

**SSH, scp and rsync.** snark keeps its SSH state apart from `~/.ssh`, in
`~/.local/share/snark/ssh/` (0700): each VM's key pair and host key in `<vm-id>/`, a generated
`config` with a `Host` entry per VM (its id, and its name if unique and without dots), and the
socket of snark's own ssh-agent, which holds only VM keys. `snark ssh`, `snark scp` and `snark rsync`
fetch missing credentials, start that agent if needed, and run the real `ssh`, `scp` or `rsync`
with `-F ~/.local/share/snark/ssh/config` (rsync: `-e "ssh -F …"`). All other arguments are passed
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
current shell, and `Include "~/.local/share/snark/ssh/config"` in `~/.ssh/config` makes plain
`ssh <vm>` work. Credentials cached by older versions in `~/.local/share/snark/vms/` are moved
automatically.

By default `snark` starts the agent on first use and it runs until `snark agent stop` or logout of the
machine. On Linux, `snark agent install` runs it instead as the systemd user service
`snark-agent.service` (`~/.config/systemd/user/`), started with your session and restarted if it
dies; it loads all saved VM keys when it starts. `snark agent start`/`stop` then start and stop that
service, and `snark agent uninstall` removes it. The unit refers to the `snark` binary by its current
path, so run `snark agent install` again if the binary moves. macOS has no systemd; there the agent
is started on demand.

`snark-tui` keys: arrows or `j`/`k` select, `c` create, `s` start/stop, `d` delete, `a` LAN access
(list, add and revoke grants), `l` console,
`Enter` SSH into the selected VM (the TUI resumes afterwards), `r` refresh, `?` help, `q` quit.

`client/snark.sh` is an older bash client (needs curl and jq), served at `/snark.sh` for platforms
without a prebuilt binary.

Other public download endpoints: `GET /dl` (platforms and checksums),
`GET /dl/<platform>/<snark|snark-tui>[.sha256]`, and `GET /snark` (the Linux x86_64 CLI).
