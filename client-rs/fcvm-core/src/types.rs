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
    }

    #[test]
    fn vm_id_format() {
        assert!(crate::is_vm_id("vm-0123456789"));
        assert!(crate::is_vm_id("vm-abcdef0123"));
        assert!(!crate::is_vm_id("vm-ABCDEF0123"));
        assert!(!crate::is_vm_id("web"));
    }
}
