# Monitoring

`sudo snark-top` shows the state of the host in a terminal UI. It reads `/proc`, `/sys`, systemd,
the journal and the state directory directly, so it also works while snarkd is not running.

- host: CPU (total, per core, history), memory and the memory committed to VMs, swap, load, disk
  usage of the state directory, network throughput of the uplink and the bridge
- services: state of `snarkd`, `snark-net` and `certbot.timer`, API response time, certificate
  expiry, slots and memory budget in use, failed authentications and `429` responses in the last hour
- per VM: state, slot, port, Firecracker PID and uid, CPU, resident memory, allocated and used disk,
  network rates from its tap device, established SSH connections (when the kernel exposes the
  conntrack table), LAN grants, uptime, TTL; Firecracker processes without a VM record are listed as `orphan`
- the selected VM's details or live serial console (`Tab`), and the snarkd and VM unit journal (`a`
  shows HTTP access lines)
- `s` stop/start, `R` restart, `d` delete (via the API, using the server's token)
