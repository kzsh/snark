// SPDX-License-Identifier: Apache-2.0
//! snark: command-line client for the snarkd Firecracker microVM API.

use clap::{Args, CommandFactory, Parser, Subcommand};
use clap_complete::engine::{ArgValueCandidates, CompletionCandidate};
use clap_complete::CompleteEnv;
use serde_json::{json, Value};
use snark_core::{
    cache, client_name_from_host, config, envfile, human_duration, parse_duration, Api, Config,
    CreateOutcome, CreateRequest, EgressGrant, EgressInfo, EnvFile, Error, GrantRequest, Overrides,
    Result, Vm,
};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

#[derive(Parser)]
#[command(
    name = "snark",
    version,
    about = "Create and use Firecracker Debian microVMs via a snarkd server"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct Global {
    /// Server URL [env: SNARK_URL] (default: ~/.config/snark/url, or the server this binary came from)
    #[arg(long, global = true)]
    url: Option<String>,
    /// API token [env: SNARK_TOKEN] (prefer ~/.config/snark/token or the env var; argv is visible in ps)
    #[arg(long, global = true, hide = true)]
    token: Option<String>,
    /// Extra CA certificate (PEM) for self-signed servers [env: SNARK_CACERT]
    #[arg(long, global = true)]
    cacert: Option<PathBuf>,
    /// Skip TLS certificate verification [env: SNARK_INSECURE=1]
    #[arg(long, global = true)]
    insecure: bool,
    /// Machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a VM. Waits until it is ready and caches its credentials (unless --no-wait)
    Create(CreateArgs),
    /// List VMs and their state
    #[command(alias = "ls")]
    List,
    /// Show one VM; --wait long-polls while it is provisioning/starting/stopping
    Status {
        #[arg(add = vm_candidates())]
        vm: String,
        #[arg(long, default_value_t = 0)]
        wait: u64,
    },
    /// Fetch credentials (waits until running) and cache them locally
    /// Fetch credentials and save them to ~/.local/share/snark/ssh (all running VMs if none given)
    Creds {
        #[arg(add = vm_candidates())]
        vm: Option<String>,
        #[arg(long, default_value_t = 300)]
        wait: u64,
        /// Include the private key in --json output
        #[arg(long)]
        show_key: bool,
    },
    /// SSH into a VM (multiplexed). `snark ssh vm uname -a` | `snark ssh vm -L 8080:localhost:80` | `snark ssh vm -o X -- cmd`
    Ssh {
        #[arg(add = vm_candidates())]
        vm: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// scp with snark's ssh config and agent; VM names/ids work as hosts: `snark scp -r src web:` (all args passed through)
    Scp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        args: Vec<String>,
    },
    /// rsync over snark's ssh config and agent: `snark rsync -av src/ web:src/` (needs rsync in the VM)
    Rsync {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        args: Vec<String>,
    },
    /// snark's own ssh-agent holding the saved VM keys (start|status|env|stop; default start)
    Agent {
        #[command(subcommand)]
        cmd: Option<AgentCmd>,
    },
    /// Print ssh_config for cached VMs (or one VM); the same is kept in ~/.local/share/snark/ssh_config
    SshConfig {
        #[arg(add = vm_candidates())]
        vm: Option<String>,
    },
    /// Show provisioning log + serial console
    Console {
        #[arg(add = vm_candidates())]
        vm: String,
    },
    /// Start a stopped VM
    Start {
        #[arg(add = vm_candidates())]
        vm: String,
        #[arg(long, default_value_t = 120)]
        wait: u64,
    },
    /// Change a VM that exists already: `snark update vm-0928345 --env-add gh`
    Update(UpdateArgs),
    /// Stop a running VM (keeps disk, credentials and port)
    Stop {
        #[arg(add = vm_candidates())]
        vm: String,
        #[arg(long, default_value_t = 60)]
        wait: u64,
    },
    /// Strip a VM for use as an image: snark state, the login user (unless --keep-user), host
    /// identity, caches, logs and history; zero free space; then stop it. Its disk is then ready
    /// to copy into the server's images directory
    Generalize {
        #[arg(add = vm_candidates())]
        vm: String,
        /// Keep the login user and home directory (for tools installed under ~); only its
        /// authorized_keys is removed
        #[arg(long)]
        keep_user: bool,
        #[arg(long, default_value_t = 120)]
        wait: u64,
    },
    /// Delete a VM and its local cached credentials
    #[command(alias = "rm")]
    Delete {
        #[arg(add = vm_candidates())]
        vms: Vec<String>,
    },
    /// Allow a VM to connect to LAN addresses: `snark allow vm 10.0.0.5:445 10.0.0.9:5353/udp`.
    /// Without targets (on a terminal), prompts for them
    Allow {
        #[arg(add = vm_candidates())]
        vm: String,
        /// IP:PORT, IP:LOW-HIGH, optionally /tcp (default) or /udp
        targets: Vec<String>,
        /// Revoke automatically after this long (90s, 15m, 2h, 1d)
        #[arg(long)]
        ttl: Option<String>,
        /// Free-text note stored with the grant
        #[arg(long)]
        note: Option<String>,
    },
    /// Revoke LAN grants by id or target (`g-1a2b3c4d`, `10.0.0.5:445`), or all with --all
    Revoke {
        #[arg(add = vm_candidates())]
        vm: String,
        grants: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Show a VM's network access: LAN grants, policy and grantable networks
    #[command(alias = "rules")]
    Grants {
        #[arg(add = vm_candidates())]
        vm: String,
    },
    /// List available images
    Images,
    /// Log in. With the admin token, registers this computer as a client (named after the host)
    /// and stores only the client's own token; with a client token, stores it
    Login {
        /// Token value (default: read from stdin / prompt)
        #[arg(long)]
        with_token: Option<String>,
        /// Client name to register as (default: this computer's hostname)
        #[arg(long)]
        name: Option<String>,
        /// If the client name exists, issue it a new token (the old one stops working)
        #[arg(long)]
        replace: bool,
        /// Take over all VMs currently owned by the admin (asks on a terminal otherwise)
        #[arg(long)]
        adopt: bool,
        /// Store the admin token itself instead of registering a client
        #[arg(long)]
        admin: bool,
    },
    /// Show which identity (admin or client) the configured token belongs to
    Whoami,
    /// Manage client computers (admin token; prompts for it if this computer is a client)
    Clients {
        #[command(subcommand)]
        cmd: Option<ClientsCmd>,
    },
    /// Give a VM to another client, or to `admin` (admin token)
    Transfer {
        #[arg(add = vm_candidates())]
        vm: String,
        client: String,
    },
    /// Show the resolved configuration
    Config,
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Start the agent if needed and load all saved VM keys
    Start {
        /// Drop keys from the agent after this long (90s, 15m, 8h, 1d); applies to a new agent
        #[arg(long)]
        lifetime: Option<String>,
    },
    /// Show whether the agent runs and which VM keys it holds
    Status,
    /// Load all saved VM keys into the running agent
    Load {
        /// Wait up to this many seconds for the agent to come up (used by the systemd unit)
        #[arg(long, default_value_t = 0)]
        wait: u64,
    },
    /// Run the agent as a systemd user service, started with your session
    Install {
        /// Drop keys from the agent after this long (90s, 15m, 8h, 1d)
        #[arg(long)]
        lifetime: Option<String>,
    },
    /// Remove the systemd user service
    Uninstall,
    /// Print shell commands that point SSH_AUTH_SOCK at the agent: eval "$(snark agent env)"
    Env,
    /// Stop the agent
    Stop,
}

#[derive(Subcommand)]
enum ClientsCmd {
    /// List clients and how many VMs each owns
    #[command(alias = "ls")]
    List,
    /// Register a client and print its token (shown only once)
    Add {
        name: String,
        /// Issue a new token to an existing client
        #[arg(long)]
        replace: bool,
    },
    /// Remove a client; its token stops working
    #[command(alias = "rm")]
    Remove {
        name: String,
        /// Also delete the client's VMs (otherwise removal fails while it owns any)
        #[arg(long)]
        delete_vms: bool,
    },
}

#[derive(Args)]
struct CreateArgs {
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    image: Option<String>,
    #[arg(long)]
    vcpus: Option<u32>,
    /// Memory in MiB
    #[arg(long)]
    mem: Option<u32>,
    /// Disk in GiB
    #[arg(long)]
    disk: Option<u32>,
    /// Auto-delete after this many seconds
    #[arg(long)]
    ttl: Option<u64>,
    /// Return immediately (async job); follow with `snark status <id> --wait 120` / `snark creds <id>`
    #[arg(long)]
    no_wait: bool,
    /// Max seconds to wait for the VM to become ready
    #[arg(long, default_value_t = 300)]
    timeout: u64,
    /// Seed these named variable sets into the VM (default: none)
    #[arg(long = "env-add", value_name = "NAME", add = env_file_candidates())]
    env_add: Vec<String>,
}

#[derive(Args)]
struct UpdateArgs {
    #[arg(add = vm_candidates())]
    vm: String,
    /// Set these named variable sets (~/.config/snark/environments/NAME.yaml), later names winning
    #[arg(long = "env-add", value_name = "NAME", add = env_file_candidates())]
    env_add: Vec<String>,
    /// Forget the variables those names define, whatever the VM holds for them now
    #[arg(long = "env-rm", value_name = "NAME", add = env_file_candidates())]
    env_rm: Vec<String>,
}

fn main() -> ExitCode {
    // answers shell completion requests (COMPLETE=bash snark ...) and exits; no-op otherwise
    CompleteEnv::with_factory(Cli::command).complete();
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("snark: {e}");
            ExitCode::from(match e.status {
                Some(404) => 4,
                Some(409) => 5,
                Some(429) => 6,
                Some(401) => 7,
                _ => 1,
            })
        }
    }
}

/// Ids and names of the server's VMs, or of the cached ones if the server is unreachable. Flags
/// such as --url are not parsed yet at completion time, so this uses env and config files only.
fn vm_candidates() -> ArgValueCandidates {
    ArgValueCandidates::new(|| {
        let pairs: Vec<(String, String, String)> = match Config::resolve(Overrides::default())
            .and_then(Api::new)
            .and_then(|a| a.with_timeout(std::time::Duration::from_secs(2)))
            .and_then(|a| a.list())
        {
            Ok(vms) => vms
                .into_iter()
                .map(|v| (v.name().to_string(), v.status.clone(), v.id))
                .collect(),
            Err(_) => cache::all()
                .into_iter()
                .map(|c| (c.name, "cached".to_string(), c.vm_id))
                .collect(),
        };
        let mut out = vec![];
        for (name, status, id) in pairs {
            out.push(
                CompletionCandidate::new(&id)
                    .help(Some(format!("{name} {status}").trim().to_string().into())),
            );
            if !name.is_empty() {
                out.push(
                    CompletionCandidate::new(&name).help(Some(format!("{id} {status}").into())),
                );
            }
        }
        out
    })
}

/// Names the files under `$CONFIG/snark/environments` define.
fn env_file_candidates() -> ArgValueCandidates {
    ArgValueCandidates::new(|| {
        EnvFile::names()
            .into_iter()
            .map(CompletionCandidate::new)
            .collect()
    })
}

fn overrides(g: &Global) -> Overrides {
    Overrides {
        url: g.url.clone(),
        token: g.token.clone(),
        cacert: g.cacert.clone(),
        insecure: g.insecure,
    }
}

fn api(g: &Global) -> Result<Api> {
    Api::new(Config::resolve(overrides(g))?)
}

/// An API handle with the admin token: the configured token if it is the admin token, else
/// SNARK_ADMIN_TOKEN, else a prompt on the terminal.
fn admin_api(g: &Global) -> Result<Api> {
    let api = api(g)?;
    if !api.is_client_token() {
        return Ok(api);
    }
    let token = match std::env::var("SNARK_ADMIN_TOKEN") {
        Ok(t) if !t.trim().is_empty() => t,
        _ if io::stdin().is_terminal() => read_secret("admin token: ")?,
        _ => {
            return Err(Error::msg(
                "this needs the admin token: set SNARK_ADMIN_TOKEN (this computer is logged in as a client)",
            ))
        }
    };
    let admin = api.with_token(&token)?;
    if !admin.whoami()?.is_admin() {
        return Err(Error::msg("that is not the admin token"));
    }
    Ok(admin)
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("hostname")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        })
        .unwrap_or_default()
}

fn confirm(question: &str) -> bool {
    if !io::stdin().is_terminal() {
        return false;
    }
    eprint!("{question} [y/N] ");
    io::stderr().flush().ok();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line).is_ok() && line.trim().eq_ignore_ascii_case("y")
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn vm_ttl(v: &Vm) -> String {
    match v.expires_in_secs() {
        Some(s) if s > 0 => format!("ttl {}", human_duration(s as u64)),
        Some(_) => "expiring".into(),
        None => String::new(),
    }
}

fn vm_line(v: &Vm) -> String {
    let ssh = v.ssh_endpoint().unwrap_or_else(|| "-".into());
    let size = format!("{}cpu/{}M/{}G", v.vcpus, v.mem_mib, v.disk_gib);
    let age = v.age_secs().map(human_duration).unwrap_or_default();
    let ttl = vm_ttl(v);
    format!(
        "{:<14} {:<13} {:<16} {:<24} {:<16} {:>5}  {}",
        v.id,
        v.status,
        v.name(),
        ssh,
        size,
        age,
        ttl
    )
}

fn cached_json(
    c: &cache::Cached,
    creds: Option<&snark_core::Credentials>,
    show_key: bool,
) -> Value {
    let mut v = json!({
        "vm_id": c.vm_id, "user": c.user, "host": c.host, "port": c.port,
        "key_path": c.key_path(), "known_hosts_path": c.known_hosts_path(),
        "ssh_config": cache::ssh_config_path(),
        "ssh_command": format!("ssh -F {} {}", cache::ssh_config_path().display(), c.vm_id),
    });
    if let Some(cr) = creds {
        v["host_keys"] = json!(cr.host_keys);
        v["public_key"] = json!(cr.public_key);
        if show_key {
            v["private_key"] = json!(cr.private_key);
        }
    }
    v
}

fn print_ready(c: &cache::Cached) {
    println!("ssh:       snark ssh {}", c.vm_id);
    println!(
        "copy:      snark scp FILE {}:   |   snark rsync -a DIR/ {}:DIR/",
        c.vm_id, c.vm_id
    );
    println!(
        "plain ssh: ssh -F {} {}",
        cache::ssh_config_path().display(),
        c.vm_id
    );
}

/// A cached VM by id/name, fetching and saving its credentials from the server if needed.
fn cached_or_fetch(g: &Global, vm: &str, wait: u64) -> Result<cache::Cached> {
    if let Some(c) = cache::find(vm) {
        return Ok(c);
    }
    let api = api(g)?;
    let id = api.resolve(vm)?;
    if let Some(c) = cache::load(&id) {
        return Ok(c);
    }
    let creds = api.credentials(&id, wait)?;
    let name = api
        .get(&id, 0)
        .map(|v| v.name().to_string())
        .unwrap_or_default();
    cache::save(&creds, &name)
}

/// For scp/rsync passthrough: rewrite `[user@]VM:path` arguments to the VM's Host alias (its id),
/// fetching credentials for VMs not saved yet. Arguments whose host is not a VM are left alone.
fn rewrite_remote_args(g: &Global, args: &[String]) -> Result<(Vec<String>, Vec<cache::Cached>)> {
    let mut out = vec![];
    let mut vms: Vec<cache::Cached> = vec![];
    for a in args {
        let Some((s, e)) = cache::remote_host_of(a) else {
            out.push(a.clone());
            continue;
        };
        let host = &a[s..e];
        let c = match cache::find(host) {
            Some(c) => Some(c),
            None => match cached_or_fetch(g, host, 60) {
                // only an exact id/name: a prefix match would hijack real hosts like `web:`
                Ok(c) if c.vm_id == host || c.name == host => Some(c),
                Ok(_) => None,
                // a VM id that cannot be fetched is an error; anything else may be a real host
                Err(err) if snark_core::is_vm_id(host) => return Err(err),
                Err(_) => None,
            },
        };
        match c {
            Some(c) => {
                out.push(format!("{}{}{}", &a[..s], c.vm_id, &a[e..]));
                if !vms.iter().any(|v| v.vm_id == c.vm_id) {
                    vms.push(c);
                }
            }
            None => out.push(a.clone()),
        }
    }
    Ok((out, vms))
}

fn exit_with(status: std::process::ExitStatus) -> ExitCode {
    ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

fn run(cli: Cli) -> Result<ExitCode> {
    let g = &cli.global;
    match cli.cmd {
        Cmd::Create(a) => {
            let api = api(g)?;
            let files = EnvFile::load_all(&a.env_add)?;
            let req = CreateRequest {
                image: a.image,
                vcpus: a.vcpus,
                mem_mib: a.mem,
                disk_gib: a.disk,
                ttl_seconds: a.ttl,
                name: a.name.clone(),
                env: (!files.is_empty()).then(|| envfile::merge(&files)),
            };
            if !g.json && !a.no_wait {
                eprintln!("creating VM (waiting up to {}s)...", a.timeout);
            }
            match api.create(&req, if a.no_wait { None } else { Some(a.timeout) })? {
                CreateOutcome::Ready { vm, credentials } => {
                    let c = cache::save(&credentials, vm.name())?;
                    if g.json {
                        print_json(
                            &json!({"vm": vm, "credentials": cached_json(&c, Some(&credentials), false)}),
                        );
                    } else {
                        println!(
                            "{} running in {:.1}s",
                            vm.id,
                            vm.boot_seconds.unwrap_or(0.0)
                        );
                        print_ready(&c);
                    }
                }
                CreateOutcome::Pending(vm) => {
                    if g.json {
                        print_json(&json!({"vm": vm}));
                    } else {
                        println!("{} {}", vm.id, vm.status);
                        println!(
                            "follow: snark status {} --wait 120   then: snark creds {}",
                            vm.id, vm.id
                        );
                    }
                    if vm.status == "failed" {
                        return Ok(ExitCode::from(3));
                    }
                }
            }
        }
        Cmd::List => {
            let api = api(g)?;
            let vms = api.list()?;
            let owners = !api.is_client_token(); // admin sees every client's VMs
            if g.json {
                print_json(&json!({"vms": vms}));
            } else if vms.is_empty() {
                println!("no VMs");
            } else {
                println!(
                    "{:<14} {:<13} {:<16} {:<24} {:<16} {:>5}  {}",
                    "ID",
                    "STATUS",
                    "NAME",
                    "SSH",
                    "SIZE",
                    "AGE",
                    if owners { "OWNER      TTL" } else { "TTL" }
                );
                for v in &vms {
                    let line = vm_line(v);
                    if owners {
                        let (head, ttl) = line.split_at(line.len() - vm_ttl(v).len());
                        println!("{head}{:<10} {ttl}", v.owner_name.as_deref().unwrap_or("-"));
                    } else {
                        println!("{line}");
                    }
                }
            }
        }
        Cmd::Status { vm, wait } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            let v = api.get(&id, wait)?;
            if g.json {
                print_json(&json!({"vm": v}));
            } else {
                println!("{}", vm_line(&v));
                if let Some(e) = &v.error {
                    println!("error: {e}");
                }
                for gr in &v.egress {
                    println!("lan grant: {}", grant_line(gr));
                }
            }
            if v.status == "failed" {
                return Ok(ExitCode::from(3));
            }
        }
        Cmd::Creds {
            vm: None, show_key, ..
        } => {
            let api = api(g)?;
            let mut saved = vec![];
            for v in api.list()?.into_iter().filter(|v| v.status == "running") {
                let creds = api.credentials(&v.id, 0)?;
                let c = cache::save(&creds, v.name())?;
                if !g.json {
                    println!(
                        "saved {}{}",
                        v.id,
                        if v.name().is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", v.name())
                        }
                    );
                }
                saved.push(cached_json(&c, Some(&creds), show_key));
            }
            if g.json {
                print_json(&json!({"saved": saved}));
            } else if saved.is_empty() {
                println!("no running VMs");
            } else {
                println!("in {}", cache::ssh_dir().display());
            }
        }
        Cmd::Creds {
            vm: Some(vm),
            wait,
            show_key,
        } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            let creds = api.credentials(&id, wait)?;
            let name = api
                .get(&id, 0)
                .map(|v| v.name().to_string())
                .unwrap_or_default();
            let c = cache::save(&creds, &name)?;
            if g.json {
                print_json(&cached_json(&c, Some(&creds), show_key));
            } else {
                print_ready(&c);
            }
        }
        Cmd::Scp { args } => {
            let (args, vms) = rewrite_remote_args(g, &args)?;
            cache::agent_ensure(&vms);
            let err = Command::new("scp")
                .arg("-F")
                .arg(cache::ssh_config_path())
                .args(&args)
                .exec();
            return Err(Error::msg(format!("failed to exec scp: {err}")));
        }
        Cmd::Rsync { args } => {
            let (args, vms) = rewrite_remote_args(g, &args)?;
            cache::agent_ensure(&vms);
            // rsync splits -e on spaces and honours quotes
            let rsh = format!("ssh -F \"{}\"", cache::ssh_config_path().display());
            let st = Command::new("rsync")
                .arg("-e")
                .arg(rsh)
                .args(&args)
                .status()
                .map_err(|e| Error::msg(format!("cannot run rsync: {e}")))?;
            if matches!(st.code(), Some(12) | Some(127)) && !vms.is_empty() {
                eprintln!(
                    "snark: if rsync is missing in the VM: snark ssh {} sudo apt-get install -y rsync",
                    vms[0].vm_id
                );
            }
            return Ok(exit_with(st));
        }
        Cmd::Agent { cmd } => match cmd.unwrap_or(AgentCmd::Start { lifetime: None }) {
            AgentCmd::Start { lifetime } => {
                let secs = lifetime
                    .map(|t| parse_duration(&t))
                    .transpose()
                    .map_err(Error::msg)?;
                let started = cache::agent_start(secs)?;
                let mut added = 0;
                for c in cache::all() {
                    if cache::agent_add(&c)? {
                        added += 1;
                    }
                }
                if g.json {
                    print_json(
                        &json!({"socket": cache::agent_socket(), "started": started, "added": added}),
                    );
                } else {
                    println!(
                        "snark agent {} at {}; {added} key(s) added, {} saved VM(s)",
                        if started { "started" } else { "running" },
                        cache::agent_socket().display(),
                        cache::all().len()
                    );
                    println!("snark ssh/scp/rsync use it automatically; for other tools: eval \"$(snark agent env)\"");
                }
            }
            AgentCmd::Load { wait } => {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
                while !cache::agent_alive() {
                    if std::time::Instant::now() >= deadline {
                        return Err(Error::msg("snark agent is not running (snark agent start)"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let mut added = 0;
                for c in cache::all() {
                    if cache::agent_add(&c)? {
                        added += 1;
                    }
                }
                println!("{added} key(s) added");
            }
            AgentCmd::Install { lifetime } => {
                let secs = lifetime
                    .map(|t| parse_duration(&t))
                    .transpose()
                    .map_err(Error::msg)?;
                let path = cache::agent_install(secs)?;
                println!("installed {} and started it", path.display());
                println!(
                    "the agent now starts with your session; check with: systemctl --user status {}",
                    cache::AGENT_UNIT
                );
            }
            AgentCmd::Uninstall => {
                if cache::agent_uninstall()? {
                    println!("{} stopped and removed", cache::AGENT_UNIT);
                } else {
                    println!("{} was not installed", cache::AGENT_UNIT);
                }
            }
            AgentCmd::Status => {
                let alive = cache::agent_alive();
                let keys: Vec<String> = if alive {
                    cache::all()
                        .into_iter()
                        .filter(cache::agent_has)
                        .map(|c| c.vm_id)
                        .collect()
                } else {
                    vec![]
                };
                if g.json {
                    print_json(
                        &json!({"running": alive, "socket": cache::agent_socket(), "vms": keys}),
                    );
                } else if alive {
                    let how = if cache::agent_unit_active() {
                        "systemd user service"
                    } else {
                        "started by snark"
                    };
                    println!(
                        "running ({how}) at {}; keys for: {}",
                        cache::agent_socket().display(),
                        if keys.is_empty() {
                            "none".to_string()
                        } else {
                            keys.join(" ")
                        }
                    );
                } else {
                    println!("not running (snark agent start)");
                    return Ok(ExitCode::from(1));
                }
            }
            AgentCmd::Env => {
                println!(
                    "SSH_AUTH_SOCK='{}'; export SSH_AUTH_SOCK;",
                    cache::agent_socket()
                        .display()
                        .to_string()
                        .replace('\'', "'\\''")
                );
            }
            AgentCmd::Stop => {
                let stopped = cache::agent_stop()?;
                println!(
                    "{}",
                    if stopped {
                        "snark agent stopped"
                    } else {
                        "snark agent was not running"
                    }
                );
            }
        },
        Cmd::Ssh { vm, args } => {
            let c = cached_or_fetch(g, &vm, 300)?;
            cache::agent_ensure(std::slice::from_ref(&c));
            // clap swallows a `--` placed directly after the VM; recover it from the raw argv so
            // `snark ssh vm -- -cmd` still means "remote command"
            let raw: Vec<String> = std::env::args().collect();
            let dashdash_first = raw
                .iter()
                .position(|a| a == &vm)
                .is_some_and(|i| raw.get(i + 1).map(String::as_str) == Some("--"));
            let (opts, cmd) = if dashdash_first {
                (vec![], args.clone())
            } else {
                cache::split_ssh_args(&args)
            };
            let err = Command::new("ssh")
                .args(cache::ssh_args(&c, &opts, &cmd))
                .exec();
            return Err(Error::msg(format!("failed to exec ssh: {err}")));
        }
        Cmd::SshConfig { vm } => {
            let path = cache::write_ssh_config()?;
            match vm {
                Some(v) => {
                    let c = cache::find(&v).ok_or_else(|| {
                        Error::msg(format!("{v} not cached; run `snark creds {v}` first"))
                    })?;
                    print!("{}", cache::ssh_config_block(&c));
                }
                None => {
                    print!("{}", std::fs::read_to_string(&path)?);
                }
            }
        }
        Cmd::Console { vm } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            print!("{}", api.console(&id)?);
        }
        Cmd::Start { vm, wait } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            api.start(&id)?;
            let v = api.get(&id, wait)?;
            if g.json {
                print_json(&json!({"vm": v}))
            } else {
                println!("{} {}", v.id, v.status)
            }
        }
        Cmd::Update(a) => {
            if a.env_add.is_empty() && a.env_rm.is_empty() {
                return Err(Error::msg(
                    "nothing to update: pass --env-add <name> and/or --env-rm <name>",
                ));
            }
            let api = api(g)?;
            let id = api.resolve(&a.vm)?;
            let mut rm = vec![];
            for name in &a.env_rm {
                rm.extend(EnvFile::keys_of(name)?);
            }
            let v = api.update_env(&id, &envfile::merge(&EnvFile::load_all(&a.env_add)?), &rm)?;
            if g.json {
                print_json(&json!({"vm": v}))
            } else {
                println!("{} {} set, {} removed", v.id, a.env_add.len(), rm.len());
            }
        }
        Cmd::Stop { vm, wait } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            api.stop(&id)?;
            let v = api.get(&id, wait)?;
            if g.json {
                print_json(&json!({"vm": v}))
            } else {
                println!("{} {}", v.id, v.status)
            }
        }
        Cmd::Generalize {
            vm,
            keep_user,
            wait,
        } => {
            let c = cached_or_fetch(g, &vm, 300)?;
            // the name is spliced into the script below
            if c.user.is_empty()
                || !c
                    .user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(Error::msg(format!("unexpected guest user {:?}", c.user)));
            }
            cache::agent_ensure(std::slice::from_ref(&c));
            let script = format!(
                "set -eu\nGUEST_USER={}\nKEEP_USER={}\n{}\n{}",
                c.user,
                u8::from(keep_user),
                include_str!("generalize/snark.sh"),
                include_str!("generalize/general.sh"),
            );
            let cmd = ["sudo", "sh", "-s"].map(String::from);
            let mut child = Command::new("ssh")
                .args(cache::ssh_args(&c, &[], &cmd))
                .stdin(Stdio::piped())
                .spawn()
                .map_err(|e| Error::msg(format!("cannot run ssh: {e}")))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(script.as_bytes())?;
            }
            let st = child.wait()?;
            if !st.success() {
                return Err(Error::msg(format!(
                    "generalize script failed in {} ({st}); VM left running",
                    c.vm_id
                )));
            }
            let api = api(g)?;
            api.stop(&c.vm_id)?;
            let v = api.get(&c.vm_id, wait)?;
            // host keys and authorized_keys are gone; credentials are refetched if it is started again
            cache::remove(&c.vm_id)?;
            if g.json {
                print_json(&json!({"vm": v}));
            } else {
                println!("{} {}", v.id, v.status);
                println!("its rootfs.ext4 on the server can now be copied into the images directory");
            }
        }
        Cmd::Delete { vms } => {
            if vms.is_empty() {
                return Err(Error::msg("usage: snark delete <vm>..."));
            }
            let api = api(g)?;
            let mut out = vec![];
            for vm in vms {
                let id = api.resolve(&vm)?;
                let v = api.delete(&id)?;
                cache::remove(&id)?;
                if !g.json {
                    println!("{} {}", v.id, v.status);
                }
                out.push(v);
            }
            if g.json {
                print_json(&json!({"vms": out}));
            }
        }
        Cmd::Allow {
            vm,
            targets,
            ttl,
            note,
        } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            let ttl = ttl
                .map(|t| parse_duration(&t))
                .transpose()
                .map_err(Error::msg)?;
            let mut reqs = vec![];
            for t in &targets {
                reqs.push(GrantRequest::parse(t).map_err(Error::msg)?);
            }
            if targets.is_empty() {
                if !io::stdin().is_terminal() || g.json {
                    return Err(Error::msg(
                        "usage: snark allow <vm> IP:PORT[/udp]... [--ttl 1h] [--note TEXT]",
                    ));
                }
                for t in prompt_targets(&api, &id)? {
                    reqs.push(GrantRequest::parse(&t).map_err(Error::msg)?);
                }
            }
            let mut granted = vec![];
            let mut last = None;
            for mut r in reqs {
                r.ttl_seconds = ttl;
                r.note = note.clone().unwrap_or_default();
                let (grant, info) = api.grant(&id, &r)?;
                if !g.json {
                    println!("allowed  {}", grant_line(&grant));
                }
                granted.push(grant);
                last = Some(info);
            }
            if g.json {
                print_json(&json!({"granted": granted, "egress": last}));
            }
        }
        Cmd::Revoke { vm, grants, all } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            let info = if all {
                if !grants.is_empty() {
                    return Err(Error::msg("give grant ids/targets or --all, not both"));
                }
                api.revoke(&id, None)?
            } else {
                if grants.is_empty() {
                    return Err(Error::msg(
                        "usage: snark revoke <vm> <grant-id|IP:PORT[/udp]>... | --all",
                    ));
                }
                let current = api.egress(&id)?;
                let mut info = current.clone();
                for spec in &grants {
                    let hit = current.grants.iter().find(|x| {
                        &x.id == spec
                            || GrantRequest::parse(spec).is_ok_and(|r| {
                                (r.dest.as_str(), r.ports.as_str(), r.proto.as_str())
                                    == (x.dest.as_str(), x.ports.as_str(), x.proto.as_str())
                            })
                    });
                    let hit = hit.ok_or_else(|| {
                        Error::msg(format!(
                            "{id} has no grant matching '{spec}' (see `snark grants {vm}`)"
                        ))
                    })?;
                    info = api.revoke(&id, Some(&hit.id))?;
                    if !g.json {
                        println!("revoked  {}", grant_line(hit));
                    }
                }
                info
            };
            if g.json {
                print_json(&json!({"egress": info}));
            } else if all {
                println!("all grants of {id} revoked");
            }
        }
        Cmd::Grants { vm } => {
            let api = api(g)?;
            let id = api.resolve(&vm)?;
            let info = api.egress(&id)?;
            if g.json {
                print_json(&json!({"egress": info}));
            } else {
                print_egress(&info);
            }
        }
        Cmd::Images => {
            let im = api(g)?.images()?;
            if g.json {
                print_json(&json!({"images": im.images, "default": im.default}));
            } else {
                for i in im.images {
                    println!("{}{}", i, if i == im.default { "  (default)" } else { "" });
                }
            }
        }
        Cmd::Login {
            with_token,
            name,
            replace,
            adopt,
            admin,
        } => {
            let token = match with_token {
                Some(t) => t,
                None => read_secret("API token: ")?,
            };
            if token.trim().len() < 32 {
                return Err(Error::msg(
                    "that does not look like a snarkd token (expected 64 hex chars)",
                ));
            }
            let mut o = overrides(g);
            o.token = Some(token.trim().to_string());
            let cfg = Config::resolve(o)?;
            let api = Api::new(cfg.clone())?;
            let who = api.whoami()?; // verifies URL, TLS and token
            let saved = if who.is_admin() && !admin {
                let name = name.unwrap_or_else(|| client_name_from_host(&hostname()));
                let nc = match api.add_client(&name, replace) {
                    Err(e) if e.status == Some(409) => {
                        if !confirm(&format!(
                            "client '{name}' is already registered. Issue it a new token? \
                             (the old one stops working; its VMs stay with it)"
                        )) {
                            return Err(Error::msg(format!(
                                "client '{name}' exists: use --name OTHER, or --replace to take it over"
                            )));
                        }
                        api.add_client(&name, true)?
                    }
                    r => r?,
                };
                let admin_owned: Vec<Vm> = api
                    .list()?
                    .into_iter()
                    .filter(|v| v.owner.is_none() && v.status != "deleting")
                    .collect();
                if !admin_owned.is_empty() {
                    let ids: Vec<&str> = admin_owned.iter().map(|v| v.id.as_str()).collect();
                    if adopt
                        || confirm(&format!(
                            "{} VM(s) are owned by the admin token and will not be visible to '{name}': {}. Take them over?",
                            ids.len(),
                            ids.join(" ")
                        ))
                    {
                        for v in &admin_owned {
                            api.transfer(&v.id, Some(&nc.client.id))?;
                        }
                        println!("took over {}", ids.join(" "));
                    } else {
                        println!(
                            "note: admin-owned VMs not visible to this client: {} (snark transfer <vm> {name})",
                            ids.join(" ")
                        );
                    }
                }
                println!(
                    "registered this computer as client '{}' ({}); the admin token was not stored",
                    nc.client.name, nc.client.id
                );
                nc.token
            } else {
                cfg.token.clone()
            };
            config::save_login(g.url.as_deref(), &saved)?;
            println!(
                "logged in to {} as {} (token saved to {})",
                cfg.url,
                api.with_token(&saved)?.whoami()?.label(),
                config::config_dir().join("token").display()
            );
        }
        Cmd::Whoami => {
            let api = api(g)?;
            let w = api.whoami()?;
            if g.json {
                print_json(&json!({"whoami": w, "url": api.config.url}));
            } else {
                match &w.client {
                    Some(c) => println!("client {} ({}) on {}", c.name, c.id, api.config.url),
                    None => println!("admin on {}", api.config.url),
                }
            }
        }
        Cmd::Clients { cmd } => {
            let api = admin_api(g)?;
            match cmd.unwrap_or(ClientsCmd::List) {
                ClientsCmd::List => {
                    let l = api.clients()?;
                    if g.json {
                        print_json(&json!(l));
                    } else {
                        println!(
                            "{:<12} {:<24} {:>4}  {:<10} LAST IP",
                            "ID", "NAME", "VMS", "LAST USED"
                        );
                        for c in &l.clients {
                            let used = c
                                .last_used_at
                                .map(|t| {
                                    format!(
                                        "{} ago",
                                        human_duration(snark_core::now().saturating_sub(t as u64))
                                    )
                                })
                                .unwrap_or("never".into());
                            println!(
                                "{:<12} {:<24} {:>4}  {:<10} {}",
                                c.id,
                                c.name,
                                c.vms.unwrap_or(0),
                                used,
                                c.last_ip.as_deref().unwrap_or("-")
                            );
                        }
                        println!("{:<12} {:<24} {:>4}", "-", "(admin)", l.admin_vms);
                    }
                }
                ClientsCmd::Add { name, replace } => {
                    let nc = api.add_client(&name, replace)?;
                    if g.json {
                        print_json(&json!(nc));
                    } else {
                        println!(
                            "client '{}' ({}) {}",
                            nc.client.name,
                            nc.client.id,
                            if nc.replaced {
                                "has a new token; the old one no longer works"
                            } else {
                                "registered"
                            }
                        );
                        println!("token (shown once): {}", nc.token);
                        println!("on that computer:   snark login --with-token <token>   (or paste it at the prompt)");
                    }
                }
                ClientsCmd::Remove { name, delete_vms } => {
                    let deleted = api.remove_client(&name, delete_vms)?;
                    for id in &deleted {
                        let _ = cache::remove(id);
                    }
                    if g.json {
                        print_json(&json!({"removed": name, "deleted_vms": deleted}));
                    } else {
                        println!("client '{name}' removed");
                        if !deleted.is_empty() {
                            println!("deleting its VMs: {}", deleted.join(" "));
                        }
                    }
                }
            }
        }
        Cmd::Transfer { vm, client } => {
            let api = admin_api(g)?;
            let id = api.resolve(&vm)?;
            let target = if client == "admin" {
                None
            } else {
                Some(client.as_str())
            };
            let v = api.transfer(&id, target)?;
            if g.json {
                print_json(&json!({"vm": v}));
            } else {
                println!(
                    "{} now owned by {}",
                    v.id,
                    v.owner_name.as_deref().unwrap_or("-")
                );
            }
        }
        Cmd::Config => {
            let o = overrides(g);
            let url = Config::resolve_url(&o);
            let tok = Config::resolve_token(&o);
            let v = json!({
                "url": url.as_ref().map(|u| &u.0), "url_source": url.as_ref().map(|u| &u.1),
                "token": tok.as_ref().map(|t| format!("{}… ({} chars)", &t.0[..t.0.len().min(4)], t.0.len())),
                "token_source": tok.as_ref().map(|t| &t.1),
                "embedded_url": config::embedded_url(),
                "config_dir": config::config_dir(), "data_dir": config::data_dir(),
                "ssh_config": cache::ssh_config_path(),
                "cached_vms": cache::all().iter().map(|c| c.vm_id.clone()).collect::<Vec<_>>(),
            });
            if g.json {
                print_json(&v);
            } else {
                for (k, val) in v.as_object().unwrap() {
                    println!(
                        "{k:<13} {}",
                        if val.is_string() {
                            val.as_str().unwrap().to_string()
                        } else {
                            val.to_string()
                        }
                    );
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn grant_line(g: &EgressGrant) -> String {
    let exp = match g.expires_in_secs() {
        Some(s) if s > 0 => format!("expires in {}", human_duration(s as u64)),
        Some(_) => "expiring".into(),
        None => "until revoked".into(),
    };
    format!("{:<12} {:<28} {:<20} {}", g.id, g.target(), exp, g.note)
}

fn print_egress(info: &EgressInfo) {
    let policy = |k: &str| info.policy.get(k).map(String::as_str).unwrap_or("?");
    println!(
        "{} ({}): internet {}, private networks {}",
        info.vm_id,
        info.guest_ip.as_deref().unwrap_or("-"),
        policy("internet"),
        if policy("private") == "grants" {
            "only through grants"
        } else {
            "open"
        }
    );
    println!(
        "grantable: {}   ({} of {} grants used)",
        if info.grantable.is_empty() {
            "none".to_string()
        } else {
            info.grantable.join(", ")
        },
        info.grants.len(),
        info.max_grants
    );
    if info.grants.is_empty() {
        println!("no grants");
    } else {
        println!("{:<12} {:<28} {:<20} NOTE", "ID", "TARGET", "EXPIRES");
        for g in &info.grants {
            println!("{}", grant_line(g));
        }
    }
}

/// Interactive `snark allow <vm>`: show current access, then read targets until an empty line.
fn prompt_targets(api: &Api, id: &str) -> Result<Vec<String>> {
    print_egress(&api.egress(id)?);
    eprintln!("\nenter targets as IP:PORT, IP:LOW-HIGH, optionally /udp; empty line to finish");
    let mut out = vec![];
    let stdin = io::stdin();
    loop {
        eprint!("allow> ");
        io::stderr().flush().ok();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        match GrantRequest::parse(&line) {
            Ok(_) => out.push(line.trim().to_string()),
            Err(e) => eprintln!("  {e}"),
        }
    }
    Ok(out)
}

fn read_secret(prompt: &str) -> Result<String> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        eprint!("{prompt}");
        io::stderr().flush().ok();
        // hide input if possible
        let _ = Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .status();
        let mut line = String::new();
        let r = stdin.lock().read_line(&mut line);
        let _ = Command::new("stty")
            .arg("echo")
            .stdin(std::process::Stdio::inherit())
            .status();
        eprintln!();
        r?;
        Ok(line.trim().to_string())
    } else {
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        Ok(line.trim().to_string())
    }
}
