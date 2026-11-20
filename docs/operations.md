# Operations

- **Logs**: `journalctl -u snarkd`, `journalctl -u 'snark@*'`; per VM in
  `/var/lib/snark/vms/<id>/provision.log` and `console.log`.
- **Running VMs**: `systemctl list-units 'snark@*'`, `sudo snark-top`, or `snark ls`.
- **Restarts**: restarting snarkd does not affect running VMs. Stopping a `snark@<id>` unit shuts
  the guest down (Ctrl-Alt-Del, then a kill after `STOP_GRACE_SECONDS`); this also happens on host
  shutdown.
- **Outside changes**: `systemctl start` or `stop snark@<id>.service` moves that VM's status within
  5 s: a unit started outside snarkd reports running, one stopped outside it reports stopped. A guest
  that powers itself off reports stopped too.
- **Reaching VMs from elsewhere**: clients connect to `EXTERNAL_HOST` on the API port and on ports
  `SSH_PORT_BASE` to `SSH_PORT_BASE + SLOT_COUNT - 1`. For access from outside a NAT, forward those
  ports and set `EXTERNAL_HOST` to the public name.
- **Docker and ufw**: the firewall rules are inserted at the top of the `FORWARD` and `INPUT` chains
  and coexist with both.
- **Uninstall**: `sudo /opt/snark/setup/uninstall.sh` (or `setup/uninstall.sh` from the checkout)
  deletes all VMs and their disks, stops and removes the services, firewall rules, bridge, polkit
  rule, the installer's ufw rules and the Let's Encrypt certificate, then `/opt/snark`,
  `/etc/snark`, `STATE_DIR` and the `snark` user. It asks first; `--yes` skips the question. The
  checkout is left where it is: `sudo rm -rf /usr/local/src/snark`, or wherever `SNARK_SRC` pointed.
  Clients remove `~/.local/bin/snark{,-tui}`, `~/.config/snark` and `~/.local/share/snark` (after
  `snark agent uninstall` if they installed the agent service).
