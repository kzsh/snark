// SPDX-License-Identifier: Apache-2.0
//! Shared client library for the snarkd Firecracker microVM API.
//!
//! * [`config`]: resolve server URL / token / TLS settings (flags > env > config files > URL baked
//!   into the binary by the server it was downloaded from).
//! * [`api`]: blocking HTTPS client (rustls + Mozilla roots, optional custom CA / insecure).
//! * [`envfile`]: named variable sets to seed VMs with, from `$CONFIG/snark/environments`
//!   (`--env-add` / `--env-rm`).
//! * [`types`]: API data types.
//! * [`cache`]: local credential cache, generated `ssh_config`, ssh invocation helpers.

pub mod api;
pub mod cache;
pub mod config;
pub mod envfile;
pub mod types;

pub use api::Api;
pub use config::{Config, Overrides};
pub use envfile::EnvFile;
pub use types::*;

use std::fmt;

#[derive(Debug, Clone)]
pub struct Error {
    /// HTTP status, if the error came from the API.
    pub status: Option<u16>,
    pub message: String,
    /// Seconds to wait, for 429 responses.
    pub retry_after: Option<u64>,
}

impl Error {
    pub fn msg(m: impl Into<String>) -> Self {
        Error {
            status: None,
            message: m.into(),
            retry_after: None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.status, self.retry_after) {
            (Some(s), Some(r)) => write!(f, "HTTP {s}: {} (retry after {r}s)", self.message),
            (Some(s), None) => write!(f, "HTTP {s}: {}", self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::msg(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// `vm-` followed by 10 lowercase hex digits.
pub fn is_vm_id(s: &str) -> bool {
    s.len() == 13
        && s.starts_with("vm-")
        && s[3..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The id of the VM `ident` names among `(id, name)` pairs: an exact id or name, else (as docker
/// does) the single VM whose id or name starts with `ident`.
pub fn match_vm<'a>(
    ident: &str,
    vms: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<String> {
    let vms: Vec<(&str, &str)> = vms.into_iter().collect();
    let pick = |hits: Vec<&str>, what: &str| match hits[..] {
        [] => Err(Error::msg(format!("no VM with id or name '{ident}'"))),
        [id] => Ok(id.to_string()),
        _ => Err(Error::msg(format!(
            "{what} '{ident}' matches {} VMs: {}",
            hits.len(),
            hits.join(" ")
        ))),
    };
    if ident.is_empty() {
        return pick(vec![], "");
    }
    if let Some((id, _)) = vms.iter().find(|(id, _)| *id == ident) {
        return Ok(id.to_string());
    }
    let named: Vec<&str> = vms
        .iter()
        .filter(|(_, n)| *n == ident)
        .map(|(id, _)| *id)
        .collect();
    if !named.is_empty() {
        return pick(named, "name");
    }
    let prefixed = vms
        .iter()
        .filter(|(id, n)| id.starts_with(ident) || n.starts_with(ident))
        .map(|(id, _)| *id)
        .collect();
    pick(prefixed, "prefix")
}

#[cfg(test)]
mod tests {
    use crate::match_vm;

    const VMS: [(&str, &str); 3] = [
        ("vm-3a00000001", "web"),
        ("vm-3b00000002", "web-2"),
        ("vm-7c00000003", ""),
    ];

    #[test]
    fn match_vm_exact_then_unique_prefix() {
        let m = |s: &str| match_vm(s, VMS);
        // exact name beats being a prefix of another name
        assert_eq!(m("web").unwrap(), "vm-3a00000001");
        assert_eq!(m("web-").unwrap(), "vm-3b00000002");
        assert_eq!(m("vm-7").unwrap(), "vm-7c00000003");
        assert_eq!(m("vm-3b00000002").unwrap(), "vm-3b00000002");
        assert!(m("vm-3").unwrap_err().message.contains("matches 2 VMs"));
        assert!(m("nope").is_err());
        // unnamed VMs must not match everything via the empty name
        assert!(m("").is_err());
    }
}
