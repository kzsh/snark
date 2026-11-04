// SPDX-License-Identifier: Apache-2.0
//! Configuration resolution, in priority order:
//!   url:   --url / SNARK_URL > $CONFIG/snark/url > URL baked into this binary by the serving snarkd
//!   token: --token / SNARK_TOKEN > SNARK_TOKEN_FILE > $CONFIG/snark/token
//!   tls:   --cacert / SNARK_CACERT (extra CA, PEM), --insecure / SNARK_INSECURE=1

use crate::{Error, Result};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

// ---- URL slot -------------------------------------------------------------------------------
// snarkd rewrites the bytes after this marker in the served binary with its own https URL
// (NUL-padded). Only the slot itself may contain the marker, so it is never used elsewhere.
const SLOT_LEN: usize = 256;
const MARK_LEN: usize = 22;
const fn make_slot() -> [u8; SLOT_LEN] {
    let mark: &[u8; MARK_LEN] = b"SNARK_URL_SLOT_7f3a9c:";
    let mut a = [0u8; SLOT_LEN];
    let mut i = 0;
    while i < MARK_LEN {
        a[i] = mark[i];
        i += 1;
    }
    a
}
#[used]
static URL_SLOT: [u8; SLOT_LEN] = make_slot();

/// URL written into this binary by the snarkd server it was downloaded from, if any.
pub fn embedded_url() -> Option<String> {
    // volatile read: the compiler must not constant-fold the (patched-after-build) bytes
    let slot: [u8; SLOT_LEN] = unsafe { std::ptr::read_volatile(&URL_SLOT) };
    let rest = &slot[MARK_LEN..];
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    String::from_utf8(rest[..end].to_vec()).ok()
}

// ---- paths ----------------------------------------------------------------------------------
fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

/// `$XDG_CONFIG_HOME/snark` (default `~/.config/snark`): url, token
pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("snark")
}

/// `$XDG_DATA_HOME/snark` (default `~/.local/share/snark`): cached credentials, ssh_config
pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("snark")
}

fn env_nonempty(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn read_trimmed(p: &PathBuf) -> Option<String> {
    fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ---- config ---------------------------------------------------------------------------------
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub url: Option<String>,
    pub token: Option<String>,
    pub cacert: Option<PathBuf>,
    pub insecure: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub url: String,
    pub token: String,
    pub cacert: Option<PathBuf>,
    pub insecure: bool,
    pub url_source: String,
    pub token_source: String,
}

impl Config {
    /// Resolve URL only (no token needed), e.g. for `snark config` / `login`.
    pub fn resolve_url(o: &Overrides) -> Option<(String, String)> {
        if let Some(u) = o.url.clone().filter(|u| !u.is_empty()) {
            return Some((u, "--url".into()));
        }
        if let Some(u) = env_nonempty("SNARK_URL") {
            return Some((u, "SNARK_URL".into()));
        }
        let p = config_dir().join("url");
        if let Some(u) = read_trimmed(&p) {
            return Some((u, p.display().to_string()));
        }
        embedded_url().map(|u| (u, "built into this binary".into()))
    }

    pub fn resolve_token(o: &Overrides) -> Option<(String, String)> {
        if let Some(t) = o.token.clone().filter(|t| !t.is_empty()) {
            return Some((t, "--token".into()));
        }
        if let Some(t) = env_nonempty("SNARK_TOKEN") {
            return Some((t, "SNARK_TOKEN".into()));
        }
        let p = env_nonempty("SNARK_TOKEN_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| config_dir().join("token"));
        read_trimmed(&p).map(|t| (t, p.display().to_string()))
    }

    pub fn resolve(o: Overrides) -> Result<Config> {
        let (url, url_source) = Self::resolve_url(&o)
            .ok_or_else(|| Error::msg("no server URL: pass --url, set SNARK_URL, or run `snark login --url https://host:8443`"))?;
        let (token, token_source) = Self::resolve_token(&o).ok_or_else(|| {
            Error::msg(format!(
                "no API token: set SNARK_TOKEN, or run `snark login` (stores it in {})",
                config_dir().join("token").display()
            ))
        })?;
        let cacert = o
            .cacert
            .or_else(|| env_nonempty("SNARK_CACERT").map(PathBuf::from));
        let insecure = o.insecure
            || matches!(
                env_nonempty("SNARK_INSECURE").as_deref(),
                Some("1") | Some("true") | Some("yes")
            );
        Ok(Config {
            url: url.trim_end_matches('/').to_string(),
            token,
            cacert,
            insecure,
            url_source,
            token_source,
        })
    }
}

/// Persist token (0600) and optionally URL under [`config_dir`].
pub fn save_login(url: Option<&str>, token: &str) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let tp = dir.join("token");
    let _ = fs::remove_file(&tp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tp)?;
    writeln!(f, "{}", token.trim())?;
    if let Some(u) = url {
        fs::write(
            dir.join("url"),
            format!("{}\n", u.trim().trim_end_matches('/')),
        )?;
    }
    Ok(())
}
