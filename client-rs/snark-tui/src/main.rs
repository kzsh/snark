// SPDX-License-Identifier: Apache-2.0
//! snark-tui: live dashboard of snarkd VMs (jobs) and their states.

use clap::Parser;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};
use snark_core::{
    cache, human_duration, parse_duration, sanitize_terminal_text, Api, Config, CreateOutcome,
    CreateRequest, EgressInfo, GrantRequest, Overrides, Vm,
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "snark-tui",
    version,
    about = "Live dashboard for snarkd microVMs"
)]
struct Cli {
    /// Server URL [env: SNARK_URL]
    #[arg(long)]
    url: Option<String>,
    /// Extra CA certificate (PEM) [env: SNARK_CACERT]
    #[arg(long)]
    cacert: Option<PathBuf>,
    /// Skip TLS verification [env: SNARK_INSECURE=1]
    #[arg(long)]
    insecure: bool,
    /// Refresh interval in seconds (1s while any VM is transitioning)
    #[arg(long, default_value_t = 2)]
    interval: u64,
}

enum Msg {
    List(Result<Vec<Vm>, String>),
    Info(String),
    Error(String),
    Console(String, Result<String, String>),
    SshReady(Result<cache::Cached, String>),
    /// egress info for a VM, plus an optional status message (e.g. "allowed ...")
    Egress(String, Result<EgressInfo, String>, Option<String>),
    Whoami(String),
}

#[derive(PartialEq)]
enum Mode {
    Table,
    Console {
        id: String,
        text: String,
        scroll: u16,
    },
    ConfirmDelete(String),
    Create(Form),
    Egress(EgressPanel),
    Help,
}

/// Network access panel for one VM: list LAN grants, add (input line) and revoke.
#[derive(PartialEq)]
struct EgressPanel {
    id: String,
    info: Option<EgressInfo>,
    sel: usize,
    /// Some while typing a new grant: "IP:PORT[-PORT][/udp] [ttl]"
    input: Option<String>,
    /// text of an allow request in flight; put back into `input` if the server rejects it
    pending: Option<String>,
}

#[derive(PartialEq)]
struct Form {
    fields: Vec<(&'static str, String)>,
    focus: usize,
}

impl Form {
    fn new() -> Self {
        Form {
            fields: vec![
                ("name", String::new()),
                ("vcpus", String::new()),
                ("memory MiB", String::new()),
                ("disk GiB", String::new()),
                ("ttl seconds", String::new()),
            ],
            focus: 0,
        }
    }
    fn request(&self) -> Result<CreateRequest, String> {
        fn num<T: std::str::FromStr>(label: &str, s: &str) -> Result<Option<T>, String> {
            if s.trim().is_empty() {
                Ok(None)
            } else {
                s.trim()
                    .parse()
                    .map(Some)
                    .map_err(|_| format!("{label}: not a number"))
            }
        }
        let f = &self.fields;
        Ok(CreateRequest {
            name: Some(f[0].1.trim().to_string()).filter(|s| !s.is_empty()),
            vcpus: num("vcpus", &f[1].1)?,
            mem_mib: num("memory", &f[2].1)?,
            disk_gib: num("disk", &f[3].1)?,
            ttl_seconds: num("ttl", &f[4].1)?,
            image: None,
            env: None,
        })
    }
}

struct App {
    api: Api,
    tx: Sender<Msg>,
    vms: Vec<Vm>,
    state: TableState,
    selected_id: Option<String>,
    mode: Mode,
    last_refresh: Option<Instant>,
    last_attempt: Instant,
    refresh_err: Option<String>,
    refreshing: Arc<AtomicBool>,
    status: Option<(String, bool, Instant)>, // message, is_error, when
    pending_ssh: Option<cache::Cached>,
    interval: Duration,
    tick: usize,
    /// "admin" or the client name, once known
    identity: Option<String>,
}

impl App {
    fn spawn<F: FnOnce(&Api) -> Msg + Send + 'static>(&self, f: F) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(f(&api));
        });
    }

    fn refresh(&mut self) {
        if self.refreshing.swap(true, Ordering::SeqCst) {
            return;
        }
        self.last_attempt = Instant::now();
        let flag = self.refreshing.clone();
        let api = self.api.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = api.list().map_err(|e| e.to_string());
            flag.store(false, Ordering::SeqCst);
            let _ = tx.send(Msg::List(r));
        });
    }

    fn info(&mut self, m: impl Into<String>) {
        self.status = Some((m.into(), false, Instant::now()));
    }
    fn error(&mut self, m: impl Into<String>) {
        self.status = Some((m.into(), true, Instant::now()));
    }

    fn selected(&self) -> Option<&Vm> {
        self.state.selected().and_then(|i| self.vms.get(i))
    }

    fn select(&mut self, i: usize) {
        if self.vms.is_empty() {
            self.state.select(None);
            self.selected_id = None;
        } else {
            let i = i.min(self.vms.len() - 1);
            self.state.select(Some(i));
            self.selected_id = Some(self.vms[i].id.clone());
        }
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::List(Ok(vms)) => {
                self.vms = vms;
                self.last_refresh = Some(Instant::now());
                self.refresh_err = None;
                // keep the selection on the same VM across refreshes
                let idx = self
                    .selected_id
                    .as_ref()
                    .and_then(|id| self.vms.iter().position(|v| &v.id == id))
                    .or(self.state.selected())
                    .unwrap_or(0);
                self.select(idx);
            }
            Msg::List(Err(e)) => self.refresh_err = Some(e),
            Msg::Info(s) => {
                self.info(s);
                self.refresh();
            }
            Msg::Error(s) => {
                self.error(s);
                self.refresh();
            }
            Msg::Console(id, r) => match r {
                Ok(text) => {
                    let text = sanitize_terminal_text(&text);
                    self.status = None;
                    let lines = text.lines().count() as u16;
                    self.mode = Mode::Console {
                        id,
                        text,
                        scroll: lines.saturating_sub(20),
                    };
                }
                Err(e) => self.error(format!("console: {e}")),
            },
            Msg::Egress(id, r, note) => {
                if let Mode::Egress(p) = &mut self.mode {
                    if p.id == id {
                        match r {
                            Ok(info) => {
                                p.pending = None;
                                p.sel = p.sel.min(info.grants.len().saturating_sub(1));
                                p.info = Some(info);
                            }
                            Err(e) => {
                                p.input = p.pending.take().or(p.input.take());
                                self.status = Some((e, true, Instant::now()));
                                return;
                            }
                        }
                    }
                }
                if let Some(n) = note {
                    self.info(n);
                }
                self.refresh();
            }
            Msg::Whoami(s) => self.identity = Some(s),
            Msg::SshReady(Ok(c)) => self.pending_ssh = Some(c),
            Msg::SshReady(Err(e)) => self.error(format!("ssh: {e}")),
        }
    }

    /// Returns false to quit.
    fn on_key(&mut self, k: KeyEvent) -> bool {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return false;
        }
        match std::mem::replace(&mut self.mode, Mode::Table) {
            Mode::Table => return self.on_table_key(k),
            Mode::Help => {} // any key closes help
            Mode::ConfirmDelete(id) => {
                if matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.info(format!("deleting {id}..."));
                    self.spawn(move |api| match api.delete(&id) {
                        Ok(_) => {
                            let _ = cache::remove(&id);
                            Msg::Info(format!("{id} deleted"))
                        }
                        Err(e) => Msg::Error(format!("delete {id}: {e}")),
                    });
                } else {
                    self.info("delete cancelled");
                }
            }
            Mode::Console {
                id,
                text,
                mut scroll,
            } => {
                let max = text.lines().count() as u16;
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('l') => return true,
                    KeyCode::Up | KeyCode::Char('k') => scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => scroll = (scroll + 1).min(max),
                    KeyCode::PageUp => scroll = scroll.saturating_sub(20),
                    KeyCode::PageDown | KeyCode::Char(' ') => scroll = (scroll + 20).min(max),
                    KeyCode::Home | KeyCode::Char('g') => scroll = 0,
                    KeyCode::End | KeyCode::Char('G') => scroll = max.saturating_sub(20),
                    KeyCode::Char('r') => {
                        let id2 = id.clone();
                        self.spawn(move |api| {
                            Msg::Console(id2.clone(), api.console(&id2).map_err(|e| e.to_string()))
                        });
                    }
                    _ => {}
                }
                self.mode = Mode::Console { id, text, scroll };
            }
            Mode::Egress(p) => return self.on_egress_key(k, p),
            Mode::Create(mut form) => match k.code {
                KeyCode::Esc => self.info("create cancelled"),
                KeyCode::Enter => match form.request() {
                    Ok(req) => {
                        self.info("creating VM...");
                        self.spawn(move |api| match api.create(&req, None) {
                            Ok(CreateOutcome::Pending(vm))
                            | Ok(CreateOutcome::Ready { vm, .. }) => {
                                Msg::Info(format!("{} {}", vm.id, vm.status))
                            }
                            Err(e) => Msg::Error(format!("create: {e}")),
                        });
                    }
                    Err(e) => {
                        self.error(e);
                        self.mode = Mode::Create(form);
                    }
                },
                KeyCode::Tab | KeyCode::Down => {
                    form.focus = (form.focus + 1) % form.fields.len();
                    self.mode = Mode::Create(form);
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.focus = (form.focus + form.fields.len() - 1) % form.fields.len();
                    self.mode = Mode::Create(form);
                }
                KeyCode::Backspace => {
                    form.fields[form.focus].1.pop();
                    self.mode = Mode::Create(form);
                }
                KeyCode::Char(c) => {
                    if form.fields[form.focus].1.len() < 64 {
                        form.fields[form.focus].1.push(c);
                    }
                    self.mode = Mode::Create(form);
                }
                _ => self.mode = Mode::Create(form),
            },
        }
        true
    }

    fn load_egress(&self, id: &str, note: Option<String>) {
        let id = id.to_string();
        self.spawn(move |api| {
            let r = api
                .egress(&id)
                .map_err(|e| format!("network access {id}: {e}"));
            Msg::Egress(id, r, note)
        });
    }

    fn on_egress_key(&mut self, k: KeyEvent, mut p: EgressPanel) -> bool {
        if let Some(mut input) = p.input.take() {
            match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    // "IP:PORT[/udp] [ttl]"
                    let mut words = input.split_whitespace();
                    let spec = words.next().unwrap_or("");
                    let ttl = words.next().map(parse_duration).transpose();
                    match (GrantRequest::parse(spec), ttl, words.next()) {
                        (Ok(mut req), Ok(ttl), None) => {
                            req.ttl_seconds = ttl;
                            req.note = "snark-tui".into();
                            p.pending = Some(input.clone());
                            let id = p.id.clone();
                            self.info(format!("allowing {spec}..."));
                            self.spawn(move |api| match api.grant(&id, &req) {
                                Ok((g, info)) => Msg::Egress(
                                    id,
                                    Ok(info),
                                    Some(format!("allowed {} ({})", g.target(), g.id)),
                                ),
                                Err(e) => Msg::Egress(id, Err(format!("allow: {e}")), None),
                            });
                        }
                        (Err(e), _, _) | (_, Err(e), _) => {
                            self.error(e);
                            p.input = Some(input);
                        }
                        (_, _, Some(_)) => {
                            self.error("expected: IP:PORT[/udp] [ttl]");
                            p.input = Some(input);
                        }
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                    p.input = Some(input);
                }
                KeyCode::Char(c) => {
                    if input.len() < 64 {
                        input.push(c);
                    }
                    p.input = Some(input);
                }
                _ => p.input = Some(input),
            }
            self.mode = Mode::Egress(p);
            return true;
        }
        let n = p.info.as_ref().map(|i| i.grants.len()).unwrap_or(0);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Up | KeyCode::Char('k') => p.sel = p.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => p.sel = (p.sel + 1).min(n.saturating_sub(1)),
            KeyCode::Char('a') | KeyCode::Char('n') | KeyCode::Char('+') => {
                p.input = Some(String::new())
            }
            KeyCode::Char('r') => self.load_egress(&p.id, None),
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Char('-') => {
                if let Some(g) = p.info.as_ref().and_then(|i| i.grants.get(p.sel)).cloned() {
                    let id = p.id.clone();
                    self.info(format!("revoking {}...", g.target()));
                    self.spawn(move |api| match api.revoke(&id, Some(&g.id)) {
                        Ok(info) => {
                            Msg::Egress(id, Ok(info), Some(format!("revoked {}", g.target())))
                        }
                        Err(e) => Msg::Egress(id, Err(format!("revoke: {e}")), None),
                    });
                }
            }
            _ => {}
        }
        self.mode = Mode::Egress(p);
        true
    }

    fn on_table_key(&mut self, k: KeyEvent) -> bool {
        let sel = self.selected().cloned();
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Up | KeyCode::Char('k') => {
                self.select(self.state.selected().unwrap_or(0).saturating_sub(1))
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.select(self.state.selected().map(|i| i + 1).unwrap_or(0))
            }
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(usize::MAX),
            KeyCode::Char('r') => {
                self.refresh();
                self.info("refreshing");
            }
            KeyCode::Char('?') | KeyCode::Char('h') => self.mode = Mode::Help,
            KeyCode::Char('c') | KeyCode::Char('n') => self.mode = Mode::Create(Form::new()),
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(v) = sel {
                    self.mode = Mode::ConfirmDelete(v.id);
                }
            }
            KeyCode::Char('s') => {
                if let Some(v) = sel {
                    let id = v.id.clone();
                    match v.status.as_str() {
                        "running" => {
                            self.info(format!("stopping {id}..."));
                            self.spawn(move |api| match api.stop(&id) {
                                Ok(_) => Msg::Info(format!("{id} stopping")),
                                Err(e) => Msg::Error(format!("stop {id}: {e}")),
                            });
                        }
                        "stopped" | "failed" => {
                            self.info(format!("starting {id}..."));
                            self.spawn(move |api| match api.start(&id) {
                                Ok(_) => Msg::Info(format!("{id} starting")),
                                Err(e) => Msg::Error(format!("start {id}: {e}")),
                            });
                        }
                        s => self.error(format!("{id} is {s}")),
                    }
                }
            }
            KeyCode::Char('a') => {
                if let Some(v) = sel {
                    self.mode = Mode::Egress(EgressPanel {
                        id: v.id.clone(),
                        info: None,
                        sel: 0,
                        input: None,
                        pending: None,
                    });
                    self.load_egress(&v.id, None);
                }
            }
            KeyCode::Char('l') => {
                if let Some(v) = sel {
                    let id = v.id.clone();
                    self.info(format!("loading console for {id}..."));
                    self.spawn(move |api| {
                        Msg::Console(id.clone(), api.console(&id).map_err(|e| e.to_string()))
                    });
                }
            }
            KeyCode::Enter | KeyCode::Char('o') => {
                if let Some(v) = sel {
                    if v.status != "running" {
                        self.error(format!("{} is {}, not running", v.id, v.status));
                    } else if let Some(c) = cache::load(&v.id) {
                        self.pending_ssh = Some(c);
                    } else {
                        let (id, name) = (v.id.clone(), v.name().to_string());
                        self.info(format!("fetching credentials for {id}..."));
                        self.spawn(move |api| {
                            Msg::SshReady(
                                api.credentials(&id, 60)
                                    .and_then(|c| cache::save(&c, &name))
                                    .map_err(|e| e.to_string()),
                            )
                        });
                    }
                }
            }
            _ => {}
        }
        true
    }
}

// ---------------------------------------------------------------------------------------------
fn status_style(s: &str) -> Style {
    match s {
        "running" => Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        "failed" => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        "stopped" => Style::new().fg(Color::DarkGray),
        "deleting" => Style::new().fg(Color::Magenta),
        _ => Style::new().fg(Color::Yellow),
    }
}

const SPIN: [&str; 4] = ["◐", "◓", "◑", "◒"];

fn ui(f: &mut Frame, app: &mut App) {
    let [header, body, details, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(11),
        Constraint::Length(1),
    ])
    .areas(f.area());

    // header
    let count = |s: &str| app.vms.iter().filter(|v| v.status == s).count();
    let busy = app.vms.iter().filter(|v| v.is_transitional()).count();
    let age = app
        .last_refresh
        .map(|t| format!("{}s ago", t.elapsed().as_secs()))
        .unwrap_or("never".into());
    let mut h = vec![
        Span::styled(
            " snark ",
            Style::new().bg(Color::Blue).fg(Color::White).bold(),
        ),
        Span::raw(format!(
            " {} as {}  ",
            app.api.config.url,
            app.identity.as_deref().unwrap_or("…")
        )),
        Span::styled(
            format!("{} running", count("running")),
            status_style("running"),
        ),
        Span::raw("  "),
        Span::styled(format!("{busy} busy"), status_style("provisioning")),
        Span::raw("  "),
        Span::styled(
            format!("{} failed", count("failed")),
            status_style("failed"),
        ),
        Span::raw(format!("  {} stopped   refreshed {age}", count("stopped"))),
    ];
    if let Some(e) = &app.refresh_err {
        h.push(Span::styled(
            format!("   refresh error: {e}"),
            Style::new().fg(Color::Red),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(h)), header);

    // table
    let rows: Vec<Row> = app
        .vms
        .iter()
        .map(|v| {
            let mark = if v.is_transitional() {
                SPIN[app.tick % SPIN.len()]
            } else {
                " "
            };
            let ttl = match v.expires_in_secs() {
                Some(s) if s > 0 => human_duration(s as u64),
                Some(_) => "now".into(),
                None => "-".into(),
            };
            Row::new(vec![
                Cell::from(mark).style(status_style(&v.status)),
                Cell::from(v.id.clone()),
                Cell::from(v.name().to_string()),
                Cell::from(v.status.clone()).style(status_style(&v.status)),
                Cell::from(v.ssh_endpoint().unwrap_or("-".into())),
                Cell::from(format!("{}c/{}M/{}G", v.vcpus, v.mem_mib, v.disk_gib)),
                Cell::from(v.age_secs().map(human_duration).unwrap_or_default()),
                Cell::from(ttl),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(1),
            Constraint::Length(14),
            Constraint::Min(10),
            Constraint::Length(13),
            Constraint::Length(22),
            Constraint::Length(13),
            Constraint::Length(5),
            Constraint::Length(5),
        ],
    )
    .header(
        Row::new(["", "ID", "NAME", "STATUS", "SSH", "SIZE", "AGE", "TTL"])
            .style(Style::new().bold().underlined()),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" VMs ({}) ", app.vms.len())),
    )
    .row_highlight_style(
        Style::new()
            .bg(Color::Rgb(40, 44, 60))
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▶ ");
    f.render_stateful_widget(table, body, &mut app.state);
    if app.vms.is_empty() {
        let msg = if app.last_refresh.is_none() {
            "loading..."
        } else {
            "no VMs - press c to create one"
        };
        f.render_widget(
            Paragraph::new(msg).dark_gray().centered(),
            body.inner(ratatui::layout::Margin::new(2, 2)),
        );
    }

    // details
    let d: Text = match app.selected() {
        None => Text::from(""),
        Some(v) => {
            let kv = |k: &str, val: String| {
                Line::from(vec![
                    Span::styled(format!("{k:<10}"), Style::new().dark_gray()),
                    Span::raw(val),
                ])
            };
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(v.id.clone(), Style::new().bold()),
                    Span::raw(if v.name().is_empty() {
                        String::new()
                    } else {
                        format!("  ({})", v.name())
                    }),
                    Span::raw("  "),
                    Span::styled(v.status.clone(), status_style(&v.status)),
                    Span::raw(
                        v.boot_seconds
                            .map(|b| format!("  booted in {b:.1}s"))
                            .unwrap_or_default(),
                    ),
                ]),
                kv(
                    "image",
                    format!(
                        "{}   {} vcpu, {} MiB, {} GiB",
                        v.image.as_deref().unwrap_or("-"),
                        v.vcpus,
                        v.mem_mib,
                        v.disk_gib
                    ),
                ),
                kv(
                    "ssh",
                    format!(
                        "{}  user {}   guest ip {}",
                        v.ssh_endpoint().unwrap_or("-".into()),
                        v.user.as_deref().unwrap_or("-"),
                        v.guest_ip.as_deref().unwrap_or("-")
                    ),
                ),
                kv(
                    "connect",
                    if cache::load(&v.id).is_some() {
                        format!("snark ssh {}   (credentials cached)", v.id)
                    } else {
                        format!("snark ssh {}   (Enter here)", v.id)
                    },
                ),
                kv("owner", v.owner_name.clone().unwrap_or_else(|| "-".into())),
                kv(
                    "lan",
                    if v.egress.is_empty() {
                        "no access   (a: manage)".to_string()
                    } else {
                        let t: Vec<String> = v.egress.iter().map(|g| g.target()).collect();
                        format!("{}   (a: manage)", t.join(", "))
                    },
                ),
                kv(
                    "expires",
                    match v.expires_in_secs() {
                        Some(s) if s > 0 => format!("in {}", human_duration(s as u64)),
                        Some(_) => "now".into(),
                        None => "never (no ttl)".into(),
                    },
                ),
            ];
            if let Some(e) = &v.error {
                lines.push(Line::from(vec![
                    Span::styled("error     ", Style::new().red()),
                    Span::styled(e.clone(), Style::new().red()),
                ]));
            }
            Text::from(lines)
        }
    };
    f.render_widget(
        Paragraph::new(d)
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title(" details ")),
        details,
    );

    // footer
    let footer_line = match &app.status {
        Some((m, err, t)) if t.elapsed() < Duration::from_secs(8) => {
            Line::from(Span::styled(format!(" {m}"), if *err { Style::new().red().bold() } else { Style::new().cyan() }))
        }
        _ => Line::from(
            " ↑↓ select  ⏎ ssh  c create  s start/stop  d delete  a lan access  l console  r refresh  ? help  q quit".dark_gray(),
        ),
    };
    f.render_widget(Paragraph::new(footer_line), footer);

    // overlays
    match &app.mode {
        Mode::Table => {}
        Mode::Help => {
            let area = popup(f.area(), 66, 17);
            let t = "\n  ↑/↓ j/k   select VM\n  Enter/o   ssh into VM (TUI resumes on exit)\n  c / n     create VM (form)\n  s         start / stop\n  d / Del   delete (confirm)\n  a         LAN access: allow / revoke ip:port grants\n  l         console + provisioning log\n  r         refresh now\n  q / Esc   quit\n\n  States refresh every interval (1s while any VM is busy).\n  Spinner = busy: queued/provisioning/starting/stopping/deleting";
            f.render_widget(Clear, area);
            f.render_widget(
                Paragraph::new(t).block(Block::bordered().title(" help ")),
                area,
            );
        }
        Mode::ConfirmDelete(id) => {
            let area = popup(f.area(), 50, 5);
            f.render_widget(Clear, area);
            f.render_widget(
                Paragraph::new(format!("\n Delete {id} and all its data?  y / N"))
                    .bold()
                    .block(Block::bordered().red().title(" confirm ")),
                area,
            );
        }
        Mode::Create(form) => {
            let area = popup(f.area(), 52, form.fields.len() as u16 + 6);
            let mut lines = vec![
                Line::from(" empty = server default".dark_gray()),
                Line::from(""),
            ];
            for (i, (label, val)) in form.fields.iter().enumerate() {
                let focus = i == form.focus;
                lines.push(Line::from(vec![
                    Span::raw(if focus { " ▶ " } else { "   " }),
                    Span::styled(format!("{label:<12}"), Style::new().dark_gray()),
                    Span::styled(
                        format!("{val}{}", if focus { "▏" } else { "" }),
                        if focus {
                            Style::new().bold()
                        } else {
                            Style::new()
                        },
                    ),
                ]));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(
                " Tab/↑↓ move   Enter create   Esc cancel".dark_gray(),
            ));
            f.render_widget(Clear, area);
            f.render_widget(
                Paragraph::new(lines).block(Block::bordered().title(" create VM ")),
                area,
            );
        }
        Mode::Egress(p) => render_egress(f, p),
        Mode::Console { id, text, scroll } => {
            let area = f.area().inner(ratatui::layout::Margin::new(2, 1));
            f.render_widget(Clear, area);
            f.render_widget(
                Paragraph::new(text.as_str())
                    .scroll((*scroll, 0))
                    .block(Block::bordered().title(format!(
                        " console {id}  (↑↓ PgUp/PgDn g/G scroll, r reload, Esc close) "
                    ))),
                area,
            );
        }
    }
}

fn render_egress(f: &mut Frame, p: &EgressPanel) {
    let n = p.info.as_ref().map(|i| i.grants.len()).unwrap_or(0) as u16;
    let area = popup(f.area(), 80, n.max(1) + 10);
    let dim = Style::new().dark_gray();
    let mut lines: Vec<Line> = vec![];
    match &p.info {
        None => lines.push(Line::from(" loading...".dark_gray())),
        Some(info) => {
            let private = info.policy.get("private").map(String::as_str);
            lines.push(Line::from(vec![
                Span::styled(" internet ", dim),
                Span::raw(info.policy.get("internet").cloned().unwrap_or_default()),
                Span::styled("   private networks ", dim),
                Span::raw(if private == Some("grants") {
                    "only through grants"
                } else {
                    "open"
                }),
                Span::styled("   grantable ", dim),
                Span::raw(if info.grantable.is_empty() {
                    "none".to_string()
                } else {
                    info.grantable.join(", ")
                }),
                Span::styled(
                    format!("   {}/{} used", info.grants.len(), info.max_grants),
                    dim,
                ),
            ]));
            lines.push(Line::from(""));
            if info.grants.is_empty() {
                lines.push(Line::from(" no LAN access granted".dark_gray()));
            }
            for (i, g) in info.grants.iter().enumerate() {
                let exp = match g.expires_in_secs() {
                    Some(s) if s > 0 => format!("expires in {}", human_duration(s as u64)),
                    Some(_) => "expiring".into(),
                    None => "until revoked".into(),
                };
                let row = format!("{:<26} {:<18} {:<11} {}", g.target(), exp, g.id, g.note);
                lines.push(if i == p.sel && p.input.is_none() {
                    Line::from(Span::styled(
                        format!("▶{row}"),
                        Style::new().bg(Color::Rgb(40, 44, 60)).bold(),
                    ))
                } else {
                    Line::from(format!(" {row}"))
                });
            }
        }
    }
    lines.push(Line::from(""));
    match &p.input {
        Some(s) => {
            lines.push(Line::from(vec![
                Span::styled(" allow ", Style::new().cyan().bold()),
                Span::styled(format!("{s}▏"), Style::new().bold()),
            ]));
            lines.push(Line::from(
                " IP:PORT or IP:LOW-HIGH, /udp for UDP, optional ttl:  10.0.0.5:445 2h".dark_gray(),
            ));
            lines.push(Line::from(" Enter allow   Esc cancel".dark_gray()));
        }
        None => {
            lines.push(Line::from(""));
            lines.push(Line::from(""));
            lines.push(Line::from(
                " a allow   d revoke   ↑↓ select   r reload   Esc close".dark_gray(),
            ));
        }
    }
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(format!(" LAN access {} ", p.id))),
        area,
    );
}

fn popup(area: Rect, w: u16, h: u16) -> Rect {
    let [v] = Layout::vertical([Constraint::Length(h)])
        .flex(Flex::Center)
        .areas(area);
    let [r] = Layout::horizontal([Constraint::Length(w)])
        .flex(Flex::Center)
        .areas(v);
    r
}

fn run(mut terminal: DefaultTerminal, mut app: App, rx: Receiver<Msg>) -> std::io::Result<()> {
    app.refresh();
    app.spawn(|api| {
        Msg::Whoami(
            api.whoami()
                .map(|w| w.label())
                .unwrap_or_else(|_| "?".into()),
        )
    });
    let mut last_tick = Instant::now();
    loop {
        terminal.draw(|f| ui(f, &mut app))?;
        while let Ok(m) = rx.try_recv() {
            app.handle(m);
        }
        if let Some(c) = app.pending_ssh.take() {
            ratatui::restore();
            println!(
                "connecting to {} ({}:{})... exit the shell to return to snark-tui",
                c.vm_id, c.host, c.port
            );
            cache::agent_ensure(std::slice::from_ref(&c));
            let st = Command::new("ssh")
                .args(cache::ssh_args(&c, &[], &[]))
                .status();
            terminal = ratatui::init();
            terminal.clear()?;
            match st {
                Ok(s) if s.success() => app.info(format!("ssh session to {} ended", c.vm_id)),
                Ok(s) => app.error(format!("ssh to {} exited with {s}", c.vm_id)),
                Err(e) => app.error(format!("could not run ssh: {e}")),
            }
            app.refresh();
        }
        let busy = app.vms.iter().any(|v| v.is_transitional());
        let every = if busy {
            Duration::from_secs(1)
        } else {
            app.interval
        };
        if app.last_attempt.elapsed() >= every {
            app.refresh();
        }
        if last_tick.elapsed() >= Duration::from_millis(250) {
            app.tick += 1;
            last_tick = Instant::now();
        }
        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press && !app.on_key(k) {
                    return Ok(());
                }
            }
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let o = Overrides {
        url: cli.url,
        token: None,
        cacert: cli.cacert,
        insecure: cli.insecure,
    };
    let api = match Config::resolve(o).and_then(Api::new) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("snark-tui: {e}");
            std::process::exit(1);
        }
    };
    let (tx, rx) = channel();
    let app = App {
        api,
        tx,
        vms: vec![],
        state: TableState::default(),
        selected_id: None,
        mode: Mode::Table,
        last_refresh: None,
        last_attempt: Instant::now() - Duration::from_secs(3600),
        refresh_err: None,
        refreshing: Arc::new(AtomicBool::new(false)),
        status: None,
        pending_ssh: None,
        interval: Duration::from_secs(cli.interval.max(1)),
        tick: 0,
        identity: None,
    };
    let terminal = ratatui::init();
    let r = run(terminal, app, rx);
    ratatui::restore();
    if let Err(e) = r {
        eprintln!("snark-tui: {e}");
        std::process::exit(1);
    }
}
