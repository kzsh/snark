# Client computers and tokens

Several computers can share one server without seeing or changing each other's VMs. Each client
computer has its own token; the token in `/etc/snark/api-token` is the **admin** token.

- A **client token** (`snarkc_…`) sees only the VMs created with it: listing, status, credentials,
  console, start/stop, delete and LAN grants. Other clients' VMs answer `404`.
- The **admin token** sees every VM, with its owner, and manages clients and ownership. VMs created
  with the admin token are owned by the admin.

Registering a computer: run `snark login` on it and paste the admin token. The client registers
itself under its hostname (or `--name`), stores only its own token in `~/.config/snark/token`, and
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
`SNARK_ADMIN_TOKEN`). `snark login --admin` stores the admin token itself, for an administrator's
machine.

snarkd keeps clients in `/var/lib/snark/clients.json` (0600) with only a SHA-256 hash of each
token. `snark-top` on the server shows each VM's owner. The bash client `client/snark.sh` works with
either kind of token but cannot register clients.
