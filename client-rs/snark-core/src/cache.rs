// SPDX-License-Identifier: Apache-2.0
//! Local SSH state for VMs, kept apart from the user's own `~/.ssh`:
//!
//! ```text
//! $DATA/snark/ssh/              (0700)
//!   config                     generated ssh_config: one Host block per VM (id, and name alias)
//!   agent.sock, agent.pid      snark's own ssh-agent, holding only VM keys
//!   cm/<vm-id>                 ControlMaster sockets
//!   <vm-id>/id_ed25519[.pub]   VM key pair
//!   <vm-id>/known_hosts        the guest host key reported by the server
//!   <vm-id>/meta.json          id, name, user, host, port
//! ```
//!
//! ssh, scp and rsync are run with `-F $DATA/snark/ssh/config`, so neither `~/.ssh/config`,
//! `~/.ssh/known_hosts` nor the user's own agent and keys are used. The config can also be
//! `Include`d from `~/.ssh/config` to use plain `ssh <vm>`.

use crate::config::data_dir;
use crate::types::Credentials;
use crate::{Error, Result};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    pub fn pub_path(&self) -> PathBuf {
        self.dir.join("id_ed25519.pub")
    }
    pub fn known_hosts_path(&self) -> PathBuf {
        self.dir.join("known_hosts")
    }
}

/// `$DATA/snark/ssh`
pub fn ssh_dir() -> PathBuf {
    data_dir().join("ssh")
}

/// The generated ssh_config (`ssh -F <this>`).
pub fn ssh_config_path() -> PathBuf {
    ssh_dir().join("config")
}

pub fn agent_socket() -> PathBuf {
    ssh_dir().join("agent.sock")
}

/// Per-VM ControlMaster socket (per VM id: a new VM reusing a deleted VM's host:port must never be
/// attached to the old multiplexed connection). Kept short for the ~104-byte unix socket limit.
pub fn control_path(vm_id: &str) -> PathBuf {
    ssh_dir().join("cm").join(vm_id)
}

fn mkdir_private(p: &Path) -> Result<()> {
    fs::create_dir_all(p)?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn write_private(p: &Path, content: &str) -> Result<()> {
    let tmp = p.with_extension("tmp~");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(content.as_bytes())?;
    drop(f);
    fs::rename(&tmp, p)?;
    Ok(())
}

fn prepare() -> Result<()> {
    mkdir_private(&data_dir())?;
    mkdir_private(&ssh_dir())?;
    mkdir_private(&ssh_dir().join("cm"))?;
    migrate_old_layout();
    Ok(())
}

/// Move credentials cached by older versions (`$DATA/snark/vms/<id>/`) into `$DATA/snark/ssh/<id>/`.
/// The old `$DATA/snark/ssh_config` becomes an `Include` of the new config, so an existing
/// `Include` line in `~/.ssh/config` keeps working.
fn migrate_old_layout() {
    let old = data_dir().join("vms");
    if let Ok(rd) = fs::read_dir(&old) {
        for e in rd.flatten() {
            let id = e.file_name().to_string_lossy().to_string();
            let dst = ssh_dir().join(&id);
            if crate::is_vm_id(&id) && !dst.exists() && fs::rename(e.path(), &dst).is_ok() {
                let key = dst.join("id_ed25519");
                let pubp = dst.join("id_ed25519.pub");
                if !pubp.exists() {
                    if let Ok(o) = Command::new("ssh-keygen")
                        .arg("-y")
                        .arg("-f")
                        .arg(&key)
                        .output()
                    {
                        if o.status.success() {
                            let _ = write_private(&pubp, &String::from_utf8_lossy(&o.stdout));
                        }
                    }
                }
            }
        }
        let _ = fs::remove_dir(&old); // only if now empty
    }
    let old_cfg = data_dir().join("ssh_config");
    if old_cfg.exists()
        && !fs::read_to_string(&old_cfg)
            .unwrap_or_default()
            .contains("Include")
    {
        let _ = write_private(
            &old_cfg,
            &format!(
                "# moved: snark's ssh config is now {}\nInclude \"{}\"\n",
                ssh_config_path().display(),
                ssh_config_path().display()
            ),
        );
    }
    let _ = fs::remove_dir_all(data_dir().join("cm"));
}

pub fn save(creds: &Credentials, name: &str) -> Result<Cached> {
    prepare()?;
    let dir = ssh_dir().join(&creds.vm_id);
    mkdir_private(&dir)?;
    let mut key = creds.private_key.clone();
    if !key.ends_with('\n') {
        key.push('\n');
    }
    write_private(&dir.join("id_ed25519"), &key)?;
    write_private(
        &dir.join("id_ed25519.pub"),
        &format!("{}\n", creds.public_key.trim()),
    )?;
    write_private(&dir.join("known_hosts"), &creds.known_hosts)?;
    let meta = json!({"vm_id": creds.vm_id, "name": name, "user": creds.user, "host": creds.host, "port": creds.port});
    write_private(
        &dir.join("meta.json"),
        &serde_json::to_string_pretty(&meta).unwrap_or_default(),
    )?;
    write_ssh_config()?;
    let c = load(&creds.vm_id).expect("just written");
    if agent_alive() {
        let _ = agent_add(&c);
    }
    Ok(c)
}

pub fn load(vm_id: &str) -> Option<Cached> {
    if !crate::is_vm_id(vm_id) {
        return None;
    }
    let dir = ssh_dir().join(vm_id);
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
    let _ = prepare();
    let mut out: Vec<Cached> = fs::read_dir(ssh_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| load(&e.file_name().to_string_lossy()))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| a.vm_id.cmp(&b.vm_id));
    out
}

/// A cached VM by id, or by name if exactly one cached VM has it.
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
        if agent_alive() {
            let _ = agent_cmd().arg("-d").arg(c.pub_path()).output();
        }
    }
    let dir = ssh_dir().join(vm_id);
    if crate::is_vm_id(vm_id) && dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    write_ssh_config()?;
    Ok(())
}

/// Argv (without the leading "ssh") to reach a cached VM: `-F <config>`, extra ssh `opts`, the
/// VM's Host alias, the remote `cmd`.
pub fn ssh_args(c: &Cached, opts: &[String], cmd: &[String]) -> Vec<String> {
    let mut a = vec!["-F".to_string(), ssh_config_path().display().to_string()];
    a.extend(opts.iter().cloned());
    a.push(c.vm_id.clone());
    a.extend(cmd.iter().cloned());
    a
}

/// ssh options that take a value (from ssh(1)); all other option letters are flags.
const SSH_VALUE_OPTS: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// Split user args for `snark ssh <vm> ...` into (ssh options, remote command), the way ssh
/// itself parses them: options come first (`-v`, `-tt`, `-L 8080:localhost:80`, `-oX=y`), and the
/// command starts at the first argument that is not an option or an option's value. `--` ends the
/// options explicitly.
pub fn split_ssh_args(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            return (args[..i].to_vec(), args[i + 1..].to_vec());
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        // walk the flag cluster; a value option either has its value attached or takes the next arg
        let flags = &a[1..];
        for (pos, ch) in flags.char_indices() {
            if SSH_VALUE_OPTS.contains(ch) {
                if pos + ch.len_utf8() == flags.len() {
                    i += 1; // value is the next argument
                }
                break;
            }
        }
        i += 1;
    }
    let i = i.min(args.len());
    (args[..i].to_vec(), args[i..].to_vec())
}

fn q(p: &Path) -> String {
    format!("\"{}\"", p.display())
}

/// Host aliases for a VM: its id, plus its name if the name is unique among cached VMs and
/// contains no dot (so a VM can never shadow a real host name like `github.com` when this
/// config is included from `~/.ssh/config`).
fn aliases(c: &Cached, all: &[Cached]) -> String {
    let unique = all.iter().filter(|o| o.name == c.name).count() == 1;
    if c.name.is_empty() || c.name == c.vm_id || c.name.contains('.') || !unique {
        c.vm_id.clone()
    } else {
        format!("{} {}", c.vm_id, c.name)
    }
}

fn config_block(c: &Cached, all: &[Cached]) -> String {
    format!(
        "Host {}\n  HostName {}\n  Port {}\n  User {}\n  IdentityFile {}\n  IdentitiesOnly yes\n  \
         IdentityAgent {}\n  UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n  \
         StrictHostKeyChecking yes\n  UpdateHostKeys no\n  ControlMaster auto\n  ControlPersist 10m\n  \
         ControlPath {}\n  ServerAliveInterval 30\n",
        aliases(c, all),
        c.host,
        c.port,
        c.user,
        q(&c.key_path()),
        q(&agent_socket()),
        q(&c.known_hosts_path()),
        q(&control_path(&c.vm_id)),
    )
}

/// The ssh_config block for one cached VM.
pub fn ssh_config_block(c: &Cached) -> String {
    config_block(c, &all())
}

pub fn write_ssh_config() -> Result<PathBuf> {
    prepare()?;
    let vms = all();
    let mut s =
        String::from("# generated by snark - do not edit. Used by snark ssh/scp/rsync via -F;\n");
    s += &format!(
        "# to use plain ssh as well, add to ~/.ssh/config:  Include \"{}\"\n\n",
        ssh_config_path().display()
    );
    for c in &vms {
        s += &config_block(c, &vms);
        s += "\n";
    }
    write_private(&ssh_config_path(), &s)?;
    Ok(ssh_config_path())
}

/// Close a lingering ControlMaster for this VM (best effort).
pub fn close_master(c: &Cached) {
    if control_path(&c.vm_id).exists() {
        let _ = Command::new("ssh")
            .arg("-F")
            .arg(ssh_config_path())
            .args(["-O", "exit", &c.vm_id])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

// ---- snark's own ssh-agent ----------------------------------------------------------------------

/// `ssh-add` talking to snark's agent (never the user's own agent).
fn agent_cmd() -> Command {
    let mut c = Command::new("ssh-add");
    c.env("SSH_AUTH_SOCK", agent_socket())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    c
}

/// True if snark's agent is running (ssh-add exit 0 = has keys, 1 = no keys, 2 = unreachable).
pub fn agent_alive() -> bool {
    agent_socket().exists()
        && agent_cmd()
            .arg("-l")
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| matches!(s.code(), Some(0) | Some(1)))
}

// ---- optional systemd user service for the agent ---------------------------------------------

pub const AGENT_UNIT: &str = "snark-agent.service";

/// `~/.config/systemd/user/snark-agent.service` (honours XDG_CONFIG_HOME)
pub fn agent_unit_path() -> PathBuf {
    crate::config::config_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
        .join("systemd/user")
        .join(AGENT_UNIT)
}

fn systemctl_user(args: &[&str]) -> bool {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn agent_unit_installed() -> bool {
    agent_unit_path().exists()
}

pub fn agent_unit_active() -> bool {
    agent_unit_installed() && systemctl_user(&["is-active", "--quiet", AGENT_UNIT])
}

/// A path as one systemd command-line word: quoted, with `%` and `$` escaped.
fn unit_word(p: &Path) -> String {
    let s = p.display().to_string();
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    )
}

fn which(cmd: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(d).join(cmd))
        .find(|p| p.is_file())
}

pub fn agent_unit_text(snark: &Path, ssh_agent: &Path, lifetime_secs: Option<u64>) -> String {
    let data_home = data_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let config_home = crate::config::config_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let sock = unit_word(&agent_socket());
    format!(
        "# generated by `snark agent install`; remove with `snark agent uninstall`\n\
         [Unit]\n\
         Description=snark ssh-agent (holds only the keys of snark microVMs)\n\
         \n\
         [Service]\n\
         Type=simple\n\
         Environment={}\n\
         Environment={}\n\
         ExecStartPre=-/bin/rm -f {sock}\n\
         ExecStart={} -D -a {sock}{}\n\
         ExecStartPost={} agent load --wait 5\n\
         ExecStopPost=-/bin/rm -f {sock}\n\
         Restart=on-failure\n\
         # ssh-agent exits 2 on SIGTERM\n\
         SuccessExitStatus=2\n\
         NoNewPrivileges=yes\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        unit_word(&PathBuf::from(format!(
            "XDG_DATA_HOME={}",
            data_home.display()
        ))),
        unit_word(&PathBuf::from(format!(
            "XDG_CONFIG_HOME={}",
            config_home.display()
        ))),
        unit_word(ssh_agent),
        lifetime_secs
            .map(|t| format!(" -t {t}"))
            .unwrap_or_default(),
        unit_word(snark),
    )
}

/// Install and start the agent as a systemd user service (replacing an agent snark started itself).
pub fn agent_install(lifetime_secs: Option<u64>) -> Result<PathBuf> {
    prepare()?;
    if !systemctl_user(&["show-environment"]) {
        return Err(Error::msg(
            "no systemd user manager (systemctl --user); use `snark agent start` instead",
        ));
    }
    let ssh_agent = which("ssh-agent").ok_or_else(|| Error::msg("ssh-agent not found in PATH"))?;
    let snark = std::env::current_exe()?;
    if agent_alive() && !agent_unit_active() {
        agent_stop()?;
    }
    let path = agent_unit_path();
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    fs::write(&path, agent_unit_text(&snark, &ssh_agent, lifetime_secs))?;
    if !(systemctl_user(&["daemon-reload"])
        && systemctl_user(&["enable", AGENT_UNIT])
        && systemctl_user(&["restart", AGENT_UNIT]))
    {
        return Err(Error::msg(format!(
            "systemctl --user failed; see: systemctl --user status {AGENT_UNIT}"
        )));
    }
    Ok(path)
}

pub fn agent_uninstall() -> Result<bool> {
    if !agent_unit_installed() {
        return Ok(false);
    }
    systemctl_user(&["disable", "--now", AGENT_UNIT]);
    fs::remove_file(agent_unit_path())?;
    systemctl_user(&["daemon-reload"]);
    Ok(true)
}

/// Start snark's agent if it is not running (through the systemd user service if installed).
/// Returns true if it was started now.
pub fn agent_start(lifetime_secs: Option<u64>) -> Result<bool> {
    prepare()?;
    if agent_alive() {
        return Ok(false);
    }
    if agent_unit_installed() {
        if !systemctl_user(&["start", AGENT_UNIT]) {
            return Err(Error::msg(format!(
                "systemctl --user start {AGENT_UNIT} failed"
            )));
        }
        for _ in 0..50 {
            if agent_alive() {
                return Ok(true);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        return Err(Error::msg(format!(
            "{AGENT_UNIT} started but its socket is not ready"
        )));
    }
    let _ = fs::remove_file(agent_socket());
    let mut cmd = Command::new("ssh-agent");
    cmd.arg("-s").arg("-a").arg(agent_socket());
    if let Some(t) = lifetime_secs {
        cmd.arg("-t").arg(t.to_string());
    }
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| Error::msg(format!("cannot run ssh-agent: {e}")))?;
    if !out.status.success() {
        return Err(Error::msg("ssh-agent failed to start"));
    }
    // "SSH_AGENT_PID=1234; export SSH_AGENT_PID;"
    let text = String::from_utf8_lossy(&out.stdout);
    if let Some(pid) = text
        .split("SSH_AGENT_PID=")
        .nth(1)
        .and_then(|s| s.split(';').next())
    {
        write_private(&ssh_dir().join("agent.pid"), &format!("{}\n", pid.trim()))?;
    }
    Ok(true)
}

pub fn agent_stop() -> Result<bool> {
    if agent_unit_active() {
        return Ok(systemctl_user(&["stop", AGENT_UNIT]));
    }
    let pid = fs::read_to_string(ssh_dir().join("agent.pid")).unwrap_or_default();
    let pid = pid.trim();
    let stopped = !pid.is_empty()
        && Command::new("ssh-agent")
            .arg("-k")
            .env("SSH_AGENT_PID", pid)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    let _ = fs::remove_file(agent_socket());
    let _ = fs::remove_file(ssh_dir().join("agent.pid"));
    Ok(stopped)
}

/// Public keys currently held by snark's agent (the base64 blobs).
fn agent_keys() -> Vec<String> {
    agent_cmd()
        .arg("-L")
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| l.split_whitespace().nth(1).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn key_blob(c: &Cached) -> Option<String> {
    fs::read_to_string(c.pub_path())
        .ok()?
        .split_whitespace()
        .nth(1)
        .map(String::from)
}

/// True if snark's agent holds this VM's key.
pub fn agent_has(c: &Cached) -> bool {
    key_blob(c).is_some_and(|b| agent_keys().contains(&b))
}

/// Add a VM's key to snark's agent (no-op if already there).
pub fn agent_add(c: &Cached) -> Result<bool> {
    if key_blob(c).is_some_and(|b| agent_keys().contains(&b)) {
        return Ok(false);
    }
    let ok = agent_cmd()
        .arg("-q")
        .arg(c.key_path())
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Err(Error::msg(format!("ssh-add failed for {}", c.vm_id)));
    }
    Ok(true)
}

/// Regenerate the ssh config, start snark's agent if needed and load the given VM keys. The agent
/// part is best effort: without ssh-agent, ssh still works with the IdentityFile in the config.
pub fn agent_ensure(vms: &[Cached]) {
    let _ = write_ssh_config();
    if agent_start(None).is_ok() {
        for c in vms {
            let _ = agent_add(c);
        }
    }
}

/// For `user@host:path` / `host:path` arguments of scp and rsync: the host part, if the argument
/// has that shape (not an option, no '/' before the ':', not `host::module` or `[ipv6]`).
pub fn remote_host_of(arg: &str) -> Option<(usize, usize)> {
    if arg.starts_with('-') || arg.starts_with('[') {
        return None;
    }
    let colon = arg.find(':')?;
    if arg[..colon].contains('/') || arg[colon + 1..].starts_with(':') {
        return None;
    }
    let start = arg[..colon].rfind('@').map(|i| i + 1).unwrap_or(0);
    (start < colon).then_some((start, colon))
}

#[cfg(test)]
mod tests {
    use super::remote_host_of;
    #[test]
    fn remote_args() {
        let h = |a: &str| remote_host_of(a).map(|(s, e)| a[s..e].to_string());
        assert_eq!(h("web:src/").as_deref(), Some("web"));
        assert_eq!(
            h("debian@vm-0123456789:/tmp/x").as_deref(),
            Some("vm-0123456789")
        );
        assert_eq!(h("./a:b"), None);
        assert_eq!(h("/abs/path"), None);
        assert_eq!(h("-e"), None);
        assert_eq!(h("host::module"), None);
        assert_eq!(h("[::1]:x"), None);
        assert_eq!(h("local.txt"), None);
        assert_eq!(h(":x"), None);
    }
}
