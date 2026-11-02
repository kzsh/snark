// SPDX-License-Identifier: Apache-2.0
//! Data collection from the server's own files: microvm.conf, VM state dirs, /proc, /sys, systemd.

use fcvm_core::Vm;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

// ---- server config --------------------------------------------------------------------------
#[derive(Clone, Debug, Default)]
pub struct ServerConf {
    map: HashMap<String, String>,
}

impl ServerConf {
    /// Parses the shell-style KEY=VALUE file (inline comments allowed, last assignment wins).
    pub fn load(path: &Path) -> std::io::Result<ServerConf> {
        let mut map = HashMap::new();
        for line in fs::read_to_string(path)?.lines() {
            let line = line.trim();
            if line.starts_with('#') || !line.contains('=') {
                continue;
            }
            let (k, v) = line.split_once('=').unwrap();
            let v = match v.find(" #").or_else(|| v.find("\t#")) {
                Some(i) => &v[..i],
                None => v,
            };
            map.insert(
                k.trim().to_string(),
                v.trim().trim_matches(|c| c == '"' || c == '\'').to_string(),
            );
        }
        Ok(ServerConf { map })
    }
    pub fn get(&self, k: &str, default: &str) -> String {
        self.map
            .get(k)
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }
    pub fn num(&self, k: &str, default: u64) -> u64 {
        self.map
            .get(k)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }
    pub fn state_dir(&self) -> PathBuf {
        PathBuf::from(self.get("STATE_DIR", "/var/lib/microvm"))
    }
}

// ---- snapshot types -------------------------------------------------------------------------
#[derive(Clone, Debug, Default)]
pub struct VmRow {
    pub vm: Option<Vm>,
    pub id: String,
    pub pid: Option<u32>,
    pub uid: Option<u32>,
    pub cpu_pct: f64,
    pub rss_kb: u64,
    pub threads: u32,
    pub proc_uptime_s: Option<u64>,
    pub disk_used: u64,
    pub disk_size: u64,
    pub rootfs: Option<PathBuf>,
    pub net_rx_bps: f64, // guest -> host (tap rx)
    pub net_tx_bps: f64, // host -> guest (tap tx)
    pub net_rx_total: u64,
    pub net_tx_total: u64,
    pub ssh_conns: Option<u32>,
    pub unit: Option<String>,
    pub guest_ip: Option<String>,
    pub host_port: Option<u16>,
    pub orphan: bool, // firecracker running with no state dir
}

#[derive(Clone, Debug, Default)]
pub struct Service {
    pub name: String,
    pub state: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub cpu_pct: f64,
    pub cores: Vec<f64>,
    pub mem_total_kb: u64,
    pub mem_avail_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
    pub load: (f64, f64, f64),
    pub uptime_s: u64,
    pub disk_total: u64,
    pub disk_avail: u64,
    pub ifaces: Vec<(String, f64, f64)>, // name, rx B/s, tx B/s
    pub vms: Vec<VmRow>,
    pub services: Vec<Service>,
    pub api: Option<Result<u128, String>>,   // latency ms
    pub cert: Option<(String, i64, String)>, // subject CN, days left, issuer CN
    pub certbot_next: Option<String>,
    pub slots_used: usize,
    pub slot_count: u64,
    pub mem_committed_mib: u64,
    pub mem_budget_mib: u64,
    pub auth_fail_1h: Option<usize>,
    pub http429_1h: Option<usize>,
    pub notes: Vec<String>,
}

// ---- collector ------------------------------------------------------------------------------
pub struct Collector {
    pub conf: ServerConf,
    clk_tck: f64,
    prev_at: Option<Instant>,
    prev_cpu: Vec<(u64, u64)>,
    prev_proc: HashMap<u32, u64>,
    prev_net: HashMap<String, (u64, u64)>,
    prev_tap: HashMap<String, (u64, u64)>,
    slow_at: Option<Instant>,
    slow: SlowInfo,
    boot_time: u64,
}

#[derive(Clone, Default)]
struct SlowInfo {
    services: Vec<Service>,
    api: Option<Result<u128, String>>,
    cert: Option<(String, i64, String)>,
    certbot_next: Option<String>,
    auth_fail_1h: Option<usize>,
    http429_1h: Option<usize>,
}

impl Collector {
    pub fn new(conf: ServerConf) -> Self {
        let clk = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let boot_time = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("btime "))
                    .and_then(|l| l[6..].trim().parse().ok())
            })
            .unwrap_or(0);
        Collector {
            conf,
            clk_tck: if clk > 0 { clk as f64 } else { 100.0 },
            prev_at: None,
            prev_cpu: vec![],
            prev_proc: HashMap::new(),
            prev_net: HashMap::new(),
            prev_tap: HashMap::new(),
            slow_at: None,
            slow: SlowInfo::default(),
            boot_time,
        }
    }

    pub fn sample(&mut self) -> Snapshot {
        let now = Instant::now();
        let dt = self
            .prev_at
            .map(|p| now.duration_since(p).as_secs_f64())
            .unwrap_or(0.0);
        self.prev_at = Some(now);
        let mut s = Snapshot {
            slot_count: self.conf.num("SLOT_COUNT", 64),
            ..Default::default()
        };

        // CPU
        let cpu = read_cpu();
        let pct = |cur: (u64, u64), prev: Option<&(u64, u64)>| -> f64 {
            match prev {
                Some(p) if cur.0 > p.0 => {
                    100.0 * (1.0 - (cur.1.saturating_sub(p.1)) as f64 / (cur.0 - p.0) as f64)
                }
                _ => 0.0,
            }
        };
        if !cpu.is_empty() {
            s.cpu_pct = pct(cpu[0], self.prev_cpu.first());
            s.cores = cpu[1..]
                .iter()
                .enumerate()
                .map(|(i, c)| pct(*c, self.prev_cpu.get(i + 1)))
                .collect();
        }
        self.prev_cpu = cpu;

        // memory / load / uptime / disk
        let mi = read_kv_kb("/proc/meminfo");
        s.mem_total_kb = mi.get("MemTotal").copied().unwrap_or(0);
        s.mem_avail_kb = mi.get("MemAvailable").copied().unwrap_or(0);
        s.swap_total_kb = mi.get("SwapTotal").copied().unwrap_or(0);
        s.swap_free_kb = mi.get("SwapFree").copied().unwrap_or(0);
        if let Ok(l) = fs::read_to_string("/proc/loadavg") {
            let v: Vec<f64> = l
                .split_whitespace()
                .take(3)
                .filter_map(|x| x.parse().ok())
                .collect();
            if v.len() == 3 {
                s.load = (v[0], v[1], v[2]);
            }
        }
        s.uptime_s = fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|u| {
                u.split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<f64>().ok())
            })
            .unwrap_or(0.0) as u64;
        let state_dir = self.conf.state_dir();
        if let Some((t, a)) = statvfs(&state_dir) {
            s.disk_total = t;
            s.disk_avail = a;
        }

        // network interfaces (default-route iface + bridge)
        let bridge = self.conf.get("BRIDGE", "fcbr0");
        let net = read_net_dev();
        let mut wanted: Vec<String> = default_ifaces();
        wanted.push(bridge.clone());
        wanted.dedup();
        for name in wanted {
            if let Some(&(rx, tx)) = net.get(&name) {
                let (rr, tr) = match self.prev_net.get(&name) {
                    Some(&(prx, ptx)) if dt > 0.0 => (
                        rx.saturating_sub(prx) as f64 / dt,
                        tx.saturating_sub(ptx) as f64 / dt,
                    ),
                    _ => (0.0, 0.0),
                };
                s.ifaces.push((name.clone(), rr, tr));
            }
        }
        self.prev_net = net;

        // VMs
        let procs = scan_firecracker();
        let conntrack = read_conntrack_ssh();
        let units = list_vm_units();
        let jailer = self.conf.get("USE_JAILER", "0") == "1";
        let prefix = self.conf.get("SUBNET_PREFIX", "172.30.0");
        let ip_off = self.conf.num("SLOT_IP_OFFSET", 10);
        let port_base = self.conf.num("SSH_PORT_BASE", 22000);
        let mut seen = std::collections::HashSet::new();
        let mut new_prev_proc = HashMap::new();
        let mut new_prev_tap = HashMap::new();
        let vms_dir = state_dir.join("vms");
        let mut entries: Vec<_> = fs::read_dir(&vms_dir)
            .map(|rd| rd.flatten().collect())
            .unwrap_or_default();
        entries.sort_by_key(|e| e.file_name());
        if entries.is_empty() && fs::read_dir(&vms_dir).is_err() {
            s.notes
                .push(format!("cannot read {} (run with sudo)", vms_dir.display()));
        }
        // client id -> name, for the owner column (clients.json is written by fcvmd)
        let client_names: HashMap<String, String> =
            fs::read_to_string(state_dir.join("clients.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v.get("clients").and_then(|c| c.as_array()).cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|c| {
                    Some((
                        c.get("id")?.as_str()?.to_string(),
                        c.get("name")?.as_str()?.to_string(),
                    ))
                })
                .collect();
        for e in entries {
            let id = e.file_name().to_string_lossy().to_string();
            if !fcvm_core::is_vm_id(&id) {
                continue;
            }
            let vm: Option<Vm> = fs::read_to_string(e.path().join("state.json"))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .map(|mut v: Vm| {
                    v.owner_name = Some(match &v.owner {
                        None => "admin".into(),
                        Some(o) => client_names
                            .get(o)
                            .cloned()
                            .unwrap_or_else(|| format!("{o} (removed)")),
                    });
                    v
                });
            let mut row = VmRow {
                id: id.clone(),
                ..Default::default()
            };
            if let Some(v) = &vm {
                if let Some(slot) = v.slot {
                    row.guest_ip = Some(format!("{prefix}.{}", ip_off + slot as u64));
                    row.host_port = Some((port_base + slot as u64) as u16);
                    let tap = format!("fctap{slot}");
                    if let Some((rx, tx)) = tap_bytes(&tap) {
                        row.net_rx_total = rx;
                        row.net_tx_total = tx;
                        if let Some(&(prx, ptx)) = self.prev_tap.get(&id) {
                            if dt > 0.0 {
                                row.net_rx_bps = rx.saturating_sub(prx) as f64 / dt;
                                row.net_tx_bps = tx.saturating_sub(ptx) as f64 / dt;
                            }
                        }
                        new_prev_tap.insert(id.clone(), (rx, tx));
                    }
                    if let (Some(ct), Some(ip)) = (&conntrack, &row.guest_ip) {
                        row.ssh_conns = Some(*ct.get(ip).unwrap_or(&0));
                    }
                }
            }
            let rootfs = if jailer {
                state_dir
                    .join("jail/firecracker")
                    .join(&id)
                    .join("root/rootfs.ext4")
            } else {
                e.path().join("rootfs.ext4")
            };
            if let Ok(md) = fs::metadata(&rootfs) {
                row.disk_size = md.len();
                row.disk_used = md.blocks() * 512;
                row.rootfs = Some(rootfs);
            }
            row.unit = units.get(&id).cloned();
            if let Some(p) = procs.get(&id) {
                fill_proc(
                    &mut row,
                    p,
                    dt,
                    self.clk_tck,
                    self.boot_time,
                    &self.prev_proc,
                    &mut new_prev_proc,
                );
            }
            seen.insert(id);
            row.vm = vm;
            s.vms.push(row);
        }
        // firecracker processes without a state dir (leaks)
        for (id, p) in &procs {
            if !seen.contains(id) {
                let mut row = VmRow {
                    id: id.clone(),
                    orphan: true,
                    unit: units.get(id).cloned(),
                    ..Default::default()
                };
                fill_proc(
                    &mut row,
                    p,
                    dt,
                    self.clk_tck,
                    self.boot_time,
                    &self.prev_proc,
                    &mut new_prev_proc,
                );
                s.vms.push(row);
            }
        }
        s.vms.sort_by(|a, b| {
            let ka = (
                a.orphan,
                a.vm.as_ref().and_then(|v| v.created_at).unwrap_or(f64::MAX),
            );
            let kb = (
                b.orphan,
                b.vm.as_ref().and_then(|v| v.created_at).unwrap_or(f64::MAX),
            );
            ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
        });
        self.prev_proc = new_prev_proc;
        self.prev_tap = new_prev_tap;
        s.slots_used = s
            .vms
            .iter()
            .filter(|r| r.vm.as_ref().and_then(|v| v.slot).is_some())
            .count();
        s.mem_committed_mib = s
            .vms
            .iter()
            .filter_map(|r| r.vm.as_ref())
            .map(|v| v.mem_mib as u64)
            .sum();
        s.mem_budget_mib = self.conf.num("MAX_TOTAL_MEM_MIB", 0);

        // slow-changing info every 10s
        if self
            .slow_at
            .map(|t| t.elapsed() > Duration::from_secs(10))
            .unwrap_or(true)
        {
            self.slow_at = Some(Instant::now());
            self.slow = self.slow_info();
        }
        s.services = self.slow.services.clone();
        s.api = self.slow.api.clone();
        s.cert = self.slow.cert.clone();
        s.certbot_next = self.slow.certbot_next.clone();
        s.auth_fail_1h = self.slow.auth_fail_1h;
        s.http429_1h = self.slow.http429_1h;
        s
    }

    fn slow_info(&self) -> SlowInfo {
        let mut si = SlowInfo::default();
        for unit in ["fcvmd.service", "microvm-net.service", "certbot.timer"] {
            let out = cmd_out(
                "systemctl",
                &[
                    "show",
                    unit,
                    "-p",
                    "ActiveState,SubState,ActiveEnterTimestamp,NRestarts",
                ],
            );
            let kv: HashMap<&str, &str> = out.lines().filter_map(|l| l.split_once('=')).collect();
            let state = kv.get("ActiveState").copied().unwrap_or("?").to_string();
            let mut detail = kv.get("SubState").copied().unwrap_or("").to_string();
            if let Some(n) = kv.get("NRestarts").filter(|n| **n != "0") {
                detail += &format!(", {n} restarts");
            }
            si.services.push(Service {
                name: unit.trim_end_matches(".service").to_string(),
                state,
                detail,
            });
        }
        let next = cmd_out(
            "systemctl",
            &[
                "show",
                "certbot.timer",
                "-p",
                "NextElapseUSecRealtime",
                "--value",
            ],
        );
        si.certbot_next = Some(next.trim().to_string()).filter(|s| !s.is_empty() && s != "n/a");

        // API liveness (local, TLS not verified: loopback health probe only)
        let port = self.conf.num("API_PORT", 8443);
        let cfg = fcvm_core::Config {
            url: format!("https://127.0.0.1:{port}"),
            token: String::new(),
            cacert: None,
            insecure: true,
            url_source: String::new(),
            token_source: String::new(),
        };
        let t0 = Instant::now();
        si.api = Some(
            fcvm_core::Api::new(cfg)
                .and_then(|a| a.health())
                .map(|_| t0.elapsed().as_millis())
                .map_err(|e| e.message),
        );

        // certificate
        let cert = self.conf.get("TLS_CERT", "/etc/microvm/tls/cert.pem");
        let out = cmd_out(
            "openssl",
            &[
                "x509",
                "-in",
                &cert,
                "-noout",
                "-enddate",
                "-subject",
                "-issuer",
                "-nameopt",
                "multiline",
            ],
        );
        let end = out
            .lines()
            .find_map(|l| l.strip_prefix("notAfter="))
            .and_then(parse_openssl_date);
        let cn = |section: &str| -> String {
            let mut in_sec = false;
            for l in out.lines() {
                if l.starts_with(section) {
                    in_sec = true;
                    continue;
                }
                if in_sec {
                    if !l.starts_with(' ') {
                        break;
                    }
                    if let Some(v) = l.trim().strip_prefix("commonName") {
                        return v.trim_start_matches([' ', '=']).trim().to_string();
                    }
                }
            }
            String::new()
        };
        if let Some(end) = end {
            let days = (end - fcvm_core::now() as i64) / 86400;
            si.cert = Some((cn("subject="), days, cn("issuer=")));
        }

        // auth failures / 429s in the last hour (needs root or adm for the journal)
        let j = Command::new("journalctl")
            .args([
                "-u",
                "fcvmd",
                "--since",
                "-1h",
                "-o",
                "cat",
                "--no-pager",
                "-q",
            ])
            .output();
        if let Ok(o) = j {
            if o.status.success() {
                let t = String::from_utf8_lossy(&o.stdout);
                si.auth_fail_1h = Some(t.lines().filter(|l| l.contains("auth failure")).count());
                si.http429_1h = Some(t.lines().filter(|l| l.contains("\" 429 ")).count());
            }
        }
        si
    }
}

struct ProcStat {
    pid: u32,
    uid: u32,
    ticks: u64,
    start_ticks: u64,
    rss_kb: u64,
    threads: u32,
}

fn fill_proc(
    row: &mut VmRow,
    p: &ProcStat,
    dt: f64,
    clk: f64,
    boot_time: u64,
    prev: &HashMap<u32, u64>,
    next: &mut HashMap<u32, u64>,
) {
    row.pid = Some(p.pid);
    row.uid = Some(p.uid);
    row.rss_kb = p.rss_kb;
    row.threads = p.threads;
    if let Some(&pt) = prev.get(&p.pid) {
        if dt > 0.0 {
            row.cpu_pct = 100.0 * (p.ticks.saturating_sub(pt)) as f64 / clk / dt;
        }
    }
    next.insert(p.pid, p.ticks);
    let started = boot_time + (p.start_ticks as f64 / clk) as u64;
    row.proc_uptime_s = Some(fcvm_core::now().saturating_sub(started));
}

// ---- /proc helpers --------------------------------------------------------------------------
fn read_cpu() -> Vec<(u64, u64)> {
    let Ok(s) = fs::read_to_string("/proc/stat") else {
        return vec![];
    };
    s.lines()
        .filter(|l| l.starts_with("cpu"))
        .map(|l| {
            let v: Vec<u64> = l
                .split_whitespace()
                .skip(1)
                .filter_map(|x| x.parse().ok())
                .collect();
            let total: u64 = v.iter().take(8).sum();
            let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
            (total, idle)
        })
        .collect()
}

fn read_kv_kb(path: &str) -> HashMap<String, u64> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.to_string(), v.split_whitespace().next()?.parse().ok()?))
        })
        .collect()
}

fn read_net_dev() -> HashMap<String, (u64, u64)> {
    fs::read_to_string("/proc/net/dev")
        .unwrap_or_default()
        .lines()
        .skip(2)
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let v: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            Some((name.trim().to_string(), (*v.first()?, *v.get(8)?)))
        })
        .collect()
}

/// Interfaces carrying default routes (from /proc/net/route).
fn default_ifaces() -> Vec<String> {
    let mut v: Vec<String> = fs::read_to_string("/proc/net/route")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() > 2 && f[1] == "00000000").then(|| f[0].to_string())
        })
        .collect();
    v.dedup();
    v
}

fn tap_bytes(tap: &str) -> Option<(u64, u64)> {
    let r = |f: &str| {
        fs::read_to_string(format!("/sys/class/net/{tap}/statistics/{f}"))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    Some((r("rx_bytes")?, r("tx_bytes")?))
}

fn statvfs(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((
        st.f_blocks as u64 * st.f_frsize as u64,
        st.f_bavail as u64 * st.f_frsize as u64,
    ))
}

/// All firecracker processes (jailed or not), keyed by their `--id`.
fn scan_firecracker() -> HashMap<String, ProcStat> {
    let mut out = HashMap::new();
    let Ok(rd) = fs::read_dir("/proc") else {
        return out;
    };
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(cmd) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let argv: Vec<String> = cmd
            .split(|b| *b == 0)
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect();
        if !argv
            .first()
            .map(|a| a.rsplit('/').next() == Some("firecracker"))
            .unwrap_or(false)
        {
            continue;
        }
        let Some(id) = argv
            .iter()
            .position(|a| a == "--id")
            .and_then(|i| argv.get(i + 1))
            .cloned()
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // fields after the ")" of comm: state(3) ... utime(14) stime(15) ... threads(20) ... starttime(22)
        let after = stat.rsplit_once(')').map(|x| x.1).unwrap_or("");
        let f: Vec<&str> = after.split_whitespace().collect();
        let n = |i: usize| {
            f.get(i - 3)
                .and_then(|x| x.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let field = |k: &str| {
            status
                .lines()
                .find(|l| l.starts_with(k))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|x| x.parse::<u64>().ok())
        };
        out.insert(
            id,
            ProcStat {
                pid,
                uid: field("Uid:").unwrap_or(0) as u32,
                ticks: n(14) + n(15),
                start_ticks: n(22),
                rss_kb: field("VmRSS:").unwrap_or(0),
                threads: n(20) as u32,
            },
        );
    }
    out
}

/// ESTABLISHED tcp/22 connections per guest IP, if the conntrack table is readable.
fn read_conntrack_ssh() -> Option<HashMap<String, u32>> {
    let t = fs::read_to_string("/proc/net/nf_conntrack").ok()?;
    let mut m = HashMap::new();
    for l in t.lines() {
        if !l.contains(" tcp ") || !l.contains("ESTABLISHED") {
            continue;
        }
        // reply direction src= is the real (post-DNAT) destination
        let srcs: Vec<&str> = l
            .split_whitespace()
            .filter_map(|w| w.strip_prefix("src="))
            .collect();
        let sports: Vec<&str> = l
            .split_whitespace()
            .filter_map(|w| w.strip_prefix("sport="))
            .collect();
        if srcs.len() >= 2 && sports.get(1) == Some(&"22") {
            *m.entry(srcs[1].to_string()).or_insert(0) += 1;
        }
    }
    Some(m)
}

fn list_vm_units() -> HashMap<String, String> {
    cmd_out(
        "systemctl",
        &[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "microvm@vm-*.service",
        ],
    )
    .lines()
    .filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let id = f
            .first()?
            .strip_prefix("microvm@")?
            .strip_suffix(".service")?;
        Some((id.to_string(), format!("{}/{}", f.get(2)?, f.get(3)?)))
    })
    .collect()
}

pub fn cmd_out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

/// "Jan 30 17:39:52 2027 GMT" -> unix seconds
fn parse_openssl_date(s: &str) -> Option<i64> {
    let f: Vec<&str> = s.split_whitespace().collect();
    let m0 = *f.first()?;
    let mon = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == m0)? as i64
        + 1;
    let day: i64 = f.get(1)?.parse().ok()?;
    let hms: Vec<i64> = f
        .get(2)?
        .split(':')
        .filter_map(|x| x.parse().ok())
        .collect();
    let year: i64 = f.get(3)?.parse().ok()?;
    // days from civil (Howard Hinnant)
    let y = if mon <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mon + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hms.first()? * 3600 + hms.get(1)? * 60 + hms.get(2)?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn openssl_date() {
        assert_eq!(
            super::parse_openssl_date("Jan 30 17:39:52 2027 GMT"),
            Some(1801330792)
        );
    }
}
