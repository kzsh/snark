# Rate limiting

The limits are designed around clients that open many short connections, such as agents that run
each command through a separate `ssh host command`.

- **SSH to VMs** is key-only, so there is no login throttling. A kernel-level ceiling drops new
  connections above `NET_SSH_NEWCONN_PER_MIN` (default 1200 per minute, per source IP and VM). Guest
  sshd allows `MaxStartups 100:30:300` and `MaxSessions 64`. Reusing connections
  (`-o ControlMaster=auto -o ControlPersist=10m -o ControlPath=~/.ssh/cm-%C`, as `snark ssh`,
  `snark scp` and `snark rsync` do)
  avoids most new connections altogether.
- **API, failed authentication**: after `AUTH_FAIL_LIMIT` (10) failures within `AUTH_FAIL_WINDOW`
  (300 s), further requests with an invalid token from that IP get `429`. Requests with a valid
  token are not affected, so clients sharing an IP keep working.
- **API, authenticated requests**: a per-IP budget of `REQ_RATE_PER_SEC` (20) with bursts of
  `REQ_BURST` (200). Long-polling with `?wait=` counts as one request.
- **API connections**: at most `MAX_CONN_PER_IP` (64) and `MAX_CONN_TOTAL` (512) concurrent
  connections, plus a kernel-level ceiling on new connections (`NET_API_NEWCONN_PER_MIN`).
