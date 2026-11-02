// SPDX-License-Identifier: Apache-2.0
//! fcvm: command-line client for the fcvmd Firecracker microVM API.

use clap::{Args, Parser, Subcommand};
use fcvm_core::{
    cache, config, human_duration, parse_duration, Api, Config, CreateOutcome, CreateRequest,
    EgressGrant, EgressInfo, Error, GrantRequest, Overrides, Result, Vm,
};
use serde_json::{json, Value};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

#[derive(Parser)]
#[command(
    name = "fcvm",
    version,
    about = "Create and use Firecracker Debian microVMs via an fcvmd server"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct Global {
    /// Server URL [env: FCVM_URL] (default: ~/.config/fcvm/url, or the server this binary came from)
    #[arg(long, global = true)]
    url: Option<String>,
    /// API token [env: FCVM_TOKEN] (prefer ~/.config/fcvm/token or the env var; argv is visible in ps)
    #[arg(long, global = true, hide = true)]
    token: Option<String>,
    /// Extra CA certificate (PEM) for self-signed servers [env: FCVM_CACERT]
    #[arg(long, global = true)]
    cacert: Option<PathBuf>,
    /// Skip TLS certificate verification [env: FCVM_INSECURE=1]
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
        vm: String,
        #[arg(long, default_value_t = 0)]
        wait: u64,
    },
    /// Fetch credentials (waits until running) and cache them locally
    Creds {
        vm: String,
        #[arg(long, default_value_t = 300)]
        wait: u64,
        /// Include the private key in --json output
        #[arg(long)]
        show_key: bool,
    },
    /// SSH into a VM (multiplexed). `fcvm ssh vm uname -a` | `fcvm ssh vm -L 8080:localhost:80` | `fcvm ssh vm -o X -- cmd`
    Ssh {
        vm: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print ssh_config for cached VMs (or one VM); the same is kept in ~/.local/share/fcvm/ssh_config
    SshConfig { vm: Option<String> },
    /// Show provisioning log + serial console
    Console { vm: String },
    /// Start a stopped VM
    Start {
        vm: String,
        #[arg(long, default_value_t = 120)]
        wait: u64,
    },
    /// Stop a running VM (keeps disk, credentials and port)
    Stop {
        vm: String,
        #[arg(long, default_value_t = 60)]
        wait: u64,
    },
    /// Delete a VM and its local cached credentials
    #[command(alias = "rm")]
    Delete { vms: Vec<String> },
    /// Allow a VM to connect to LAN addresses: `fcvm allow vm 10.0.0.5:445 10.0.0.9:5353/udp`.
    /// Without targets (on a terminal), prompts for them
    Allow {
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
        vm: String,
        grants: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Show a VM's network access: LAN grants, policy and grantable networks
    #[command(alias = "rules")]
    Grants { vm: String },
    /// List available images
    Images,
    /// Save the API token (read from stdin) and optionally the server URL
    Login {
        /// Token value (default: read from stdin / prompt)
        #[arg(long)]
        with_token: Option<String>,
    },
    /// Show the resolved configuration
    Config,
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
    /// Return immediately (async job); follow with `fcvm status <id> --wait 120` / `fcvm creds <id>`
    #[arg(long)]
    no_wait: bool,
    /// Max seconds to wait for the VM to become ready
    #[arg(long, default_value_t = 300)]
    timeout: u64,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("fcvm: {e}");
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

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn vm_line(v: &Vm) -> String {
    let ssh = v.ssh_endpoint().unwrap_or_else(|| "-".into());
    let size = format!("{}cpu/{}M/{}G", v.vcpus, v.mem_mib, v.disk_gib);
    let age = v.age_secs().map(human_duration).unwrap_or_default();
    let ttl = match v.expires_in_secs() {
        Some(s) if s > 0 => format!("ttl {}", human_duration(s as u64)),
        Some(_) => "expiring".into(),
        None => String::new(),
    };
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

fn cached_json(c: &cache::Cached, creds: Option<&fcvm_core::Credentials>, show_key: bool) -> Value {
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
    println!("ssh:       fcvm ssh {}", c.vm_id);
    println!(
        "plain ssh: ssh -F {} {}",
        cache::ssh_config_path().display(),
        c.vm_id
    );
    println!("key:       {}", c.key_path().display());
}

fn run(cli: Cli) -> Result<ExitCode> {
    let g = &cli.global;
    match cli.cmd {
        Cmd::Create(a) => {
            let api = api(g)?;
            let req = CreateRequest {
                image: a.image,
                vcpus: a.vcpus,
                mem_mib: a.mem,
                disk_gib: a.disk,
                ttl_seconds: a.ttl,
                name: a.name.clone(),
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
                            "follow: fcvm status {} --wait 120   then: fcvm creds {}",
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
            let vms = api(g)?.list()?;
            if g.json {
                print_json(&json!({"vms": vms}));
            } else if vms.is_empty() {
                println!("no VMs");
            } else {
                println!(
                    "{:<14} {:<13} {:<16} {:<24} {:<16} {:>5}",
                    "ID", "STATUS", "NAME", "SSH", "SIZE", "AGE"
                );
                for v in &vms {
                    println!("{}", vm_line(v));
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
        Cmd::Creds { vm, wait, show_key } => {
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
        Cmd::Ssh { vm, args } => {
            let c = match cache::find(&vm) {
                Some(c) => c,
                None => {
                    let api = api(g)?;
                    let id = api.resolve(&vm)?;
                    let creds = api.credentials(&id, 300)?;
                    let name = api
                        .get(&id, 0)
                        .map(|v| v.name().to_string())
                        .unwrap_or_default();
                    cache::save(&creds, &name)?
                }
            };
            // clap swallows a `--` placed directly after the VM; recover it from the raw argv so
            // `fcvm ssh vm -- -cmd` still means "remote command"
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
                        Error::msg(format!("{v} not cached; run `fcvm creds {v}` first"))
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
        Cmd::Delete { vms } => {
            if vms.is_empty() {
                return Err(Error::msg("usage: fcvm delete <vm>..."));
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
                        "usage: fcvm allow <vm> IP:PORT[/udp]... [--ttl 1h] [--note TEXT]",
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
                        "usage: fcvm revoke <vm> <grant-id|IP:PORT[/udp]>... | --all",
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
                            "{id} has no grant matching '{spec}' (see `fcvm grants {vm}`)"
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
        Cmd::Login { with_token } => {
            let token = match with_token {
                Some(t) => t,
                None => read_token()?,
            };
            if token.trim().len() < 32 {
                return Err(Error::msg(
                    "that does not look like an fcvmd token (expected 64 hex chars)",
                ));
            }
            let mut o = overrides(g);
            o.token = Some(token.trim().to_string());
            let cfg = Config::resolve(o)?;
            let api = Api::new(cfg.clone())?;
            api.images()?; // verifies URL, TLS and token
            config::save_login(g.url.as_deref(), &cfg.token)?;
            println!(
                "logged in to {} (token saved to {})",
                cfg.url,
                config::config_dir().join("token").display()
            );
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

/// Interactive `fcvm allow <vm>`: show current access, then read targets until an empty line.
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

fn read_token() -> Result<String> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        eprint!("API token: ");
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
