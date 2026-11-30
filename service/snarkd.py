#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""snarkd - tiny HTTP(S) API that provisions Firecracker Debian microVMs with per-VM SSH credentials.

All VM work is done by the shell scripts in ../scripts; this daemon handles auth, the
job/state machine, slot (IP/port) allocation, long-polling, TTL reaping and persistence.

Listeners: the API on API_PORT; a public site on SNARK_SITE_PORT (443) with the documentation and the
commands to install the client, no authentication.

API (all /v1 routes need `Authorization: Bearer <token>`):
  GET    /healthz
  GET    /install.sh                      public: client installer (curl -fsSL URL/install.sh | sh)
  GET    /dl, /dl/<platform>/<bin>[.sha256]  public: prebuilt snark / snark-tui (server URL baked in)
  GET    /snark[.sha256], /snark.sh[.sha256] public: linux-x86_64 cli binary / legacy bash client
  GET    /v1/images
  GET    /v1/vms
  POST   /v1/vms[?wait=SECONDS]          {"image","vcpus","mem_mib","disk_gib","ttl_seconds","name","env"}
  POST   /v1/vms/{id}/environment        {"add":["K=V"],"rm":["K"]}: seed/unset /etc/environment
  GET    /v1/vms/{id}[?wait=SECONDS]     long-polls until the VM leaves a transitional state
  GET    /v1/vms/{id}/credentials[?wait=SECONDS]
  GET    /v1/vms/{id}/console            last 64 KiB of serial console + provisioning log
  POST   /v1/vms/{id}/start | /stop
  DELETE /v1/vms/{id}
  GET    /v1/vms/{id}/egress              egress grants, policy and grantable networks
  POST   /v1/vms/{id}/egress              {"dest","ports","proto","ttl_seconds","note"}: allow a LAN ip:port
  DELETE /v1/vms/{id}/egress[/{grant_id}] revoke one grant, or all
  GET    /v1/whoami                       {"role": "admin"} or {"role": "client", "client": {...}}
  admin token only:
  GET    /v1/clients                      registered client computers
  POST   /v1/clients                      {"name", "replace"}: register a client, returns its token once
  DELETE /v1/clients/{id|name}[?delete_vms=1]
  POST   /v1/vms/{id}/owner               {"client": id|name|null}: transfer a VM (null = admin)

Authorization: the admin token (TOKEN_FILE) sees and manages everything. Each client token
sees only the VMs created with it; other VMs answer 404 as if they did not exist.
"""
import hashlib
import hmac
import html
import ipaddress
import json
import os
import re
import secrets
import signal
import ssl
import subprocess
import sys
import threading
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

TRANSITIONAL = {"queued", "provisioning", "starting", "stopping", "deleting"}
MAX_WAIT = 600
ID_RE = re.compile(r"^vm-[0-9a-f]{10}$")
IMAGE_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
NAME_RE = re.compile(r"^[A-Za-z0-9._-]{0,64}$")
ENV_NAME_RE = re.compile(r"^[A-Za-z0-9_]+$")
ENV_PAIR_RE = re.compile(r"^[A-Za-z0-9_]+=")
GRANT_ID_RE = re.compile(r"^g-[0-9a-f]{8}$")
CLIENT_ID_RE = re.compile(r"^c-[0-9a-f]{8}$")
CLIENT_NAME_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,31}$")
DOCS_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")
# a markdown line that starts a block ends the paragraph above it
PARA_BREAK = re.compile(r"^(#|\s*[-*] |\s*\d+\. |\||```)")
CLIENT_ROUTES = ("install.sh", "snark", "snark.sha256", "snark.sh", "snark.sh.sha256", "dl")
LICENSES = ("LICENSE", "NOTICE", "THIRD-PARTY-LICENSES")
ADMIN = {"role": "admin"}
PORTS_RE = re.compile(r"^([1-9][0-9]{0,4})(?:-([1-9][0-9]{0,4}))?$")


def log(msg):
    print(time.strftime("%Y-%m-%dT%H:%M:%S ") + msg, flush=True)


# snark writes its own variables to a per-VM file, so `snark update` can add and drop names
# without touching what the image shipped
ENV_FILE = "snark-env"


def write_env(vm_dir, env):
    p = os.path.join(vm_dir, ENV_FILE)
    with open(p + ".new", "w") as f:
        f.write("".join(v + "\n" for v in env))
    os.chmod(p + ".new", 0o600)
    os.replace(p + ".new", p)


def env_pairs(pairs):
    """Reject what the guest's pam_env could not read out of /etc/environment."""
    if not isinstance(pairs, list) or any(not isinstance(v, str) or not ENV_PAIR_RE.match(v) for v in pairs):
        raise ApiError(400, "env must be a list of NAME=value strings")


def env_names(names):
    if not isinstance(names, list) or any(not isinstance(k, str) or not ENV_NAME_RE.match(k) for k in names):
        raise ApiError(400, "rm must be a list of variable names")


def merge_env(cur, add, rm):
    """What /etc/environment holds after seeding `add` and forgetting the names in `rm`.

    A name already present keeps its position: only its value changes. Removal matches names, since
    the values the VM holds now say nothing about what the caller meant to remove.
    """
    out = list(cur)
    for v in add:
        at = next((i for i, x in enumerate(out) if x.startswith(v.split("=", 1)[0] + "=")), None)
        if at is None:
            out.append(v)
        else:
            out[at] = v
    drop = set(rm)
    return [v for v in out if v.split("=", 1)[0] not in drop]


def load_conf(path):
    conf = {}
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            v = re.sub(r"\s+#.*$", "", v).strip().strip('"').strip("'")
            conf[k.strip()] = v
    return conf


def md_link(m):
    """[text](url) -> a link; a link to docs/*.md stays on the site."""
    text, url = m[1], m[2]
    if url.endswith(".md"):
        return f'<a href="/docs/{url[:-3]}">{text}</a>'
    return f'<a href="{url}" rel="noopener">{text}</a>'


def md_inline(md):
    """The inline markdown the docs use: `code`, **bold**, [text](url)."""
    s = html.escape(md, quote=False)
    s = re.sub(r"`([^`]+)`", r"<code>\1</code>", s)
    s = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", s)
    return re.sub(r"\[([^\]]+)\]\(([^)\s]+)\)", md_link, s)


def md_html(md):
    """docs/*.md -> (h1 title, body html). Blocks: headings, paragraphs, both lists, tables, ``` code."""
    lines, out, i, title = md.splitlines(), [], 0, ""
    while i < len(lines):
        ln = lines[i].strip()
        if not ln:
            i += 1
            continue
        if ln.startswith("```"):
            j = i + 1
            while j < len(lines) and not lines[j].startswith("```"):
                j += 1
            out.append("<pre><code>" + html.escape("\n".join(lines[i + 1:j]), quote=False)
                       + "\n</code></pre>")
            i = j + 1
            continue
        if ln.startswith("#"):
            level, text = len(ln) - len(ln.lstrip("#")), ln.lstrip("#").strip()
            title = title or (text if level == 1 else "")
            out.append(f"<h{level}>{md_inline(text)}</h{level}>")
            i += 1
            continue
        if ln.startswith("|"):
            rows, j = [], i
            while j < len(lines) and lines[j].lstrip().startswith("|"):
                rows.append([md_inline(c.strip()) for c in lines[j].strip().strip("|").split("|")])
                j += 1
            rows = [r for r in rows if not all(set(c) <= set("-: ") for c in r)]
            out.append("<table><tr>" + "".join(f"<th>{c}</th>" for c in rows[0]) + "</tr>"
                       + "".join("<tr>" + "".join(f"<td>{c}</td>" for c in r) + "</tr>"
                                for r in rows[1:]) + "</table>")
            i = j
            continue
        if re.match(r"([-*]|\d+\.) ", ln):
            items, tag = [], "ol" if ln[0].isdigit() else "ul"
            while i < len(lines) and re.match(r"\s*(?:[-*]|\d+\.) ", lines[i]):
                items.append(re.sub(r"^\s*(?:[-*]|\d+\.) ", "", lines[i].rstrip()))
                i += 1
            out.append(f"<{tag}>" + "".join(f"<li>{md_inline(x)}</li>" for x in items) + f"</{tag}>")
            continue
        j = i + 1
        while j < len(lines) and lines[j].strip() and not PARA_BREAK.match(lines[j]):
            j += 1
        out.append("<p>" + md_inline(" ".join(x.strip() for x in lines[i:j])) + "</p>")
        i = j
    return title, "".join(out)


class Config:
    def __init__(self, path):
        c = load_conf(path)
        self.path = path
        here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        self.home = c.get("SNARK_HOME", here)
        self.scripts = os.path.join(self.home, "scripts")
        self.state_dir = c.get("STATE_DIR", "/var/lib/snark")
        self.vms_dir = os.path.join(self.state_dir, "vms")
        self.jail_dir = os.path.join(self.state_dir, "jail", "firecracker")
        self.images_dir = os.path.join(self.state_dir, "images")
        self.listen = c.get("API_LISTEN", "0.0.0.0")
        self.port = int(c.get("API_PORT", "8443"))
        self.site_port = int(c.get("SNARK_SITE_PORT", "443"))
        self.token_file = c.get("TOKEN_FILE", "/etc/snark/api-token")
        self.tls_cert = c.get("TLS_CERT", "")
        self.tls_key = c.get("TLS_KEY", "")
        self.tls_mode = c.get("TLS_MODE", "selfsigned")
        self.external_host = c.get("EXTERNAL_HOST") or "127.0.0.1"
        self.subnet_prefix = c.get("SUBNET_PREFIX", "172.30.0")
        self.slot_count = int(c.get("SLOT_COUNT", "64"))
        self.slot_ip_offset = int(c.get("SLOT_IP_OFFSET", "10"))
        self.ssh_port_base = int(c.get("SSH_PORT_BASE", "22000"))
        self.default_image = c.get("DEFAULT_IMAGE", "debian-13")
        self.guest_user = c.get("GUEST_USER", "debian")
        g = lambda k, d: int(c.get(k, d))
        self.defaults = dict(vcpus=g("DEFAULT_VCPUS", 2), mem_mib=g("DEFAULT_MEM_MIB", 2048),
                             disk_gib=g("DEFAULT_DISK_GIB", 10), ttl_seconds=g("DEFAULT_TTL_SECONDS", 0))
        self.limits = dict(vcpus=g("MAX_VCPUS", 8), mem_mib=g("MAX_MEM_MIB", 16384),
                           disk_gib=g("MAX_DISK_GIB", 100), ttl_seconds=g("MAX_TTL_SECONDS", 0))
        self.max_total_mem = g("MAX_TOTAL_MEM_MIB", 0)
        self.max_parallel = g("MAX_PARALLEL_CREATES", 4)
        self.autostart = c.get("AUTOSTART", "1") == "1"
        self.use_jailer = c.get("USE_JAILER", "0") == "1"
        self.auth_fail_limit = g("AUTH_FAIL_LIMIT", 10)
        self.auth_fail_window = g("AUTH_FAIL_WINDOW", 300)
        self.req_rate = float(c.get("REQ_RATE_PER_SEC", "20"))
        self.req_burst = g("REQ_BURST", 200)
        self.conn_per_ip = g("MAX_CONN_PER_IP", 64)
        self.conn_total = g("MAX_CONN_TOTAL", 512)
        self.no_network = c.get("NO_NETWORK", "0") == "1"
        self.block_private = c.get("BLOCK_PRIVATE_NETS", "1") == "1"
        self.egress_grant_nets = c.get("EGRESS_GRANT_NETS", "lan")
        self.egress_max = g("EGRESS_MAX_GRANTS_PER_VM", 32)
        self.egress_file = os.path.join(self.state_dir, "egress", "rules")
        self.clients_file = os.path.join(self.state_dir, "clients.json")


class ApiError(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status, self.message = status, message


class RateLimiter:
    """Per-client-IP protections for both listeners.

    * failed auth: after AUTH_FAIL_LIMIT failures within AUTH_FAIL_WINDOW, further *invalid* requests
      from that IP get 429 without a token check. Requests carrying a valid (admin or client) token are never blocked
      by failures (other agents behind the same NAT must keep working); with a 256-bit token this
      limiter is about noise/CPU, not guessability.
    * request budget: token bucket per IP (REQ_RATE_PER_SEC, burst REQ_BURST) over authenticated calls
      and client downloads. Long-polls (?wait=) count once, so polling agents should use them.
    * concurrent connections: per IP and total (long-polls hold a connection + thread).
    """

    def __init__(self, cfg):
        self.cfg = cfg
        self.lock = threading.Lock()
        self.fails = {}    # ip -> [timestamps]
        self.buckets = {}  # ip -> [tokens, last]
        self.conns = {}    # ip -> count
        self.total = 0

    def blocked_for_failures(self, ip):
        with self.lock:
            now = time.monotonic()
            f = [t for t in self.fails.get(ip, []) if now - t < self.cfg.auth_fail_window]
            self.fails[ip] = f
            if self.cfg.auth_fail_limit and len(f) >= self.cfg.auth_fail_limit:
                return int(self.cfg.auth_fail_window - (now - f[0])) + 1
            return 0

    def record_failure(self, ip):
        with self.lock:
            self.fails.setdefault(ip, []).append(time.monotonic())

    def take(self, ip):
        if self.cfg.req_rate <= 0:
            return 0
        with self.lock:
            now = time.monotonic()
            tokens, last = self.buckets.get(ip, [float(self.cfg.req_burst), now])
            tokens = min(float(self.cfg.req_burst), tokens + (now - last) * self.cfg.req_rate)
            if tokens < 1:
                self.buckets[ip] = [tokens, now]
                return int((1 - tokens) / self.cfg.req_rate) + 1
            self.buckets[ip] = [tokens - 1, now]
            return 0

    def conn_open(self, ip):
        with self.lock:
            if self.total >= self.cfg.conn_total or self.conns.get(ip, 0) >= self.cfg.conn_per_ip:
                return False
            self.total += 1
            self.conns[ip] = self.conns.get(ip, 0) + 1
            return True

    def conn_close(self, ip):
        with self.lock:
            self.total -= 1
            n = self.conns.get(ip, 1) - 1
            if n <= 0:
                self.conns.pop(ip, None)
            else:
                self.conns[ip] = n

    def prune(self):
        with self.lock:
            now = time.monotonic()
            for ip in [i for i, f in self.fails.items() if not f or now - f[-1] > self.cfg.auth_fail_window]:
                del self.fails[ip]
            full = float(self.cfg.req_burst)
            for ip in [i for i, (t, l) in self.buckets.items()
                       if min(full, t + (now - l) * self.cfg.req_rate) >= full]:
                del self.buckets[ip]


class Clients:
    """Client computers, each with its own API token. Only SHA-256 hashes of tokens are stored
    (clients.json in the state dir, 0600); the token is shown once when the client is created."""

    def __init__(self, path):
        self.path = path
        self.lock = threading.Lock()
        self.by_id = {}
        self.dirty = False
        try:
            with open(path) as f:
                for c in json.load(f).get("clients", []):
                    self.by_id[c["id"]] = c
        except FileNotFoundError:
            pass
        self.by_hash = {c["token_sha256"]: c for c in self.by_id.values()}

    @staticmethod
    def public(c):
        return {k: c.get(k) for k in ("id", "name", "created_at", "last_used_at", "last_ip")}

    def _save(self):
        tmp = self.path + ".tmp"
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            json.dump({"clients": sorted(self.by_id.values(), key=lambda c: c["created_at"])}, f, indent=1)
        os.replace(tmp, self.path)
        self.dirty = False

    def lookup(self, token, ip):
        """Client for a presented token (or None). The dict lookup is on a SHA-256 of the token,
        so its timing reveals nothing useful about valid tokens."""
        h = hashlib.sha256(token.encode()).hexdigest()
        with self.lock:
            c = self.by_hash.get(h)
            if c:
                now = time.time()
                if now - (c.get("last_used_at") or 0) > 60 or c.get("last_ip") != ip:
                    c["last_used_at"], c["last_ip"] = now, ip
                    self.dirty = True
            return c

    def find(self, ident):
        with self.lock:
            if ident in self.by_id:
                return self.by_id[ident]
            return next((c for c in self.by_id.values() if c["name"] == ident), None)

    def name_of(self, cid):
        c = self.by_id.get(cid)
        return c["name"] if c else None

    def add(self, name, replace=False):
        if not isinstance(name, str) or not CLIENT_NAME_RE.match(name):
            raise ApiError(400, "client name must match [a-z0-9][a-z0-9._-]{0,31}")
        token = "snarkc_" + secrets.token_hex(32)
        h = hashlib.sha256(token.encode()).hexdigest()
        with self.lock:
            c = next((x for x in self.by_id.values() if x["name"] == name), None)
            if c and not replace:
                raise ApiError(409, f"client {name!r} exists; pass replace=true to issue it a new token "
                                    "(the old one stops working)")
            if c:
                del self.by_hash[c["token_sha256"]]
                c["token_sha256"] = h
                c["rotated_at"] = time.time()
            else:
                c = {"id": "c-" + secrets.token_hex(4), "name": name, "token_sha256": h,
                     "created_at": time.time(), "last_used_at": None, "last_ip": None}
                self.by_id[c["id"]] = c
            self.by_hash[h] = c
            self._save()
        return c, token

    def remove(self, cid):
        with self.lock:
            c = self.by_id.pop(cid)
            self.by_hash.pop(c["token_sha256"], None)
            self._save()

    def flush(self):
        with self.lock:
            if self.dirty:
                self._save()


class Manager:
    PERSIST = ("id", "name", "status", "desired", "image", "vcpus", "mem_mib", "disk_gib", "user",
               "slot", "created_at", "ready_at", "expires_at", "error", "boot_seconds", "egress", "owner")

    def __init__(self, cfg):
        self.cfg = cfg
        self.clients = Clients(cfg.clients_file)
        self.lock = threading.RLock()
        self.cond = threading.Condition(self.lock)
        self.vms = {}
        self.procs = {}  # vm id -> running script Popen
        self.pool = ThreadPoolExecutor(max_workers=max(2, cfg.max_parallel))
        os.makedirs(cfg.vms_dir, exist_ok=True)
        self.egress_lock = threading.Lock()
        # slots that have grants in the firewall according to the last rules file written; a slot
        # whose VM is gone but whose grants may still be applied is not handed to a new VM
        self.egress_applied = self.egress_file_slots()
        self.egress_dirty = True
        self.egress_retry_at = 0.0

    # ---------- persistence ----------
    def vm_dir(self, vid):
        return os.path.join(self.cfg.vms_dir, vid)

    def run_dir(self, vid):
        """Where the vm-*.sh scripts keep a VM's firecracker files: the jail root when jailed."""
        if self.cfg.use_jailer:
            return os.path.join(self.cfg.jail_dir, vid, "root")
        return self.vm_dir(vid)

    def has_config(self, vid):
        """True once vm-create.sh has written the VM's firecracker config: what marks a VM as one
        snark can start again."""
        return os.path.exists(os.path.join(self.run_dir(vid), "vm.json"))

    def save(self, vm):
        d = self.vm_dir(vm["id"])
        if not os.path.isdir(d):
            return
        tmp = os.path.join(d, ".state.json.tmp")
        with open(tmp, "w") as f:
            json.dump({k: vm.get(k) for k in self.PERSIST} | {"egress": vm.get("egress") or []}, f, indent=1)
        os.replace(tmp, os.path.join(d, "state.json"))

    def update(self, vm, **kw):
        with self.cond:
            vm.update(kw)
            self.save(vm)
            self.cond.notify_all()

    def load(self):
        for vid in sorted(os.listdir(self.cfg.vms_dir)):
            p = os.path.join(self.vm_dir(vid), "state.json")
            if not ID_RE.match(vid) or not os.path.exists(p):
                continue
            try:
                with open(p) as f:
                    vm = json.load(f)
            except Exception as e:
                log(f"skipping {vid}: {e}")
                continue
            self.vms[vid] = vm
        alive_set = self.alive_set()
        for vm in list(self.vms.values()):
            alive = vm["id"] in alive_set
            st = vm["status"]
            if st == "deleting":
                self.submit(self._delete, vm)
            elif st in ("queued", "provisioning"):
                self.kill_fc(vm["id"])
                self.update(vm, status="failed", error="interrupted by daemon restart")
            elif alive:
                self.update(vm, status="running")
            elif vm.get("desired") == "running" and self.cfg.autostart and st in ("running", "starting"):
                self.update(vm, status="starting")
                self.submit(self._run_op, vm, "vm-start.sh", "running")
            elif st in ("running", "starting", "stopping"):
                self.update(vm, status="stopped")
        log(f"loaded {len(self.vms)} vm(s)")

    # ---------- helpers ----------
    def alive_set(self):
        """ids of VMs whose firecracker is running (one systemctl call in jailer mode)."""
        if self.cfg.use_jailer:
            try:
                out = subprocess.run(["systemctl", "list-units", "--plain", "--no-legend", "--no-pager",
                                      "--state=active,activating,deactivating", "snark@vm-*.service"],
                                     capture_output=True, text=True, timeout=20).stdout
            except Exception as e:
                log(f"alive_set: systemctl failed: {e}")
                return {vid for vid, v in self.vms.items() if v["status"] == "running"}  # assume unchanged
            return {m.group(1) for m in re.finditer(r"^snark@(vm-[0-9a-f]{10})\.service", out, re.M)}
        with self.lock:
            ids = list(self.vms)
        return {vid for vid in ids if self.pid_alive(vid)}

    def pid_alive(self, vid):
        if self.cfg.use_jailer:
            return subprocess.run(["systemctl", "is-active", "--quiet", f"snark@{vid}.service"]).returncode == 0
        try:
            with open(os.path.join(self.vm_dir(vid), "firecracker.pid")) as f:
                pid = int(f.read().strip())
            with open(f"/proc/{pid}/cmdline", "rb") as f:
                return b"firecracker" in f.read()
        except Exception:
            return False

    def kill_fc(self, vid):
        if self.cfg.use_jailer:
            unit = f"snark@{vid}.service"
            for cmd in (["systemctl", "kill", "--signal=SIGKILL", unit], ["systemctl", "stop", unit],
                        ["systemctl", "reset-failed", unit]):
                subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60)
            return
        try:
            with open(os.path.join(self.vm_dir(vid), "firecracker.pid")) as f:
                pid = int(f.read().strip())
            if self.pid_alive(vid):
                os.kill(pid, signal.SIGKILL)
        except Exception:
            pass

    def submit(self, fn, *a):
        def wrapped():
            try:
                fn(*a)
            except Exception:
                log("worker error: " + traceback.format_exc())
        self.pool.submit(wrapped)

    def run_script(self, vm, script):
        d = self.vm_dir(vm["id"])
        logpath = os.path.join(d, "provision.log")
        env = dict(os.environ, SNARK_CONF=self.cfg.path)
        with open(logpath, "a") as lf:
            lf.write(f"--- {time.strftime('%Y-%m-%dT%H:%M:%S')} {script}\n")
            lf.flush()
            p = subprocess.Popen([os.path.join(self.cfg.scripts, script), d], stdout=lf,
                                 stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                                 start_new_session=True, env=env)
            with self.lock:
                self.procs[vm["id"]] = p
            rc = p.wait()
            with self.lock:
                self.procs.pop(vm["id"], None)
        if rc != 0:
            err = "script failed"
            try:
                with open(logpath) as f:
                    lines = [l.strip() for l in f.readlines() if l.strip()]
                errs = [l for l in lines if l.startswith("ERROR:")]
                err = (errs[-1] if errs else lines[-1])[:500]
            except Exception:
                pass
            raise RuntimeError(f"{script} exit {rc}: {err}")

    def public(self, vm):
        out = {k: vm.get(k) for k in self.PERSIST}
        out["egress"] = vm.get("egress") or []
        if vm.get("slot") is not None:
            out["ssh_host"] = self.cfg.external_host
            out["ssh_port"] = self.cfg.ssh_port_base + vm["slot"]
            out["guest_ip"] = f"{self.cfg.subnet_prefix}.{self.cfg.slot_ip_offset + vm['slot']}"
        out["credentials_ready"] = vm["status"] == "running"
        owner = vm.get("owner")
        out["owner_name"] = (self.clients.name_of(owner) or f"{owner} (removed)") if owner else "admin"
        return out

    # ---------- ownership ----------
    @staticmethod
    def can_see(who, vm):
        return who["role"] == "admin" or vm.get("owner") == who["client"]["id"]

    def get_for(self, vid, who):
        """The VM if `who` may see it; otherwise 404, exactly like a VM that does not exist."""
        vm = self.get(vid)
        if not self.can_see(who, vm):
            raise ApiError(404, "no such vm")
        return vm

    def visible(self, who):
        with self.lock:
            return [self.public(v) for v in self.vms.values() if self.can_see(who, v)]

    def transfer(self, vid, target):
        vm = self.get(vid)
        if target in (None, "", "admin"):
            owner = None
        else:
            c = self.clients.find(target) if isinstance(target, str) else None
            if not c:
                raise ApiError(400, f"no client {target!r}")
            owner = c["id"]
        self.update(vm, owner=owner)
        log(f"{vid}: owner -> {owner or 'admin'}")
        return vm

    def remove_client(self, ident, delete_vms=False):
        c = self.clients.find(ident)
        if not c:
            raise ApiError(404, "no such client")
        with self.lock:
            owned = [v["id"] for v in self.vms.values() if v.get("owner") == c["id"] and v["status"] != "deleting"]
        if owned and not delete_vms:
            raise ApiError(409, f"client {c['name']} owns {len(owned)} VM(s) {owned}; transfer them, "
                                "or pass delete_vms=1")
        self.clients.remove(c["id"])
        for vid in owned:
            self.delete(vid)
        log(f"client {c['id']} ({c['name']}) removed" + (f", deleting {len(owned)} VM(s)" if owned else ""))
        return {"client": Clients.public(c), "deleted_vms": owned}

    def client_list(self):
        with self.lock:
            counts = {}
            for v in self.vms.values():
                counts[v.get("owner")] = counts.get(v.get("owner"), 0) + 1
        with self.clients.lock:
            cs = sorted(self.clients.by_id.values(), key=lambda c: c["created_at"])
            return {"clients": [dict(Clients.public(c), vms=counts.get(c["id"], 0)) for c in cs],
                    "admin_vms": counts.get(None, 0)}

    def get(self, vid):
        with self.lock:
            vm = self.vms.get(vid)
        if not vm:
            raise ApiError(404, "no such vm")
        return vm

    def wait_for(self, vid, timeout, pred):
        deadline = time.monotonic() + min(max(timeout, 0), MAX_WAIT)
        with self.cond:
            while True:
                vm = self.vms.get(vid)
                if vm is None or pred(vm):
                    return vm
                left = deadline - time.monotonic()
                if left <= 0:
                    return vm
                self.cond.wait(min(left, 5))

    def images(self):
        out = []
        if os.path.isdir(self.cfg.images_dir):
            for n in sorted(os.listdir(self.cfg.images_dir)):
                d = os.path.join(self.cfg.images_dir, n)
                if os.path.exists(os.path.join(d, "rootfs.ext4")) and os.path.exists(os.path.join(d, "vmlinux")):
                    out.append(n)
        return out

    # ---------- operations ----------
    def create(self, req, owner=None):
        if not isinstance(req, dict):
            raise ApiError(400, "body must be a JSON object")
        unknown = set(req) - {"image", "vcpus", "mem_mib", "disk_gib", "ttl_seconds", "name", "env"}
        if unknown:
            raise ApiError(400, f"unknown fields: {sorted(unknown)}")
        image = req.get("image") or self.cfg.default_image
        if not isinstance(image, str) or not IMAGE_RE.match(image) or image not in self.images():
            raise ApiError(400, f"unknown image {image!r}; available: {self.images()}")
        name = req.get("name") or ""
        if not isinstance(name, str) or not NAME_RE.match(name):
            raise ApiError(400, "name must match [A-Za-z0-9._-]{0,64}")
        env = req.get("env") or []
        env_pairs(env)
        vals = {}
        for k, dflt in self.cfg.defaults.items():
            v = req.get(k, dflt)
            if not isinstance(v, int) or isinstance(v, bool) or v < 0:
                raise ApiError(400, f"{k} must be a non-negative integer")
            lim = self.cfg.limits[k]
            if lim and v > lim:
                raise ApiError(400, f"{k} exceeds limit {lim}")
            vals[k] = v
        if vals["vcpus"] < 1 or vals["mem_mib"] < 256 or vals["disk_gib"] < 4:
            raise ApiError(400, "minimums: vcpus>=1, mem_mib>=256, disk_gib>=4")
        ttl = vals.pop("ttl_seconds")
        if self.cfg.limits["ttl_seconds"] and ttl == 0:
            ttl = self.cfg.limits["ttl_seconds"]

        with self.cond:
            used = {v["slot"] for v in self.vms.values() if v.get("slot") is not None}
            used |= self.egress_applied  # grants of a deleted VM not yet removed from the firewall
            free = [s for s in range(self.cfg.slot_count) if s not in used]
            if not free:
                raise ApiError(503, "no free vm slots")
            if self.cfg.max_total_mem:
                total = sum(v["mem_mib"] for v in self.vms.values()) + vals["mem_mib"]
                if total > self.cfg.max_total_mem:
                    raise ApiError(503, "host memory budget exhausted")
            vid = "vm-" + secrets.token_hex(5)
            now = time.time()
            vm = dict(id=vid, name=name, status="queued", desired="running", image=image,
                      user=self.cfg.guest_user, slot=free[0], created_at=now, ready_at=None,
                      expires_at=(now + ttl) if ttl else None, error=None, boot_seconds=None,
                      egress=[], owner=owner, **vals)
            d = self.vm_dir(vid)
            os.makedirs(d, mode=0o700)
            with open(os.path.join(d, "params.env"), "w") as f:
                f.write(f"VM_ID={vid}\nSLOT={vm['slot']}\nIMAGE={image}\nVCPUS={vm['vcpus']}\n"
                        f"MEM_MIB={vm['mem_mib']}\nDISK_GIB={vm['disk_gib']}\nGUEST_USER={vm['user']}\n")
            if env:
                write_env(d, env)
            self.vms[vid] = vm
            self.save(vm)
            self.cond.notify_all()
        log(f"{vid}: queued create {image} {vals} slot={vm['slot']} owner={owner or 'admin'}")
        self.submit(self._create, vm)
        return vm

    def env_update(self, vid, req):
        """Seed `add` and drop the names in `rm` from the VM's /etc/environment."""
        if not isinstance(req, dict):
            raise ApiError(400, "body must be a JSON object")
        unknown = set(req) - {"add", "rm"}
        if unknown:
            raise ApiError(400, f"unknown fields: {sorted(unknown)}")
        add, rm = req.get("add") or [], req.get("rm") or []
        env_pairs(add)
        env_names(rm)
        vm = self.get(vid)
        if vm["status"] in TRANSITIONAL:
            raise ApiError(409, f"cannot change the environment while {vm['status']}")
        if vm["status"] != "running" and not self.has_config(vid):
            raise ApiError(409, f"no disk image to change for {vid}")
        with self.cond:
            d = self.vm_dir(vid)
            try:
                with open(os.path.join(d, ENV_FILE)) as f:
                    env = [ln.strip() for ln in f if ln.strip()]
            except FileNotFoundError:
                env = []
            write_env(d, merge_env(env, add, rm))
        try:
            self.run_script(vm, "vm-env.sh")
        except Exception as e:
            raise ApiError(500, f"environment update failed: {e}")
        return vm

    def _create(self, vm):
        if vm["status"] != "queued":
            return
        t0 = time.time()
        self.update(vm, status="provisioning")
        try:
            self.run_script(vm, "vm-create.sh")
        except Exception as e:
            if vm["status"] == "deleting":
                return
            log(f"{vm['id']}: create failed: {e}")
            self.kill_fc(vm["id"])
            self.update(vm, status="failed", error=str(e))
            return
        if vm["status"] == "deleting":
            return
        self.update(vm, status="running", ready_at=time.time(), boot_seconds=round(time.time() - t0, 2))
        log(f"{vm['id']}: running ({vm['boot_seconds']}s)")

    def _run_op(self, vm, script, final):
        try:
            self.run_script(vm, script)
        except Exception as e:
            if vm["status"] == "deleting":
                return
            if final == "running":
                # a start that died partway (no memory, no disk space) can leave the unit active,
                # and snarkd can stop a VM it believes has stopped: take it down now
                self.kill_fc(vm["id"])
                self.update(vm, status="failed", error=str(e))
            else:
                self.update(vm, status="stopped", error=str(e))
            return
        if vm["status"] != "deleting":
            self.update(vm, status=final, error=None, **({"ready_at": time.time()} if final == "running" else {}))

    def start(self, vid):
        vm = self.get(vid)
        with self.cond:
            if vm["status"] == "running":
                return vm
            if vm["status"] not in ("stopped", "failed"):
                raise ApiError(409, f"cannot start vm in state {vm['status']}")
            if not self.has_config(vid):
                raise ApiError(409, f"no disk image to start for {vid}")
            self.update(vm, status="starting", desired="running", error=None)
        self.submit(self._run_op, vm, "vm-start.sh", "running")
        return vm

    def stop(self, vid):
        vm = self.get(vid)
        with self.cond:
            if vm["status"] == "stopped":
                return vm
            if vm["status"] not in ("running", "failed"):
                raise ApiError(409, f"cannot stop vm in state {vm['status']}")
            self.update(vm, status="stopping", desired="stopped")
        self.submit(self._run_op, vm, "vm-stop.sh", "stopped")
        return vm

    def delete(self, vid):
        vm = self.get(vid)
        with self.cond:
            if vm["status"] == "deleting":
                return vm
            self.update(vm, status="deleting", desired="deleted")
            p = self.procs.get(vid)
        if p:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except Exception:
                pass
        self.submit(self._delete, vm)
        return vm

    def _delete(self, vm):
        vid = vm["id"]
        # wait for any in-flight script to exit
        for _ in range(100):
            with self.lock:
                if vid not in self.procs:
                    break
            time.sleep(0.1)
        self.kill_fc(vid)
        d = self.vm_dir(vid)
        if os.path.isdir(d):
            subprocess.run([os.path.join(self.cfg.scripts, "vm-destroy.sh"), d],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           env=dict(os.environ, SNARK_CONF=self.cfg.path))
        if os.path.isdir(d):
            subprocess.run(["rm", "-rf", "--one-file-system", d])
        if vm.get("egress"):
            vm["egress"] = []
            try:
                self.egress_sync()
            except Exception as e:
                log(f"{vid}: removing egress grants failed, slot {vm.get('slot')} held until it succeeds: {e}")
        with self.cond:
            self.vms.pop(vid, None)
            self.cond.notify_all()
        log(f"{vid}: deleted")

    def credentials(self, vid):
        vm = self.get(vid)
        if vm["status"] != "running":
            raise ApiError(409, f"vm is {vm['status']}; credentials available once running"
                           + (f" (error: {vm['error']})" if vm.get("error") else ""))
        d = self.vm_dir(vid)
        with open(os.path.join(d, "id_ed25519")) as f:
            priv = f.read()
        with open(os.path.join(d, "id_ed25519.pub")) as f:
            pub = f.read().strip()
        hostkeys = []
        try:
            with open(os.path.join(d, "hostkeys.pub")) as f:
                hostkeys = [l.strip() for l in f if l.strip()]
        except FileNotFoundError:
            pass
        host, port, user = self.cfg.external_host, self.cfg.ssh_port_base + vm["slot"], vm["user"]
        kh = "".join(f"[{host}]:{port} {k}\n" for k in hostkeys)
        return {
            "vm_id": vid, "user": user, "host": host, "port": port,
            "private_key": priv, "public_key": pub, "host_keys": hostkeys, "known_hosts": kh,
            "ssh_command": f"ssh -i {vid}.key -o UserKnownHostsFile={vid}.known_hosts -p {port} {user}@{host}",
        }

    # ---------- egress grants ----------
    # Guests reach the internet freely; private ranges (BLOCK_PRIVATE_NETS) only through per-VM
    # grants of one destination IP + protocol + port (range). snarkd writes all grants to
    # EGRESS_FILE and starts snark-egress.service, whose root helper (setup/egress-apply.sh)
    # validates the file and atomically replaces the SNARK-EGRESS chain.

    def guest_ip(self, slot):
        return f"{self.cfg.subnet_prefix}.{self.cfg.slot_ip_offset + slot}"

    def egress_file_slots(self):
        slots = set()
        try:
            with open(self.cfg.egress_file) as f:
                for line in f:
                    parts = line.split()
                    if parts and parts[0].startswith(self.cfg.subnet_prefix + "."):
                        slots.add(int(parts[0].rsplit(".", 1)[1]) - self.cfg.slot_ip_offset)
        except (FileNotFoundError, ValueError):
            pass
        return slots

    @staticmethod
    def _ip_lines(args):
        try:
            return subprocess.run(["ip", "-4", "-o"] + args, capture_output=True, text=True,
                                  timeout=10).stdout.splitlines()
        except Exception:
            return []

    def host_addresses(self):
        out = set()
        for line in self._ip_lines(["addr", "show"]):
            m = re.search(r"\binet (\d+\.\d+\.\d+\.\d+)/", line)
            if m:
                out.add(ipaddress.IPv4Address(m.group(1)))
        return out

    def grantable_networks(self):
        """EGRESS_GRANT_NETS resolved to networks; "lan" = subnets of the default-route interfaces."""
        nets = []
        for item in re.split(r"[\s,]+", self.cfg.egress_grant_nets.strip()):
            if not item:
                continue
            if item == "lan":
                devs = set()
                for line in self._ip_lines(["route", "show", "default"]):
                    m = re.search(r"\bdev (\S+)", line)
                    if m:
                        devs.add(m.group(1))
                for dev in sorted(devs):
                    for line in self._ip_lines(["route", "show", "dev", dev, "scope", "link", "proto", "kernel"]):
                        try:
                            nets.append(ipaddress.IPv4Network(line.split()[0]))
                        except (ValueError, IndexError):
                            pass
            else:
                try:
                    nets.append(ipaddress.IPv4Network(item, strict=False))
                except ValueError:
                    log(f"ignoring invalid EGRESS_GRANT_NETS entry {item!r}")
        guest_net = ipaddress.IPv4Network(f"{self.cfg.subnet_prefix}.0/24")
        return [n for n in dict.fromkeys(nets) if not n.overlaps(guest_net)]

    def egress_info(self, vm):
        now = time.time()
        return {
            "vm_id": vm["id"],
            "guest_ip": self.guest_ip(vm["slot"]) if vm.get("slot") is not None else None,
            "grants": [g for g in vm.get("egress") or [] if not g.get("expires_at") or g["expires_at"] > now],
            "policy": {"internet": "open", "private": "grants" if self.cfg.block_private else "open"},
            "grantable": [str(n) for n in self.grantable_networks()],
            "max_grants": self.cfg.egress_max,
        }

    def _parse_grant(self, req):
        if not isinstance(req, dict):
            raise ApiError(400, "body must be a JSON object")
        unknown = set(req) - {"dest", "ports", "proto", "ttl_seconds", "note"}
        if unknown:
            raise ApiError(400, f"unknown fields: {sorted(unknown)}")
        try:
            dest = ipaddress.IPv4Address(str(req.get("dest", "")).strip())
        except ValueError:
            raise ApiError(400, "dest must be an IPv4 address")
        nets = self.grantable_networks()
        net = next((n for n in nets if dest in n), None)
        if net is None:
            raise ApiError(400, f"{dest} is not in a grantable network {[str(n) for n in nets]} (EGRESS_GRANT_NETS)")
        if net.prefixlen < 31 and dest in (net.network_address, net.broadcast_address):
            raise ApiError(400, f"{dest} is the network or broadcast address of {net}")
        if dest in self.host_addresses():
            raise ApiError(400, f"{dest} is an address of this host; guests cannot be given access to the host")
        proto = req.get("proto", "tcp")
        if proto not in ("tcp", "udp"):
            raise ApiError(400, "proto must be tcp or udp")
        ports = req.get("ports")
        if isinstance(ports, int) and not isinstance(ports, bool):
            ports = str(ports)
        m = PORTS_RE.match(ports) if isinstance(ports, str) else None
        lo, hi = (int(m.group(1)), int(m.group(2) or m.group(1))) if m else (0, 0)
        if not m or not (1 <= lo <= hi <= 65535):
            raise ApiError(400, "ports must be a port (1-65535) or a range like 8000-8100")
        ttl = req.get("ttl_seconds", 0)
        if not isinstance(ttl, int) or isinstance(ttl, bool) or ttl < 0:
            raise ApiError(400, "ttl_seconds must be a non-negative integer")
        note = req.get("note", "")
        if not isinstance(note, str) or len(note) > 200 or any(not c.isprintable() for c in note):
            raise ApiError(400, "note must be printable text of at most 200 characters")
        return {"proto": proto, "dest": str(dest), "ports": str(lo) if lo == hi else f"{lo}-{hi}",
                "ttl": ttl, "note": note}

    def egress_add(self, vid, req):
        g = self._parse_grant(req)
        vm = self.get(vid)
        with self.egress_lock:
            if vm["status"] == "deleting" or vm.get("slot") is None:
                raise ApiError(409, f"vm is {vm['status']}")
            now = time.time()
            old = list(vm.get("egress") or [])
            grants = [x for x in old if not x.get("expires_at") or x["expires_at"] > now]
            expires = (now + g["ttl"]) if g["ttl"] else None
            existing = next((x for x in grants if (x["proto"], x["dest"], x["ports"]) ==
                             (g["proto"], g["dest"], g["ports"])), None)
            if existing:
                grant = dict(existing, expires_at=expires, note=g["note"] or existing.get("note", ""))
                grants = [grant if x is existing else x for x in grants]
                created = False
            else:
                if len(grants) >= self.cfg.egress_max:
                    raise ApiError(409, f"vm already has {len(grants)} grants (EGRESS_MAX_GRANTS_PER_VM)")
                grant = {"id": "g-" + secrets.token_hex(4), "proto": g["proto"], "dest": g["dest"],
                         "ports": g["ports"], "created_at": now, "expires_at": expires, "note": g["note"]}
                grants.append(grant)
                created = True
            self._egress_commit(vm, grants, old)
        log(f"{vid}: egress {'granted' if created else 'renewed'} {grant['id']} "
            f"{grant['proto']} {grant['dest']}:{grant['ports']}" + (f" ttl={g['ttl']}s" if g["ttl"] else ""))
        return grant, created

    def egress_revoke(self, vid, grant_id=None):
        vm = self.get(vid)
        with self.egress_lock:
            old = list(vm.get("egress") or [])
            if grant_id is None:
                grants = []
            else:
                grants = [x for x in old if x["id"] != grant_id]
                if len(grants) == len(old):
                    raise ApiError(404, "no such grant")
            self._egress_commit(vm, grants, old)
        log(f"{vid}: egress revoked {grant_id or 'all'}")

    def _egress_commit(self, vm, grants, old):
        """Persist + apply under egress_lock; on failure restore the previous grants."""
        self.update(vm, egress=grants)
        try:
            self._egress_apply_locked()
        except Exception as e:
            self.update(vm, egress=old)
            try:
                self._egress_apply_locked()
            except Exception:
                pass
            raise ApiError(500, f"applying firewall rules failed: {e}")

    def egress_sync(self):
        with self.egress_lock:
            self._egress_apply_locked()

    def _egress_apply_locked(self):
        now = time.time()
        lines, slots = [], set()
        with self.lock:
            vms = list(self.vms.values())
        for vm in sorted(vms, key=lambda v: v.get("slot") or 0):
            if vm.get("slot") is None:
                continue
            for g in vm.get("egress") or []:
                if g.get("expires_at") and g["expires_at"] <= now:
                    continue
                lines.append(f"{self.guest_ip(vm['slot'])} {g['proto']} {g['dest']} {g['ports']}\n")
                slots.add(vm["slot"])
        path = self.cfg.egress_file
        os.makedirs(os.path.dirname(path), exist_ok=True)
        tmp = path + ".tmp"
        with open(tmp, "w") as f:
            f.write("# generated by snarkd: <guest-ip> <proto> <dest-ip> <port>[-<port>]\n" + "".join(lines))
        os.replace(tmp, path)
        self.egress_applied |= slots  # conservative until the apply below succeeds
        if not self.cfg.no_network:
            r = subprocess.run(["systemctl", "start", "--no-ask-password", "snark-egress.service"],
                               capture_output=True, text=True, timeout=60)
            if r.returncode != 0:
                self.egress_dirty = True
                raise RuntimeError((r.stderr or r.stdout).strip()[-300:] or f"exit {r.returncode}")
        self.egress_applied = slots
        self.egress_dirty = False

    # ---------- client distribution (public, no secrets) ----------
    PLATFORMS = ("linux-x86_64", "linux-aarch64", "darwin-arm64", "darwin-x86_64")
    CLIENT_BINS = ("snark", "snark-tui")
    URL_MARK = b"SNARK_URL_SLOT_7f3a9c:"
    URL_SLOT_LEN = 256
    _dist_cache = {}

    def host_name(self):
        host = self.cfg.external_host
        if not re.fullmatch(r"[A-Za-z0-9.:\[\]-]+", host):
            raise ApiError(500, "EXTERNAL_HOST has unexpected characters")
        return host

    def server_url(self):
        return f"https://{self.host_name()}:{self.cfg.port}"

    def site_url(self):
        """Where clients install from; portless unless the site listens on a non-standard port."""
        port = self.cfg.site_port
        return f"https://{self.host_name()}" + (f":{port}" if port not in (80, 443) else "")

    def client_text(self, name):
        """install.sh / snark.sh with this server's URL substituted."""
        with open(os.path.join(self.cfg.home, "client", name), "rb") as f:
            return f.read().replace(b"__SNARK_DEFAULT_URL__", self.server_url().encode())

    def client_binary(self, platform, name):
        """Prebuilt binary with this server's URL written into its URL slot (cached per file mtime).
        darwin-arm64 binaries are code-signed, so they are served unmodified (installer writes the URL)."""
        if platform not in self.PLATFORMS or name not in self.CLIENT_BINS:
            raise ApiError(404, "unknown platform/binary")
        path = os.path.join(self.cfg.home, "client", "dist", platform, name)
        try:
            mtime = os.stat(path).st_mtime
        except FileNotFoundError:
            raise ApiError(404, f"{name} for {platform} is not available on this server")
        key = (platform, name, self.server_url())
        hit = self._dist_cache.get(key)
        if hit and hit[0] == mtime:
            return hit[1]
        with open(path, "rb") as f:
            data = f.read()
        if platform != "darwin-arm64":
            idx = data.find(self.URL_MARK)
            if idx < 0 or data.find(self.URL_MARK, idx + 1) >= 0:
                raise ApiError(500, "client binary has no unique URL slot")
            url = self.server_url().encode()
            room = self.URL_SLOT_LEN - len(self.URL_MARK)
            if len(url) >= room:
                raise ApiError(500, "server URL too long for client URL slot")
            start = idx + len(self.URL_MARK)
            data = data[:start] + url + b"\0" * (room - len(url)) + data[start + room:]
        self._dist_cache[key] = (mtime, data)
        return data

    # ---------- documentation and client install site (public, no secrets) ----------
    def site_page(self, title, body, here=""):
        """service/site.html filled with this page's title, nav and body."""
        with open(os.path.join(self.cfg.home, "service", "site.html")) as f:
            shell = f.read()
        nav = f'<a href="/"{" class=on" if not here else ""}>snark</a>' \
              f'<a href="/docs"{" class=on" if here else ""}>documentation</a>'
        return shell.replace("__TITLE__", title).replace("__NAV__", nav).replace("__BODY__", body)

    def docs_index(self):
        """[(name, h1 title)] for every docs/*.md on this server."""
        d = os.path.join(self.cfg.home, "docs")
        out = []
        for name in sorted(os.listdir(d)):
            if name.endswith(".md"):
                with open(os.path.join(d, name)) as f:
                    out.append((name[:-3], md_html(f.read())[0]))
        return out

    def docs_page(self):
        lis = "".join(f'<li><a href="/{n}">{t}</a></li>' for n, t in self.docs_index())
        return self.site_page("documentation", f"<h1>Documentation</h1><ul>{lis}</ul>", "docs")

    def doc_page(self, name):
        """docs/<name>.md as a site page."""
        try:
            with open(os.path.join(self.cfg.home, "docs", name + ".md")) as f:
                title, body = md_html(f.read())
        except FileNotFoundError:
            raise ApiError(404, "no such page")
        return self.site_page(f"{title} · snark", body, name)

    def site_home(self):
        cfg = self.cfg
        cmds = "\n".join((f"curl -fsSL {self.site_url()}/install.sh | sh   # snark + snark-tui -> ~/.local/bin",
                         "snark login            # paste the admin token",
                         "snark create --name web",
                         "snark ssh web"))
        if cfg.tls_mode == "letsencrypt":
            tls = "<li>TLS: a publicly trusted certificate; clients need nothing extra</li>"
        else:
            tls = "<li>TLS: self-signed; give clients <a href=\"/cert.pem\">cert.pem</a> and make them use " \
                  "<code>curl --cacert cert.pem</code> and <code>snark --cacert cert.pem</code></li>"
        docs = "".join(f'<li><a href="/{n}">{t}</a></li>' for n, t in self.docs_index())
        return f"""
<h1>snark</h1>
<p>Debian 13 microVMs on this host, created through an HTTPS API and reached over SSH with a key pair
the service generates for each one.</p>
<h2>Install the client</h2>
<pre><code>{cmds}</code></pre>
<ul>
<li>API: <a href="{self.server_url()}">{self.server_url()}</a></li>
<li>Admin token: <code>{cfg.token_file}</code> on this host, sent as
<code>Authorization: Bearer &lt;token&gt;</code></li>
{tls}
<li>VM ssh: ports {cfg.ssh_port_base}-{cfg.ssh_port_base + cfg.slot_count - 1}</li>
</ul>
<h2>Documentation</h2>
<ul>{docs}</ul>
"""

    def console(self, vid):
        self.get(vid)
        d = self.vm_dir(vid)
        out = []
        for name in ("provision.log", "console.log"):
            try:
                with open(os.path.join(d, name), "rb") as f:
                    f.seek(0, 2)
                    size = f.tell()
                    f.seek(max(0, size - 65536))
                    out.append(f"===== {name} =====\n" + f.read().decode("utf-8", "replace"))
            except FileNotFoundError:
                pass
        return "\n".join(out)

    # ---------- background ----------
    def reconcile(self):
        """Adopt what systemd and the process table say about each VM, so that a unit someone
        started or stopped with systemctl, and a guest that powered itself off, reach snark's own
        idea of that VM within one housekeeping tick."""
        alive = self.alive_set()
        with self.lock:
            vms = list(self.vms.values())
        for vm in vms:
            if vm["status"] == "running" and vm["id"] not in alive and not self.pid_alive(vm["id"]):
                log(f"{vm['id']}: firecracker exited (guest shutdown/reboot or crash)")
                self.update(vm, status="stopped", desired="stopped")
            elif vm["status"] in ("stopped", "failed") and vm["id"] in alive:
                log(f"{vm['id']}: started outside snark")
                self.update(vm, status="running", desired="running", ready_at=time.time(), error=None)

    def housekeeping(self):
        while True:
            time.sleep(5)
            try:
                now = time.time()
                with self.lock:
                    vms = list(self.vms.values())
                self.clients.flush()
                expired = [(vm["id"], g["id"]) for vm in vms for g in vm.get("egress") or []
                           if g.get("expires_at") and now > g["expires_at"]]
                if expired or (self.egress_dirty and time.monotonic() >= self.egress_retry_at):
                    with self.egress_lock:
                        for vm in vms:
                            keep = [g for g in vm.get("egress") or [] if not g.get("expires_at") or now <= g["expires_at"]]
                            if len(keep) != len(vm.get("egress") or []):
                                self.update(vm, egress=keep)
                        try:
                            self._egress_apply_locked()
                            for vid, gid in expired:
                                log(f"{vid}: egress grant {gid} expired")
                        except Exception as e:
                            self.egress_retry_at = time.monotonic() + 60
                            log(f"egress apply failed (retrying in 60s): {e}")
                for vm in vms:
                    if vm.get("expires_at") and now > vm["expires_at"] and vm["status"] != "deleting":
                        log(f"{vm['id']}: ttl expired")
                        self.delete(vm["id"])
                self.reconcile()
            except Exception:
                log("housekeeping error: " + traceback.format_exc())


def http_base(mgr, limiter):
    """Handler methods both listeners share: responses, client distribution, rate limiting."""
    class Base(BaseHTTPRequestHandler):
        server_version = "snarkd/1.0"
        protocol_version = "HTTP/1.1"
        timeout = 120

        def log_message(self, fmt, *args):
            log(f"{self.client_address[0]} {fmt % args}")

        def send_json(self, status, obj):
            body = (json.dumps(obj, indent=2) + "\n").encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def send_text(self, status, text, ctype="text/plain; charset=utf-8"):
            body = text.encode()
            self.send_response(status)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def send_bytes(self, status, data, ctype, filename=None):
            self.send_response(status)
            self.send_header("Content-Type", ctype)
            if filename:
                self.send_header("Content-Disposition", f'attachment; filename="{filename}"')
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def send_file(self, status, path, ctype, filename=None):
            try:
                with open(path, "rb") as f:
                    return self.send_bytes(status, f.read(), ctype, filename)
            except FileNotFoundError:
                raise ApiError(404, "not available on this server")

        def too_many(self, retry_after, why):
            body = (json.dumps({"error": f"rate limited: {why}", "retry_after": retry_after}) + "\n").encode()
            self.send_response(429)
            self.send_header("Content-Type", "application/json")
            self.send_header("Retry-After", str(retry_after))
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def send_html(self, status, text):
            self.send_text(status, text, "text/html; charset=utf-8")

        def serve_client(self, parts):
            wait_s = limiter.take(self.client_address[0])
            if wait_s:
                return self.too_many(wait_s, "request rate")
            sha = lambda b: hashlib.sha256(b).hexdigest()
            if parts == ["install.sh"]:
                return self.send_bytes(200, mgr.client_text("install.sh"), "text/x-shellscript; charset=utf-8")
            if parts in (["snark.sh"], ["snark.sh.sha256"]):
                data = mgr.client_text("snark.sh")
                if parts[0].endswith(".sha256"):
                    return self.send_text(200, f"{sha(data)}  snark\n")
                return self.send_bytes(200, data, "text/x-shellscript; charset=utf-8", "snark")
            if parts in (["snark"], ["snark.sha256"]):  # shorthand: linux x86_64 cli
                parts = ["dl", "linux-x86_64", parts[0]]
            if len(parts) == 2 and parts[0] == "dl" and parts[1] in LICENSES:
                return self.send_file(200, os.path.join(mgr.cfg.home, "client", "dist", parts[1]),
                                     "text/plain; charset=utf-8")
            if parts == ["dl"]:
                idx = {}
                for p in mgr.PLATFORMS:
                    for b in mgr.CLIENT_BINS:
                        try:
                            idx.setdefault(p, {})[b] = sha(mgr.client_binary(p, b))
                        except ApiError:
                            pass
                return self.send_json(200, {"install": f"curl -fsSL {mgr.server_url()}/install.sh | sh",
                                            "platforms": idx})
            if len(parts) == 3 and parts[0] == "dl":
                plat, name = parts[1], parts[2]
                want_sha = name.endswith(".sha256")
                data = mgr.client_binary(plat, name[:-7] if want_sha else name)
                if want_sha:
                    return self.send_text(200, f"{sha(data)}  {name[:-7]}\n")
                return self.send_bytes(200, data, "application/octet-stream", name)
            raise ApiError(404, "not found")

        def do_GET(self):
            self.dispatch("GET")

        def do_POST(self):
            self.dispatch("POST")

        def do_DELETE(self):
            self.dispatch("DELETE")
    return Base


def make_handler(mgr, expected_auth, limiter):
    Base = http_base(mgr, limiter)

    class Handler(Base):
        def principal(self):
            """ADMIN, {"role": "client", "client": {...}}, or None (invalid token)."""
            got = self.headers.get("Authorization", "")
            if hmac.compare_digest(got.encode(), expected_auth.encode()):
                return ADMIN
            if got[:7].lower() == "bearer " and got[7:].startswith("snarkc_"):
                c = mgr.clients.lookup(got[7:].strip(), self.client_address[0])
                if c:
                    return {"role": "client", "client": Clients.public(c)}
            return None

        def require_admin(self, who):
            if who["role"] != "admin":
                raise ApiError(403, "this needs the admin token")

        def body(self):
            n = int(self.headers.get("Content-Length") or 0)
            if n > 65536:
                raise ApiError(413, "body too large")
            raw = self.rfile.read(n) if n else b""
            if not raw.strip():
                return {}
            try:
                return json.loads(raw)
            except ValueError:
                raise ApiError(400, "invalid JSON")

        def dispatch(self, method):
            u = urlparse(self.path)
            q = parse_qs(u.query)
            parts = [p for p in u.path.split("/") if p]
            try:
                wait = float(q.get("wait", ["0"])[0])
            except ValueError:
                wait = 0
            try:
                if parts == ["healthz"] and method == "GET":
                    return self.send_json(200, {"ok": True})
                if method == "GET" and parts and parts[0] in CLIENT_ROUTES:
                    return self.serve_client(parts)
                ip = self.client_address[0]
                who = self.principal()
                if who is None:
                    wait_s = limiter.blocked_for_failures(ip)
                    if wait_s:
                        return self.too_many(wait_s, "too many failed authentication attempts")
                    limiter.record_failure(ip)
                    log(f"auth failure from {ip}")
                    time.sleep(0.25)
                    return self.send_json(401, {"error": "unauthorized"})
                wait_s = limiter.take(ip)
                if wait_s:
                    return self.too_many(wait_s, "request rate")
                if parts[:1] != ["v1"]:
                    raise ApiError(404, "not found")
                parts = parts[1:]
                if parts == ["images"] and method == "GET":
                    return self.send_json(200, {"images": mgr.images(), "default": mgr.cfg.default_image})
                if parts == ["whoami"] and method == "GET":
                    return self.send_json(200, who)
                if parts[:1] == ["clients"]:
                    self.require_admin(who)
                    if parts == ["clients"] and method == "GET":
                        return self.send_json(200, mgr.client_list())
                    if parts == ["clients"] and method == "POST":
                        b = self.body()
                        if not isinstance(b, dict) or set(b) - {"name", "replace"}:
                            raise ApiError(400, 'body: {"name": ..., "replace": false}')
                        c, token = mgr.clients.add(b.get("name"), bool(b.get("replace")))
                        replaced = bool(c.get("rotated_at")) and bool(b.get("replace"))
                        log(f"client {c['id']} ({c['name']}) {'token replaced' if replaced else 'registered'}")
                        return self.send_json(200 if replaced else 201,
                                              {"client": Clients.public(c), "token": token, "replaced": replaced})
                    if len(parts) == 2 and method == "DELETE":
                        return self.send_json(200, mgr.remove_client(parts[1], q.get("delete_vms", ["0"])[0] == "1"))
                    raise ApiError(404, "not found")
                if parts == ["vms"] and method == "GET":
                    return self.send_json(200, {"vms": mgr.visible(who)})
                if parts == ["vms"] and method == "POST":
                    vm = mgr.create(self.body(), None if who["role"] == "admin" else who["client"]["id"])
                    if wait > 0:
                        vm = mgr.wait_for(vm["id"], wait, lambda v: v["status"] not in TRANSITIONAL)
                        if vm and vm["status"] == "running":
                            return self.send_json(201, {"vm": mgr.public(vm), "credentials": mgr.credentials(vm["id"])})
                        if vm and vm["status"] == "failed":
                            return self.send_json(500, {"vm": mgr.public(vm), "error": vm.get("error")})
                    return self.send_json(202, {"vm": mgr.public(vm)})
                if len(parts) >= 2 and parts[0] == "vms":
                    vid = parts[1]
                    if not ID_RE.match(vid):
                        raise ApiError(404, "no such vm")
                    rest = parts[2:]
                    mgr.get_for(vid, who)  # 404 for VMs of other clients
                    if rest == ["owner"] and method == "POST":
                        self.require_admin(who)
                        b = self.body()
                        if not isinstance(b, dict) or set(b) != {"client"}:
                            raise ApiError(400, 'body: {"client": <id|name|null>}')
                        return self.send_json(200, {"vm": mgr.public(mgr.transfer(vid, b["client"]))})
                    if rest == [] and method == "GET":
                        mgr.get(vid)
                        vm = mgr.wait_for(vid, wait, lambda v: v["status"] not in TRANSITIONAL) if wait > 0 else mgr.get(vid)
                        if vm is None:
                            raise ApiError(404, "no such vm (deleted)")
                        return self.send_json(200, {"vm": mgr.public(vm)})
                    if rest == [] and method == "DELETE":
                        return self.send_json(202, {"vm": mgr.public(mgr.delete(vid))})
                    if rest == ["credentials"] and method == "GET":
                        mgr.get(vid)
                        if wait > 0:
                            mgr.wait_for(vid, wait, lambda v: v["status"] not in TRANSITIONAL)
                        return self.send_json(200, mgr.credentials(vid))
                    if rest == ["console"] and method == "GET":
                        return self.send_text(200, mgr.console(vid))
                    if rest == ["egress"] and method == "GET":
                        return self.send_json(200, mgr.egress_info(mgr.get(vid)))
                    if rest == ["egress"] and method == "POST":
                        grant, created = mgr.egress_add(vid, self.body())
                        return self.send_json(201 if created else 200,
                                              {"grant": grant, **mgr.egress_info(mgr.get(vid))})
                    if rest[:1] == ["egress"] and method == "DELETE" and len(rest) <= 2:
                        if len(rest) == 2 and not GRANT_ID_RE.match(rest[1]):
                            raise ApiError(404, "no such grant")
                        mgr.egress_revoke(vid, rest[1] if len(rest) == 2 else None)
                        return self.send_json(200, mgr.egress_info(mgr.get(vid)))
                    if rest == ["environment"] and method == "POST":
                        return self.send_json(200, {"vm": mgr.public(mgr.env_update(vid, self.body()))})
                    if rest == ["start"] and method == "POST":
                        return self.send_json(202, {"vm": mgr.public(mgr.start(vid))})
                    if rest == ["stop"] and method == "POST":
                        return self.send_json(202, {"vm": mgr.public(mgr.stop(vid))})
                raise ApiError(404, "not found")
            except ApiError as e:
                return self.send_json(e.status, {"error": e.message})
            except (BrokenPipeError, ConnectionResetError):
                pass
            except Exception as e:
                log("handler error: " + traceback.format_exc())
                return self.send_json(500, {"error": f"internal error: {e}"})

    return Handler


def make_site_handler(mgr, limiter):
    """Public site: documentation, install commands and the client binaries, no authentication."""
    Base = http_base(mgr, limiter)

    class Site(Base):
        def dispatch(self, method):
            parts = [p for p in urlparse(self.path).path.split("/") if p]
            try:
                if method != "GET":
                    raise ApiError(405, "use GET")
                if not parts:
                    return self.send_html(200, mgr.site_page("snark", mgr.site_home()))
                if parts[0] == "docs":
                    if len(parts) == 1:
                        return self.send_html(200, mgr.docs_page())
                    if len(parts) == 2 and DOCS_RE.match(parts[1]):
                        return self.send_html(200, mgr.doc_page(parts[1]))
                    raise ApiError(404, "no such page")
                if parts == ["cert.pem"]:
                    return self.send_file(200, mgr.cfg.tls_cert, "application/x-pem-file", "cert.pem")
                if parts[0] in CLIENT_ROUTES:
                    return self.serve_client(parts)
                raise ApiError(404, "not found")
            except ApiError as e:
                return self.send_text(e.status, e.message)
            except Exception:
                log("site handler error: " + traceback.format_exc())
                return self.send_text(500, "internal error")

    return Site


def make_server(cfg, addr, handler, limiter):
    """HTTP(S) server bounded by the limiter's connection caps; returns (server, tls context)."""
    class Server(ThreadingHTTPServer):
        daemon_threads = True
        allow_reuse_address = True
        request_queue_size = 128

        def process_request(self, request, client_address):
            if not limiter.conn_open(client_address[0]):
                self.shutdown_request(request)  # over connection cap: drop before spawning a thread
                return
            super().process_request(request, client_address)

        def process_request_thread(self, request, client_address):
            try:
                super().process_request_thread(request, client_address)
            finally:
                limiter.conn_close(client_address[0])

    srv = Server(addr, handler)
    if not (cfg.tls_cert and cfg.tls_key and os.path.exists(cfg.tls_cert)):
        return srv, None
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_cert_chain(cfg.tls_cert, cfg.tls_key)
    # handshake happens lazily in the per-connection thread, not in the accept loop
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True, do_handshake_on_connect=False)
    return srv, ctx


def main():
    cfg = Config(os.environ.get("SNARK_CONF", "/etc/snark/snark.conf"))
    with open(cfg.token_file) as f:
        token = f.read().strip()
    if len(token) < 32:
        sys.exit("api token too short (need >= 32 chars; generate with: openssl rand -hex 32)")
    expected = token if token.lower().startswith("bearer ") else f"Bearer {token}"

    mgr = Manager(cfg)
    mgr.load()
    threading.Thread(target=mgr.housekeeping, daemon=True).start()

    limiter = RateLimiter(cfg)

    srv, api_ctx = make_server(cfg, (cfg.listen, cfg.port), make_handler(mgr, expected, limiter), limiter)
    site_ctx = None
    if cfg.site_port:
        site, site_ctx = make_server(cfg, (cfg.listen, cfg.site_port),
                                      make_site_handler(mgr, limiter), limiter)
        threading.Thread(target=site.serve_forever, daemon=True).start()

    def prune_loop():
        while True:
            time.sleep(60)
            limiter.prune()
    threading.Thread(target=prune_loop, daemon=True).start()

    scheme = "http"
    contexts = [c for c in (api_ctx, site_ctx) if c]
    if contexts:
        scheme = "https"

        def reload_cert(*_):
            # new connections pick up the reloaded chain; used by the ACME renewal hook
            try:
                for ctx in contexts:
                    ctx.load_cert_chain(cfg.tls_cert, cfg.tls_key)
                log("SIGHUP: reloaded TLS certificate")
            except Exception as e:
                log(f"SIGHUP: TLS reload failed, keeping old cert: {e}")
        signal.signal(signal.SIGHUP, reload_cert)
    else:
        log("WARNING: TLS disabled - tokens and private keys travel in cleartext")
    signal.signal(signal.SIGTERM, lambda *a: (log("SIGTERM, exiting (VMs keep running)"), os._exit(0)))
    log(f"snarkd listening on {scheme}://{cfg.listen}:{cfg.port} ({len(mgr.images())} images, {cfg.slot_count} slots)")
    if cfg.site_port:
        log(f"snarkd site on {scheme}://{cfg.listen}:{cfg.site_port} (documentation, client install)")
    srv.serve_forever()


if __name__ == "__main__":
    main()
