// SPDX-License-Identifier: Apache-2.0
//! Shared client library for the fcvmd Firecracker microVM API.
//!
//! * [`config`]: resolve server URL / token / TLS settings (flags > env > config files > URL baked
//!   into the binary by the server it was downloaded from).
//! * [`api`]: blocking HTTPS client (rustls + Mozilla roots, optional custom CA / insecure).
//! * [`types`]: API data types.
//! * [`cache`]: local credential cache, generated `ssh_config`, ssh invocation helpers.

pub mod api;
pub mod cache;
pub mod config;
pub mod types;

pub use api::Api;
pub use config::{Config, Overrides};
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
