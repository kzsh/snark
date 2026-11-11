// SPDX-License-Identifier: Apache-2.0
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A VM record as returned by the API. The VM *is* the job: its `status` tracks provisioning.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Vm {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub status: String,
    #[serde(default)]
    pub desired: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub vcpus: u32,
    #[serde(default)]
    pub mem_mib: u32,
    #[serde(default)]
    pub disk_gib: u32,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub slot: Option<u32>,
    #[serde(default)]
    pub created_at: Option<f64>,
    #[serde(default)]
    pub ready_at: Option<f64>,
    #[serde(default)]
    pub expires_at: Option<f64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub boot_seconds: Option<f64>,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub guest_ip: Option<String>,
    #[serde(default)]
    pub credentials_ready: bool,
    /// Client id that owns the VM (None = created with the admin token).
    #[serde(default)]
    pub owner: Option<String>,
    /// Owner's client name, "admin", or "<id> (removed)".
    #[serde(default)]
    pub owner_name: Option<String>,
    /// LAN egress grants (see [`EgressGrant`]). `null` in older state files.
    #[serde(default, deserialize_with = "null_as_default")]
    pub egress: Vec<EgressGrant>,
}

fn null_as_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

pub const TRANSITIONAL: &[&str] = &["queued", "provisioning", "starting", "stopping", "deleting"];

impl Vm {
    pub fn is_transitional(&self) -> bool {
        TRANSITIONAL.contains(&self.status.as_str())
    }
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("")
    }
    pub fn ssh_endpoint(&self) -> Option<String> {
        Some(format!("{}:{}", self.ssh_host.as_deref()?, self.ssh_port?))
    }
    /// Seconds since creation.
    pub fn age_secs(&self) -> Option<u64> {
        Some(now().saturating_sub(self.created_at? as u64))
    }
    /// Seconds until TTL expiry (None = no TTL).
    pub fn expires_in_secs(&self) -> Option<i64> {
        Some(self.expires_at? as i64 - now() as i64)
    }
}

/// Permission for one VM to connect to one private (LAN) address and port (range).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct EgressGrant {
    pub id: String,
    pub proto: String,
    pub dest: String,
    /// "445" or "8000-8100"
    pub ports: String,
    #[serde(default)]
    pub created_at: Option<f64>,
    #[serde(default)]
    pub expires_at: Option<f64>,
    #[serde(default)]
    pub note: String,
}

impl EgressGrant {
    /// "10.0.0.5:445/tcp"
    pub fn target(&self) -> String {
        format!("{}:{}/{}", self.dest, self.ports, self.proto)
    }
    pub fn expires_in_secs(&self) -> Option<i64> {
        Some(self.expires_at? as i64 - now() as i64)
    }
}

/// `GET /v1/vms/{id}/egress`
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct EgressInfo {
    pub vm_id: String,
    #[serde(default)]
    pub guest_ip: Option<String>,
    #[serde(default)]
    pub grants: Vec<EgressGrant>,
    /// {"internet": "open", "private": "grants" | "open"}
    #[serde(default)]
    pub policy: std::collections::BTreeMap<String, String>,
    /// Networks grants may point into, e.g. ["10.0.0.0/24"]
    #[serde(default)]
    pub grantable: Vec<String>,
    #[serde(default)]
    pub max_grants: u32,
}

/// Body of `POST /v1/vms/{id}/egress`.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct GrantRequest {
    pub dest: String,
    pub ports: String,
    pub proto: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl GrantRequest {
    /// Parse "IP:PORT[-PORT][/tcp|/udp]" (protocol defaults to tcp). Range and address checks
    /// beyond the syntax are done by the server.
    pub fn parse(spec: &str) -> std::result::Result<GrantRequest, String> {
        let spec = spec.trim();
        let (rest, proto) = match spec.rsplit_once('/') {
            Some((r, p)) => (r, p.to_ascii_lowercase()),
            None => (spec, "tcp".to_string()),
        };
        if proto != "tcp" && proto != "udp" {
            return Err(format!("{spec}: protocol must be tcp or udp"));
        }
        let (dest, ports) = rest.rsplit_once(':').ok_or_else(|| {
            format!("{spec}: expected IP:PORT, e.g. 10.0.0.5:445 or 10.0.0.5:8000-8100/udp")
        })?;
        if dest.parse::<std::net::Ipv4Addr>().is_err() {
            return Err(format!("{spec}: {dest} is not an IPv4 address"));
        }
        let port = |s: &str| s.parse::<u16>().ok().filter(|p| *p > 0);
        let ok = match ports.split_once('-') {
            Some((a, b)) => matches!((port(a), port(b)), (Some(a), Some(b)) if a <= b),
            None => port(ports).is_some(),
        };
        if !ok {
            return Err(format!("{spec}: bad port '{ports}' (1-65535 or LOW-HIGH)"));
        }
        Ok(GrantRequest {
            dest: dest.to_string(),
            ports: ports.to_string(),
            proto,
            ttl_seconds: None,
            note: String::new(),
        })
    }
}

/// Parse "90", "90s", "15m", "2h", "1d" into seconds.
pub fn parse_duration(s: &str) -> std::result::Result<u64, String> {
    let s = s.trim();
    let (num, mult) = match s.char_indices().last() {
        Some((i, 's')) => (&s[..i], 1),
        Some((i, 'm')) => (&s[..i], 60),
        Some((i, 'h')) => (&s[..i], 3600),
        Some((i, 'd')) => (&s[..i], 86400),
        _ => (s, 1),
    };
    num.parse::<u64>()
        .map(|n| n * mult)
        .map_err(|_| format!("bad duration '{s}' (e.g. 90s, 15m, 2h, 1d)"))
}

/// A registered client computer (`GET /v1/clients`, `GET /v1/whoami`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ClientInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub created_at: Option<f64>,
    #[serde(default)]
    pub last_used_at: Option<f64>,
    #[serde(default)]
    pub last_ip: Option<String>,
    /// Number of VMs owned (only in `GET /v1/clients`).
    #[serde(default)]
    pub vms: Option<u32>,
}

/// `GET /v1/whoami`
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Whoami {
    /// "admin" or "client"
    pub role: String,
    #[serde(default)]
    pub client: Option<ClientInfo>,
}

impl Whoami {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }
    /// "admin" or the client name
    pub fn label(&self) -> String {
        match &self.client {
            Some(c) => c.name.clone(),
            None => self.role.clone(),
        }
    }
}

/// `GET /v1/clients`
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ClientList {
    pub clients: Vec<ClientInfo>,
    /// VMs owned by the admin token
    #[serde(default)]
    pub admin_vms: u32,
}

/// `POST /v1/clients`: the token is only ever returned here.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct NewClient {
    pub client: ClientInfo,
    pub token: String,
    #[serde(default)]
    pub replaced: bool,
}

/// Client tokens start with this prefix; anything else is treated as the admin token.
pub const CLIENT_TOKEN_PREFIX: &str = "snarkc_";

/// Turn a hostname into a valid client name ([a-z0-9][a-z0-9._-]{0,31}).
pub fn client_name_from_host(host: &str) -> String {
    let mut s: String = host
        .trim()
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    s = s
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_string();
    s.truncate(32);
    if s.is_empty() {
        "client".into()
    } else {
        s
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Credentials {
    pub vm_id: String,
    pub user: String,
    pub host: String,
    pub port: u16,
    pub private_key: String,
    pub public_key: String,
    #[serde(default)]
    pub host_keys: Vec<String>,
    pub known_hosts: String,
    #[serde(default)]
    pub ssh_command: String,
}

/// Body of `POST /v1/vms`; unset fields use server defaults.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CreateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_mib: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_gib: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `NAME=value` pairs written to the VM's `/etc/environment` before its first boot
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub enum CreateOutcome {
    /// VM is running and credentials were returned in the same response.
    Ready { vm: Vm, credentials: Credentials },
    /// Job accepted (async create, or the wait elapsed first); poll with `get`/`credentials`.
    Pending(Vm),
}

#[derive(Debug, Clone, Deserialize)]
pub struct Images {
    pub images: Vec<String>,
    pub default: String,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Make untrusted terminal output (e.g. a guest serial console) safe to render inside a TUI:
/// strips ANSI/VT escape sequences (CSI, OSC, others) and control characters, drops carriage
/// returns, expands tabs. Newlines are kept.
pub fn sanitize_terminal_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\u{1b}' => match it.next() {
                Some('[') => {
                    // CSI: parameters/intermediates until a final byte in @..~
                    for d in it.by_ref() {
                        if ('@'..='~').contains(&d) {
                            break;
                        }
                    }
                }
                Some(']') | Some('P') | Some('X') | Some('^') | Some('_') => {
                    // OSC/DCS/...: until BEL or ST (ESC \)
                    while let Some(d) = it.next() {
                        if d == '\u{7}' || (d == '\u{1b}' && it.peek() == Some(&'\\')) {
                            if d == '\u{1b}' {
                                it.next();
                            }
                            break;
                        }
                    }
                }
                _ => {} // two-character escape: drop both
            },
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// "45s", "12m", "3h", "2d"
pub fn human_duration(secs: u64) -> String {
    match secs {
        s if s < 90 => format!("{s}s"),
        s if s < 90 * 60 => format!("{}m", (s + 30) / 60),
        s if s < 48 * 3600 => format!("{}h", (s + 1800) / 3600),
        s => format!("{}d", (s + 43200) / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_escapes_and_controls() {
        let s = "[\u{1b}[0;32m  OK  \u{1b}[0m] Started\r\n\u{1b}]0;title\u{7}x\ty\u{8}z\u{1b}c";
        assert_eq!(sanitize_terminal_text(s), "[  OK  ] Started\nx    yz");
    }

    #[test]
    fn ssh_arg_split() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        use crate::cache::split_ssh_args as split;
        assert_eq!(split(&v(&["uname", "-a"])), (v(&[]), v(&["uname", "-a"])));
        assert_eq!(split(&v(&["-L", "1:h:2"])), (v(&["-L", "1:h:2"]), v(&[])));
        assert_eq!(
            split(&v(&["-o", "X=1", "--", "ls", "-l"])),
            (v(&["-o", "X=1"]), v(&["ls", "-l"]))
        );
        assert_eq!(split(&v(&["--", "ls"])), (v(&[]), v(&["ls"])));
        assert_eq!(
            split(&v(&["-o", "ControlPath=none", "echo", "hi"])),
            (v(&["-o", "ControlPath=none"]), v(&["echo", "hi"]))
        );
        assert_eq!(
            split(&v(&["-tt", "-L", "8080:localhost:80", "-vp22", "htop"])),
            (
                v(&["-tt", "-L", "8080:localhost:80", "-vp22"]),
                v(&["htop"])
            )
        );
        assert_eq!(
            split(&v(&["-oLogLevel=ERROR", "ls", "-l"])),
            (v(&["-oLogLevel=ERROR"]), v(&["ls", "-l"]))
        );
        assert_eq!(
            split(&v(&["-N", "-L", "1:h:2"])),
            (v(&["-N", "-L", "1:h:2"]), v(&[]))
        );
        assert_eq!(split(&v(&["-o"])), (v(&["-o"]), v(&[])));
    }

    #[test]
    fn grant_spec_parsing() {
        let g = GrantRequest::parse("10.0.0.5:445").unwrap();
        assert_eq!(
            (g.dest.as_str(), g.ports.as_str(), g.proto.as_str()),
            ("10.0.0.5", "445", "tcp")
        );
        let g = GrantRequest::parse("10.0.0.5:8000-8100/UDP").unwrap();
        assert_eq!((g.ports.as_str(), g.proto.as_str()), ("8000-8100", "udp"));
        for bad in [
            "10.0.0.5",
            "10.0.0.5:0",
            "10.0.0.5:70000",
            "10.0.0.5:9-8",
            "host:22",
            "10.0.0.5:22/icmp",
            "10.0.0.5:x",
        ] {
            assert!(GrantRequest::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn vm_egress_null_or_missing() {
        let v: Vm =
            serde_json::from_str(r#"{"id":"vm-0123456789","status":"running","egress":null}"#)
                .unwrap();
        assert!(v.egress.is_empty());
        let v: Vm = serde_json::from_str(r#"{"id":"vm-0123456789","status":"running"}"#).unwrap();
        assert!(v.egress.is_empty());
    }

    #[test]
    fn client_names() {
        assert_eq!(
            client_name_from_host("Sams-MacBook-Pro.local"),
            "sams-macbook-pro"
        );
        assert_eq!(client_name_from_host("zephyrus\n"), "zephyrus");
        assert_eq!(client_name_from_host("--weird host!"), "weird-host-");
        assert_eq!(client_name_from_host(""), "client");
        assert_eq!(client_name_from_host(&"x".repeat(50)).len(), 32);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90").unwrap(), 90);
        assert_eq!(parse_duration("15m").unwrap(), 900);
        assert_eq!(parse_duration("2h").unwrap(), 7200);
        assert_eq!(parse_duration("1d").unwrap(), 86400);
        assert!(parse_duration("h").is_err());
        assert!(parse_duration("1w").is_err());
    }

    #[test]
    fn vm_id_format() {
        assert!(crate::is_vm_id("vm-0123456789"));
        assert!(crate::is_vm_id("vm-abcdef0123"));
        assert!(!crate::is_vm_id("vm-ABCDEF0123"));
        assert!(!crate::is_vm_id("web"));
    }
}
