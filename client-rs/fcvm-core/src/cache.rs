// SPDX-License-Identifier: Apache-2.0
//! Local credential cache: `$DATA/fcvm/vms/<id>/{id_ed25519,known_hosts,meta.json}` plus a generated
//! `$DATA/fcvm/ssh_config` (Include it from ~/.ssh/config to use plain ssh/scp/rsync with VM ids/names).

use crate::config::data_dir;
use crate::types::Credentials;
use crate::Result;
use serde_json::json;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct Cached {
    pub dir: PathBuf,
    pub vm_id: String,
    pub name: String,
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl Cached {
    pub fn key_path(&self) -> PathBuf {
        self.dir.join("id_ed25519")
    }
    pub fn known_hosts_path(&self) -> PathBuf {
        self.dir.join("known_hosts")
    }
}

fn vms_root() -> PathBuf {
    data_dir().join("vms")
}

pub fn ssh_config_path() -> PathBuf {
    data_dir().join("ssh_config")
}

/// Per-VM ControlMaster socket (per VM id: a new VM reusing a deleted VM's host:port must never be
/// attached to the old multiplexed connection). Kept short for the ~104-byte unix socket limit.
pub fn control_path(vm_id: &str) -> PathBuf {
    data_dir().join("cm").join(vm_id)
}

fn mkdir_private(p: &Path) -> Result<()> {
    fs::create_dir_all(p)?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn write_private(p: &Path, content: &str) -> Result<()> {
    let _ = fs::remove_file(p);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)?;
    f.write_all(content.as_bytes())?;
    Ok(())
}

pub fn save(creds: &Credentials, name: &str) -> Result<Cached> {
    mkdir_private(&data_dir())?;
    mkdir_private(&vms_root())?;
    mkdir_private(&data_dir().join("cm"))?;
    let dir = vms_root().join(&creds.vm_id);
    mkdir_private(&dir)?;
    let mut key = creds.private_key.clone();
    if !key.ends_with('\n') {
        key.push('\n');
    }
    write_private(&dir.join("id_ed25519"), &key)?;
    write_private(&dir.join("known_hosts"), &creds.known_hosts)?;
    let meta = json!({"vm_id": creds.vm_id, "name": name, "user": creds.user, "host": creds.host, "port": creds.port});
    write_private(
        &dir.join("meta.json"),
        &serde_json::to_string_pretty(&meta).unwrap_or_default(),
    )?;
    write_ssh_config()?;
    Ok(load(&creds.vm_id).expect("just written"))
}

pub fn load(vm_id: &str) -> Option<Cached> {
    let dir = vms_root().join(vm_id);
    let meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).ok()?).ok()?;
    if !dir.join("id_ed25519").exists() {
        return None;
    }
    Some(Cached {
        vm_id: meta["vm_id"].as_str()?.to_string(),
        name: meta["name"].as_str().unwrap_or("").to_string(),
        user: meta["user"].as_str()?.to_string(),
        host: meta["host"].as_str()?.to_string(),
        port: meta["port"].as_u64()? as u16,
        dir,
    })
}

pub fn all() -> Vec<Cached> {
    let mut out: Vec<Cached> = fs::read_dir(vms_root())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| load(&e.file_name().to_string_lossy()))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| a.vm_id.cmp(&b.vm_id));
    out
}

pub fn find(ident: &str) -> Option<Cached> {
    load(ident).or_else(|| {
        let hits: Vec<Cached> = all()
            .into_iter()
            .filter(|c| c.name == ident && !c.name.is_empty())
            .collect();
        if hits.len() == 1 {
            hits.into_iter().next()
        } else {
            None
        }
    })
}

pub fn remove(vm_id: &str) -> Result<()> {
    if let Some(c) = load(vm_id) {
        close_master(&c);
    }
    let dir = vms_root().join(vm_id);
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    write_ssh_config()?;
    Ok(())
}

/// Common ssh options for a cached VM (strict host key checking against the server-provided keys).
pub fn ssh_options(c: &Cached) -> Vec<String> {
    let mut o = vec![];
    let mut opt = |k: &str, v: String| {
        o.push("-o".to_string());
        o.push(format!("{k}={v}"));
    };
    opt("IdentityFile", c.key_path().display().to_string());
    opt("IdentitiesOnly", "yes".into());
    opt(
        "UserKnownHostsFile",
        c.known_hosts_path().display().to_string(),
    );
    opt("StrictHostKeyChecking", "yes".into());
    opt("ControlMaster", "auto".into());
    opt("ControlPersist", "10m".into());
    opt("ControlPath", control_path(&c.vm_id).display().to_string());
    opt("ServerAliveInterval", "30".into());
    o
}

/// Full argv (without the leading "ssh"): our options, extra ssh `opts`, destination, remote `cmd`.
pub fn ssh_args(c: &Cached, opts: &[String], cmd: &[String]) -> Vec<String> {
    let mut a = ssh_options(c);
    a.extend(opts.iter().cloned());
    a.extend([
        "-p".to_string(),
        c.port.to_string(),
        format!("{}@{}", c.user, c.host),
    ]);
    a.extend(cmd.iter().cloned());
    a
}

/// Split user args for `fcvm ssh <vm> ...`:
///   `cmd...`              -> remote command
///   `-opts...`            -> ssh options (first arg starts with '-')
///   `-opts... -- cmd...`  -> ssh options, then remote command
pub fn split_ssh_args(args: &[String]) -> (Vec<String>, Vec<String>) {
    if let Some(i) = args.iter().position(|a| a == "--") {
        (args[..i].to_vec(), args[i + 1..].to_vec())
    } else if args.first().is_some_and(|a| a.starts_with('-')) {
        (args.to_vec(), vec![])
    } else {
        (vec![], args.to_vec())
    }
}

pub fn ssh_config_block(c: &Cached) -> String {
    let alias = if c.name.is_empty() || c.name == c.vm_id {
        c.vm_id.clone()
    } else {
        format!("{} {}", c.vm_id, c.name)
    };
    format!(
        "Host {alias}\n  HostName {}\n  Port {}\n  User {}\n  IdentityFile {}\n  IdentitiesOnly yes\n  \
         UserKnownHostsFile {}\n  StrictHostKeyChecking yes\n  ControlMaster auto\n  ControlPersist 10m\n  \
         ControlPath {}\n  ServerAliveInterval 30\n",
        c.host,
        c.port,
        c.user,
        c.key_path().display(),
        c.known_hosts_path().display(),
        control_path(&c.vm_id).display()
    )
}

pub fn write_ssh_config() -> Result<PathBuf> {
    mkdir_private(&data_dir())?;
    let mut s = String::from("# generated by fcvm - do not edit. Use from ~/.ssh/config with:\n");
    s += &format!("#   Include {}\n\n", ssh_config_path().display());
    for c in all() {
        s += &ssh_config_block(&c);
        s += "\n";
    }
    write_private(&ssh_config_path(), &s)?;
    Ok(ssh_config_path())
}

/// Close a lingering ControlMaster for this VM (best effort).
pub fn close_master(c: &Cached) {
    if control_path(&c.vm_id).exists() {
        let _ = Command::new("ssh")
            .args([
                "-o",
                &format!("ControlPath={}", control_path(&c.vm_id).display()),
                "-O",
                "exit",
            ])
            .arg(format!("{}@{}", c.user, c.host))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}
