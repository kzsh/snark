# Configuration

Everything is in `/etc/snark/snark.conf` (shell syntax, read by the scripts and the daemon).
The file in `config/` documents every setting. The ones most likely to need changing:

| setting | default | meaning |
|---|---|---|
| `EXTERNAL_HOST` | detected at install | host name or IP returned to clients in credentials |
| `API_PORT` | `8443` | HTTPS port of the API |
| `SNARK_SITE_PORT` | `443` | HTTPS port of the site that serves the documentation and the client install commands (`0` = off) |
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
| `AUTOSTART` | `1` | restart VMs that should be running when snarkd starts |
| `TLS_MODE` | `selfsigned` | `selfsigned` or `letsencrypt`, see [TLS](tls.md) |

After editing, restart the daemon (`sudo systemctl restart snarkd`) or, for network settings,
re-run the installer.

To rotate the admin token (client tokens are not affected):

```sh
openssl rand -hex 32 | sudo tee /etc/snark/api-token >/dev/null && sudo systemctl restart snarkd
```
