# LAN access

By default a guest can reach the internet but nothing on the host's local network. Access to
individual LAN machines is granted per VM, per destination IP, protocol (TCP or UDP) and port or
port range, and can be revoked at any time:

```sh
snark allow web 192.168.1.20:445 --ttl 2h --note "file share"
snark allow web 192.168.1.30:8000-8100 192.168.1.30:5353/udp
snark grants web
snark revoke web 192.168.1.20:445       # or a grant id, or --all
```

`snark allow <vm>` without targets lists the current grants and prompts for new ones; in `snark-tui`,
`a` opens the same view for the selected VM.

- Destinations must lie in `EGRESS_GRANT_NETS`, by default the subnets of the host's default-route
  interfaces. The host's own addresses and the network and broadcast addresses are refused.
- Grants take effect immediately and are checked on every packet the guest sends, so revoking one
  (or its TTL expiring) also cuts connections that are already open.
- Grants are kept while the VM is stopped and removed when it is deleted. They survive restarts of
  snarkd and of the host.
- Guest traffic is NATed: LAN machines see connections from the host's address. A service that
  trusts clients by IP will trust the VM like the host itself.
- Broadcast and multicast (mDNS, SSDP, NetBIOS discovery) do not reach guests; address peers by IP
  or by names resolvable through `GUEST_DNS`.

snarkd, which is unprivileged, writes all grants to `/var/lib/snark/egress/rules` and starts
`snark-egress.service` (allowed by the polkit rule). That unit runs `setup/egress-apply.sh` as
root, which validates the file and atomically replaces the `SNARK-EGRESS` firewall chain; an invalid
file revokes all grants.
