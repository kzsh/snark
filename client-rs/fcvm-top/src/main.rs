// SPDX-License-Identifier: Apache-2.0
//! fcvm-top: btop-style live monitor for an fcvmd microVM host. Run on the server (sudo).

mod collect;

use clap::Parser;
use collect::{Collector, ServerConf, Snapshot, VmRow};
use fcvm_core::{human_duration, sanitize_terminal_text, Api, Config};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Cell, Clear, Gauge, Paragraph, Row, Sparkline, Table, TableState, Wrap,
};
use ratatui::Frame;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "fcvm-top",
    version,
    about = "Live monitor for the fcvmd microVM host (run with sudo)"
)]
struct Cli {
    /// Server config
    #[arg(long, default_value = "/etc/microvm/microvm.conf")]
    conf: PathBuf,
    /// Sample interval in milliseconds
    #[arg(long, default_value_t = 1000)]
    interval: u64,
}

const HIST: usize = 120;

enum Msg {
    Snap(Box<Snapshot>),
    Action(Result<String, String>),
}

#[derive(PartialEq)]
enum Pane {
    Details,
    Console,
}

#[derive(PartialEq)]
enum Mode {
    Normal,
    Confirm(String, &'static str), // vm id, action
    Help,
}

struct App {
    conf: ServerConf,
    snap: Snapshot,
    have_snap: bool,
    state: TableState,
    selected: Option<String>,
    cpu_hist: VecDeque<u64>,
    net_hist: VecDeque<u64>,
    vm_cpu_hist: HashMap<String, VecDeque<u64>>,
    journal: Arc<Mutex<VecDeque<String>>>,
    show_access: bool,
    pane: Pane,
    mode: Mode,
    api: Option<Api>,
    api_err: Option<String>,
    status: Option<(String, bool, Instant)>,
    tx: Sender<Msg>,
}

fn push(h: &mut VecDeque<u64>, v: u64) {
    if h.len() >= HIST {
        h.pop_front();
    }
    h.push_back(v);
}

impl App {
    fn on_snap(&mut self, s: Snapshot) {
        push(&mut self.cpu_hist, s.cpu_pct.round() as u64);
        let br = self.conf.get("BRIDGE", "fcbr0");
        let vmnet: f64 = s
            .ifaces
            .iter()
            .filter(|i| i.0 == br)
            .map(|i| i.1 + i.2)
            .sum();
        push(&mut self.net_hist, vmnet as u64);
        for r in &s.vms {
            push(
                self.vm_cpu_hist.entry(r.id.clone()).or_default(),
                r.cpu_pct.round() as u64,
            );
        }
        self.vm_cpu_hist
            .retain(|k, _| s.vms.iter().any(|r| &r.id == k));
        self.snap = s;
        self.have_snap = true;
        let idx = self
            .selected
            .as_ref()
            .and_then(|id| self.snap.vms.iter().position(|r| &r.id == id))
            .or(self.state.selected())
            .unwrap_or(0);
        self.select(idx);
    }

    fn select(&mut self, i: usize) {
        if self.snap.vms.is_empty() {
            self.state.select(None);
            self.selected = None;
        } else {
            let i = i.min(self.snap.vms.len() - 1);
            self.state.select(Some(i));
            self.selected = Some(self.snap.vms[i].id.clone());
        }
    }

    fn sel(&self) -> Option<&VmRow> {
        self.state.selected().and_then(|i| self.snap.vms.get(i))
    }

    fn msg(&mut self, m: impl Into<String>, err: bool) {
        self.status = Some((m.into(), err, Instant::now()));
    }

    fn action(&mut self, id: String, what: &'static str) {
        let Some(api) = self.api.clone() else {
            let e = self.api_err.clone().unwrap_or_default();
            self.msg(format!("actions unavailable: {e}"), true);
            return;
        };
        self.msg(format!("{what} {id}..."), false);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let r = match what {
                "stop" => api.stop(&id).map(|v| format!("{} {}", v.id, v.status)),
                "start" => api.start(&id).map(|v| format!("{} {}", v.id, v.status)),
                "delete" => api.delete(&id).map(|v| format!("{} {}", v.id, v.status)),
                "restart" => api
                    .stop(&id)
                    .and_then(|_| api.get(&id, 60))
                    .and_then(|_| api.start(&id))
                    .map(|v| format!("{} {}", v.id, v.status)),
                _ => Ok(String::new()),
            };
            let _ = tx.send(Msg::Action(r.map_err(|e| format!("{what} {id}: {e}"))));
        });
    }
}

/// Admin API client: token from the server's token file, loopback connection.
fn admin_api(conf: &ServerConf) -> Result<Api, String> {
    let tf = conf.get("TOKEN_FILE", "/etc/microvm/api-token");
    let token = std::fs::read_to_string(&tf).map_err(|e| format!("{tf}: {e} (run with sudo)"))?;
    let cfg = Config {
        url: format!("https://127.0.0.1:{}", conf.num("API_PORT", 8443)),
        token: token.trim().to_string(),
        cacert: None,
        insecure: true, // loopback to our own daemon; the cert is issued for the public name
        url_source: "server config".into(),
        token_source: tf,
    };
    Api::new(cfg).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
fn bytes(n: f64) -> String {
    let u = ["B", "K", "M", "G", "T"];
    let mut v = n;
    let mut i = 0;
    while v >= 1024.0 && i < u.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{v:.0}{}", u[i])
    } else {
        format!("{v:.1}{}", u[i])
    }
}

/// compact: "1.0G", "10G", "512M"
fn short_bytes(n: f64) -> String {
    let u = ["B", "K", "M", "G", "T"];
    let mut v = n;
    let mut i = 0;
    while v >= 1024.0 && i < u.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 10.0 || i == 0 {
        format!("{v:.0}{}", u[i])
    } else {
        format!("{v:.1}{}", u[i])
    }
}

fn rate(n: f64) -> String {
    format!("{}/s", bytes(n))
}

fn status_style(s: &str) -> Style {
    match s {
        "running" | "active" => Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        "failed" => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        "stopped" | "inactive" => Style::new().fg(Color::DarkGray),
        "deleting" => Style::new().fg(Color::Magenta),
        "orphan" => Style::new().fg(Color::Red).add_modifier(Modifier::REVERSED),
        _ => Style::new().fg(Color::Yellow),
    }
}

fn pct_color(p: f64) -> Color {
    if p < 50.0 {
        Color::Green
    } else if p < 80.0 {
        Color::Yellow
    } else {
        Color::Red
    }
}

const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn ui(f: &mut Frame, app: &mut App) {
    let [top, mid, bottom, footer] = Layout::vertical([
        Constraint::Length(11),
        Constraint::Min(6),
        Constraint::Length(14),
        Constraint::Length(1),
    ])
    .areas(f.area());
    let [host, svc] = Layout::horizontal([Constraint::Min(50), Constraint::Length(46)]).areas(top);
    let s = &app.snap;

    // ---- host ----
    let hb = Block::bordered().title(Line::from(vec![
        " host ".bold(),
        Span::raw(format!(
            "up {}  load {:.2} {:.2} {:.2} ",
            human_duration(s.uptime_s),
            s.load.0,
            s.load.1,
            s.load.2
        ))
        .dark_gray(),
    ]));
    let inner = hb.inner(host);
    f.render_widget(hb, host);
    let rows = Layout::vertical([
        Constraint::Length(1), // cpu gauge
        Constraint::Length(1), // cores
        Constraint::Length(2), // cpu spark
        Constraint::Length(1), // mem
        Constraint::Length(1), // disk
        Constraint::Length(1), // net
        Constraint::Length(2), // net spark
    ])
    .split(inner);
    let gauge = |label: String, ratio: f64, color: Color| {
        Gauge::default()
            .ratio(ratio.clamp(0.0, 1.0))
            .label(label)
            .gauge_style(Style::new().fg(color).bg(Color::Rgb(30, 30, 40)))
            .use_unicode(true)
    };
    f.render_widget(
        gauge(
            format!("CPU {:5.1}%  ({} cores)", s.cpu_pct, s.cores.len()),
            s.cpu_pct / 100.0,
            pct_color(s.cpu_pct),
        ),
        rows[0],
    );
    let cores: Vec<Span> = s
        .cores
        .iter()
        .map(|p| {
            Span::styled(
                BARS[((p / 100.0) * 7.0).round().clamp(0.0, 7.0) as usize].to_string(),
                Style::new().fg(pct_color(*p)),
            )
        })
        .collect();
    f.render_widget(
        Paragraph::new(Line::from(
            [vec![Span::raw("cores ").dark_gray()], cores].concat(),
        )),
        rows[1],
    );
    let cpu_data: Vec<u64> = app.cpu_hist.iter().copied().collect();
    let w = rows[2].width as usize;
    f.render_widget(
        Sparkline::default()
            .data(&cpu_data[cpu_data.len().saturating_sub(w)..])
            .max(100)
            .style(Style::new().fg(Color::Cyan)),
        rows[2],
    );
    let used_kb = s.mem_total_kb.saturating_sub(s.mem_avail_kb);
    let mem_ratio = if s.mem_total_kb > 0 {
        used_kb as f64 / s.mem_total_kb as f64
    } else {
        0.0
    };
    let commit = if s.mem_total_kb > 0 {
        s.mem_committed_mib as f64 * 1024.0 / s.mem_total_kb as f64 * 100.0
    } else {
        0.0
    };
    f.render_widget(
        gauge(
            format!(
                "MEM {} / {}   VMs committed {} ({commit:.0}%)   swap {}",
                bytes(used_kb as f64 * 1024.0),
                bytes(s.mem_total_kb as f64 * 1024.0),
                bytes(s.mem_committed_mib as f64 * 1048576.0),
                bytes(s.swap_total_kb.saturating_sub(s.swap_free_kb) as f64 * 1024.0)
            ),
            mem_ratio,
            pct_color(mem_ratio * 100.0),
        ),
        rows[3],
    );
    let disk_used = s.disk_total.saturating_sub(s.disk_avail);
    let dr = if s.disk_total > 0 {
        disk_used as f64 / s.disk_total as f64
    } else {
        0.0
    };
    let vm_disk: u64 = s.vms.iter().map(|r| r.disk_used).sum();
    f.render_widget(
        gauge(
            format!(
                "DISK {} / {}  ({})   VM disks {}",
                bytes(disk_used as f64),
                bytes(s.disk_total as f64),
                app.conf.state_dir().display(),
                bytes(vm_disk as f64)
            ),
            dr,
            pct_color(dr * 100.0),
        ),
        rows[4],
    );
    let net: Vec<Span> = s
        .ifaces
        .iter()
        .flat_map(|(n, rx, tx)| {
            vec![
                Span::raw(format!("{n} ")).bold(),
                Span::raw(format!("↓{} ↑{}   ", rate(*rx), rate(*tx))),
            ]
        })
        .collect();
    f.render_widget(
        Paragraph::new(Line::from(
            [vec![Span::raw("NET  ").dark_gray()], net].concat(),
        )),
        rows[5],
    );
    let net_data: Vec<u64> = app.net_hist.iter().copied().collect();
    let w = rows[6].width as usize;
    f.render_widget(
        Sparkline::default()
            .data(&net_data[net_data.len().saturating_sub(w)..])
            .style(Style::new().fg(Color::Magenta)),
        rows[6],
    );

    // ---- services ----
    let mut sl: Vec<Line> = vec![];
    for sv in &s.services {
        sl.push(Line::from(vec![
            Span::raw(format!(" {:<14}", sv.name)),
            Span::styled(format!("{:<9}", sv.state), status_style(&sv.state)),
            Span::raw(sv.detail.clone()).dark_gray(),
        ]));
    }
    sl.push(match &s.api {
        Some(Ok(ms)) => Line::from(vec![
            Span::raw(" API           "),
            Span::styled("ok", status_style("active")),
            Span::raw(format!(" {ms} ms  :{}", app.conf.get("API_PORT", "8443"))).dark_gray(),
        ]),
        Some(Err(e)) => Line::from(vec![
            Span::raw(" API           "),
            Span::styled(format!("DOWN {e}"), status_style("failed")),
        ]),
        None => Line::from(" API           …"),
    });
    if let Some((cn, days, issuer)) = &s.cert {
        let c = if *days < 14 {
            Color::Red
        } else if *days < 30 {
            Color::Yellow
        } else {
            Color::Green
        };
        sl.push(Line::from(vec![
            Span::raw(" cert          "),
            Span::styled(format!("{days}d"), Style::new().fg(c).bold()),
            Span::raw(format!(" {cn} ({issuer})")).dark_gray(),
        ]));
    }
    if let Some(n) = &s.certbot_next {
        sl.push(Line::from(vec![
            Span::raw(" renew check   "),
            Span::raw(n.clone()).dark_gray(),
        ]));
    }
    let mb = if s.mem_budget_mib > 0 {
        format!(
            "{} / {}",
            bytes(s.mem_committed_mib as f64 * 1048576.0),
            bytes(s.mem_budget_mib as f64 * 1048576.0)
        )
    } else {
        "unlimited".into()
    };
    sl.push(Line::from(format!(
        " slots         {} / {}   mem budget {mb}",
        s.slots_used, s.slot_count
    )));
    sl.push(Line::from(vec![
        Span::raw(" last hour     "),
        match s.auth_fail_1h {
            Some(n) => Span::styled(
                format!("{n} auth failures"),
                if n > 0 {
                    Style::new().yellow()
                } else {
                    Style::new().dark_gray()
                },
            ),
            None => Span::raw("journal not readable").dark_gray(),
        },
        Span::raw(
            s.http429_1h
                .map(|n| format!(", {n} × 429"))
                .unwrap_or_default(),
        )
        .dark_gray(),
    ]));
    let jailer = app.conf.get("USE_JAILER", "0") == "1";
    sl.push(
        Line::from(format!(
            " isolation     {}",
            if jailer {
                "jailer (per-VM uid + chroot)"
            } else {
                "no jailer"
            }
        ))
        .dark_gray(),
    );
    f.render_widget(
        Paragraph::new(sl).block(Block::bordered().title(" services ".bold())),
        svc,
    );

    // ---- VM table ----
    let rows: Vec<Row> = s
        .vms
        .iter()
        .map(|r| {
            let st = if r.orphan {
                "orphan".to_string()
            } else {
                r.vm.as_ref()
                    .map(|v| v.status.clone())
                    .unwrap_or("?".into())
            };
            let v = r.vm.as_ref();
            let ttl = v
                .and_then(|v| v.expires_in_secs())
                .map(|s| {
                    if s > 0 {
                        human_duration(s as u64)
                    } else {
                        "now".into()
                    }
                })
                .unwrap_or("-".into());
            let size = v
                .map(|v| format!("{}c/{}M", v.vcpus, v.mem_mib))
                .unwrap_or_default();
            Row::new(vec![
                Cell::from(r.id.clone()),
                Cell::from(v.map(|v| v.name().to_string()).unwrap_or_default()),
                Cell::from(st.clone()).style(status_style(&st)),
                Cell::from(
                    v.and_then(|v| v.slot)
                        .map(|s| s.to_string())
                        .unwrap_or("-".into()),
                ),
                Cell::from(r.host_port.map(|p| p.to_string()).unwrap_or("-".into())),
                Cell::from(r.pid.map(|p| p.to_string()).unwrap_or("-".into())),
                Cell::from(r.uid.map(|u| u.to_string()).unwrap_or("-".into())),
                Cell::from(if r.pid.is_some() {
                    format!("{:5.1}", r.cpu_pct)
                } else {
                    "-".into()
                })
                .style(Style::new().fg(pct_color(
                    r.cpu_pct / v.map(|v| v.vcpus.max(1) as f64).unwrap_or(1.0),
                ))),
                Cell::from(if r.rss_kb > 0 {
                    bytes(r.rss_kb as f64 * 1024.0)
                } else {
                    "-".into()
                }),
                Cell::from(size),
                Cell::from(if r.disk_size > 0 {
                    format!(
                        "{}/{}",
                        short_bytes(r.disk_used as f64),
                        short_bytes(r.disk_size as f64)
                    )
                } else {
                    "-".into()
                }),
                Cell::from(format!("{} {}", rate(r.net_rx_bps), rate(r.net_tx_bps))),
                Cell::from(r.ssh_conns.map(|n| n.to_string()).unwrap_or("-".into())),
                Cell::from(r.proc_uptime_s.map(human_duration).unwrap_or("-".into())),
                Cell::from(ttl),
            ])
        })
        .collect();
    let running = s.vms.iter().filter(|r| r.pid.is_some()).count();
    let table = Table::new(
        rows,
        [
            Constraint::Length(13),
            Constraint::Min(8),
            Constraint::Length(12),
            Constraint::Length(4),
            Constraint::Length(5),
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Length(5),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(12),
            Constraint::Length(17),
            Constraint::Length(3),
            Constraint::Length(5),
            Constraint::Length(5),
        ],
    )
    .header(
        Row::new([
            "ID",
            "NAME",
            "STATUS",
            "SLOT",
            "PORT",
            "PID",
            "UID",
            "CPU%",
            "RSS",
            "SIZE",
            "DISK",
            "NET out/in",
            "SSH",
            "UP",
            "TTL",
        ])
        .style(Style::new().bold().underlined()),
    )
    .block(Block::bordered().title(Line::from(vec![
        " VMs ".bold(),
        Span::raw(format!("{} defined, {running} processes ", s.vms.len())).dark_gray(),
    ])))
    .row_highlight_style(
        Style::new()
            .bg(Color::Rgb(40, 44, 60))
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▶");
    f.render_stateful_widget(table, mid, &mut app.state);
    if !app.have_snap || s.vms.is_empty() {
        let m = if !app.have_snap {
            "sampling…".to_string()
        } else if let Some(n) = s.notes.first() {
            n.clone()
        } else {
            "no VMs".into()
        };
        f.render_widget(
            Paragraph::new(m).dark_gray().centered(),
            mid.inner(ratatui::layout::Margin::new(2, 2)),
        );
    }

    // ---- bottom: details/console + journal ----
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(bottom);
    match app.pane {
        Pane::Details => render_details(f, app, left),
        Pane::Console => render_console(f, app, left),
    }
    let lines: Vec<Line> = {
        let j = app.journal.lock().unwrap();
        let h = right.height.saturating_sub(2) as usize;
        j.iter()
            .filter(|l| app.show_access || !is_access_line(l))
            .rev()
            .take(h)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|l| journal_line(l))
            .collect()
    };
    f.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(Line::from(vec![
                " events ".bold(),
                Span::raw(if app.show_access {
                    "(all, a: hide http) "
                } else {
                    "(a: show http access) "
                })
                .dark_gray(),
            ]))),
        right,
    );

    // ---- footer ----
    let fl = match &app.status {
        Some((m, err, t)) if t.elapsed() < Duration::from_secs(6) => Line::from(Span::styled(format!(" {m}"), if *err { Style::new().red().bold() } else { Style::new().cyan() })),
        _ => Line::from(" ↑↓ select  Tab details/console  s stop/start  R restart  d delete  a http lines  ? help  q quit".dark_gray()),
    };
    f.render_widget(Paragraph::new(fl), footer);

    match &app.mode {
        Mode::Normal => {}
        Mode::Confirm(id, what) => {
            let area = popup(f.area(), 50, 5);
            f.render_widget(Clear, area);
            f.render_widget(
                Paragraph::new(format!("\n {what} {id}?  y / N"))
                    .bold()
                    .block(Block::bordered().red().title(" confirm ")),
                area,
            );
        }
        Mode::Help => {
            let area = popup(f.area(), 70, 17);
            let t = "\n  ↑/↓ j/k    select VM\n  Tab        details ↔ live serial console of the selected VM\n  s          stop / start (via the API)\n  R          restart (stop, wait, start)\n  d          delete (confirm)\n  a          show/hide HTTP access lines in events\n  q / Esc    quit\n\n  CPU% is per process (100 = one host core). NET out/in is from the\n  guest's view (tap rx/tx). SSH = established connections (needs\n  conntrack procfs). 'orphan' = firecracker with no VM state dir.\n  Data comes from /proc, /sys, systemd and the state dir directly, so\n  this keeps working when fcvmd is down.";
            f.render_widget(Clear, area);
            f.render_widget(
                Paragraph::new(t).block(Block::bordered().title(" fcvm-top help ")),
                area,
            );
        }
    }
}

fn render_details(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::bordered().title(" details (Tab: console) ".bold());
    let Some(r) = app.sel() else {
        f.render_widget(block, area);
        return;
    };
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [txt, spark] = Layout::vertical([Constraint::Min(4), Constraint::Length(3)]).areas(inner);
    let kv = |k: &str, v: String| {
        Line::from(vec![
            Span::styled(format!("{k:<9}"), Style::new().dark_gray()),
            Span::raw(v),
        ])
    };
    let mut l = vec![];
    match &r.vm {
        Some(v) => {
            l.push(Line::from(vec![
                Span::styled(v.id.clone(), Style::new().bold()),
                Span::raw(if v.name().is_empty() {
                    String::new()
                } else {
                    format!(" ({})", v.name())
                }),
                Span::raw("  "),
                Span::styled(v.status.clone(), status_style(&v.status)),
                Span::raw(format!("  desired {}", v.desired.as_deref().unwrap_or("-"))).dark_gray(),
                Span::raw(format!(
                    "  owner {}",
                    v.owner_name.as_deref().unwrap_or("-")
                )),
            ]));
            l.push(kv(
                "guest",
                format!(
                    "{}  ssh :{}  user {}",
                    r.guest_ip.as_deref().unwrap_or("-"),
                    r.host_port.map(|p| p.to_string()).unwrap_or("-".into()),
                    v.user.as_deref().unwrap_or("-")
                ),
            ));
            l.push(kv(
                "lan",
                if v.egress.is_empty() {
                    "no grants".to_string()
                } else {
                    v.egress
                        .iter()
                        .map(|g| g.target())
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            ));
            l.push(kv(
                "process",
                format!(
                    "pid {}  uid {}  {} threads  unit {}",
                    r.pid.map(|p| p.to_string()).unwrap_or("-".into()),
                    r.uid.map(|p| p.to_string()).unwrap_or("-".into()),
                    r.threads,
                    r.unit.as_deref().unwrap_or("-")
                ),
            ));
            l.push(kv(
                "size",
                format!(
                    "{} vcpu, {} MiB (rss {}), disk {} used of {}",
                    v.vcpus,
                    v.mem_mib,
                    bytes(r.rss_kb as f64 * 1024.0),
                    bytes(r.disk_used as f64),
                    bytes(r.disk_size as f64)
                ),
            ));
            l.push(kv(
                "traffic",
                format!(
                    "out {} / in {} total",
                    bytes(r.net_rx_total as f64),
                    bytes(r.net_tx_total as f64)
                ),
            ));
            l.push(kv(
                "times",
                format!(
                    "age {}  boot {:.1}s  ttl {}",
                    v.age_secs().map(human_duration).unwrap_or("-".into()),
                    v.boot_seconds.unwrap_or(0.0),
                    v.expires_in_secs()
                        .map(|s| human_duration(s.max(0) as u64))
                        .unwrap_or("none".into())
                ),
            ));
            if let Some(e) = &v.error {
                l.push(Line::from(Span::styled(
                    format!("error    {e}"),
                    Style::new().red(),
                )));
            }
        }
        None => {
            l.push(Line::from(Span::styled(
                format!(
                    "{}  ORPHAN: firecracker pid {} has no state dir",
                    r.id,
                    r.pid.unwrap_or(0)
                ),
                status_style("orphan"),
            )));
            l.push(Line::from(
                "kill it: sudo systemctl stop microvm@<id> (jailer) or kill <pid>",
            ));
        }
    }
    f.render_widget(Paragraph::new(l).wrap(Wrap { trim: true }), txt);
    let data: Vec<u64> = app
        .vm_cpu_hist
        .get(&r.id)
        .map(|h| h.iter().copied().collect())
        .unwrap_or_default();
    let w = spark.width as usize;
    let maxv =
        r.vm.as_ref()
            .map(|v| v.vcpus.max(1) as u64 * 100)
            .unwrap_or(100);
    f.render_widget(
        Sparkline::default()
            .data(&data[data.len().saturating_sub(w)..])
            .max(maxv)
            .style(Style::new().fg(Color::Cyan))
            .block(Block::default().title(format!("cpu (max {maxv}%)").dark_gray())),
        spark,
    );
}

fn render_console(f: &mut Frame, app: &App, area: Rect) {
    let title = format!(
        " console {} (Tab: details) ",
        app.sel().map(|r| r.id.as_str()).unwrap_or("-")
    );
    let text = app
        .sel()
        .map(|r| {
            app.conf
                .state_dir()
                .join("vms")
                .join(&r.id)
                .join("console.log")
        })
        .and_then(|p| std::fs::read(p).ok())
        .map(|b| {
            let start = b.len().saturating_sub(32 * 1024);
            sanitize_terminal_text(&String::from_utf8_lossy(&b[start..]))
        })
        .unwrap_or_else(|| "(no console log)".into());
    let h = area.height.saturating_sub(2) as usize;
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(h)..].join("\n");
    f.render_widget(
        Paragraph::new(tail).block(Block::bordered().title(title.bold())),
        area,
    );
}

fn is_access_line(l: &str) -> bool {
    l.contains("\"GET ") || l.contains("\"POST ") || l.contains("\"DELETE ")
}

fn journal_line(l: &str) -> Line<'static> {
    // short-iso: 2026-11-02T10:00:00-05:00 host unit[pid]: message
    let mut parts = l.splitn(4, ' ');
    let ts = parts.next().unwrap_or("");
    let _host = parts.next();
    let unit = parts.next().unwrap_or("");
    let msg = parts.next().unwrap_or("").to_string();
    let time = ts.get(11..19).unwrap_or(ts).to_string();
    let unit = unit
        .trim_end_matches(':')
        .split('[')
        .next()
        .unwrap_or("")
        .to_string();
    // fcvmd prefixes its own ISO timestamp; drop the duplicate
    let msg = match msg.split_once(' ') {
        Some((first, rest)) if first.len() >= 19 && first.as_bytes().get(10) == Some(&b'T') => {
            rest.to_string()
        }
        _ => msg,
    };
    let style = if msg.contains("fail")
        || msg.contains("FAIL")
        || msg.contains("error")
        || msg.contains("Failed")
    {
        Style::new().red()
    } else if msg.contains("auth failure") || msg.contains("WARN") || msg.contains(" 429 ") {
        Style::new().yellow()
    } else if msg.contains("running") || msg.contains("Started") {
        Style::new().green()
    } else {
        Style::new()
    };
    let unit_short = if unit == "systemd" {
        "systemd".to_string()
    } else {
        unit.replace("python3", "fcvmd")
    };
    Line::from(vec![
        Span::raw(format!("{time} ")).dark_gray(),
        Span::raw(format!("{unit_short:<8} ")).blue(),
        Span::styled(msg, style),
    ])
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

fn spawn_journal(buf: Arc<Mutex<VecDeque<String>>>) {
    thread::spawn(move || {
        let child = Command::new("journalctl")
            .args([
                "-f",
                "-n",
                "300",
                "-o",
                "short-iso",
                "--no-pager",
                "-q",
                "-u",
                "fcvmd",
                "-u",
                "microvm-net",
                "-u",
                "microvm@*",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            buf.lock()
                .unwrap()
                .push_back("journalctl not available".into());
            return;
        };
        let out = child.stdout.take().unwrap();
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let mut b = buf.lock().unwrap();
            if b.len() >= 2000 {
                b.pop_front();
            }
            b.push_back(line);
        }
    });
}

fn run(app: &mut App, rx: Receiver<Msg>) -> std::io::Result<()> {
    let mut terminal = ratatui::init();
    loop {
        terminal.draw(|f| ui(f, app))?;
        while let Ok(m) = rx.try_recv() {
            match m {
                Msg::Snap(s) => app.on_snap(*s),
                Msg::Action(Ok(s)) => app.msg(s, false),
                Msg::Action(Err(e)) => app.msg(e, true),
            }
        }
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        let Event::Key(k) = event::read()? else {
            continue;
        };
        if k.kind != KeyEventKind::Press {
            continue;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return Ok(());
        }
        match std::mem::replace(&mut app.mode, Mode::Normal) {
            Mode::Help => {}
            Mode::Confirm(id, what) => {
                if matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    app.action(id, what);
                } else {
                    app.msg("cancelled", false);
                }
            }
            Mode::Normal => match k.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Up | KeyCode::Char('k') => {
                    app.select(app.state.selected().unwrap_or(0).saturating_sub(1))
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    app.select(app.state.selected().map(|i| i + 1).unwrap_or(0))
                }
                KeyCode::Tab => {
                    app.pane = if app.pane == Pane::Details {
                        Pane::Console
                    } else {
                        Pane::Details
                    }
                }
                KeyCode::Char('a') => app.show_access = !app.show_access,
                KeyCode::Char('?') | KeyCode::Char('h') => app.mode = Mode::Help,
                KeyCode::Char('d') => {
                    if let Some(r) = app.sel() {
                        app.mode = Mode::Confirm(r.id.clone(), "delete");
                    }
                }
                KeyCode::Char('R') => {
                    if let Some(r) = app.sel() {
                        app.mode = Mode::Confirm(r.id.clone(), "restart");
                    }
                }
                KeyCode::Char('s') => {
                    if let Some(r) = app.sel() {
                        let id = r.id.clone();
                        match r.vm.as_ref().map(|v| v.status.as_str()) {
                            Some("running") => app.mode = Mode::Confirm(id, "stop"),
                            Some("stopped") | Some("failed") => app.action(id, "start"),
                            Some(s) => {
                                let s = s.to_string();
                                app.msg(format!("{id} is {s}"), true)
                            }
                            None => app.msg("orphan process: not managed by fcvmd", true),
                        }
                    }
                }
                _ => {}
            },
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let conf = match ServerConf::load(&cli.conf) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("fcvm-top: {}: {e}", cli.conf.display());
            std::process::exit(1);
        }
    };
    let (tx, rx) = channel();
    // sampler thread
    {
        let tx = tx.clone();
        let conf = conf.clone();
        let every = Duration::from_millis(cli.interval.max(250));
        thread::spawn(move || {
            let mut c = Collector::new(conf);
            loop {
                let t0 = Instant::now();
                if tx.send(Msg::Snap(Box::new(c.sample()))).is_err() {
                    return;
                }
                thread::sleep(every.saturating_sub(t0.elapsed()));
            }
        });
    }
    let journal = Arc::new(Mutex::new(VecDeque::new()));
    spawn_journal(journal.clone());
    let (api, api_err) = match admin_api(&conf) {
        Ok(a) => (Some(a), None),
        Err(e) => (None, Some(e)),
    };
    let mut app = App {
        conf,
        snap: Snapshot::default(),
        have_snap: false,
        state: TableState::default(),
        selected: None,
        cpu_hist: VecDeque::new(),
        net_hist: VecDeque::new(),
        vm_cpu_hist: HashMap::new(),
        journal,
        show_access: false,
        pane: Pane::Details,
        mode: Mode::Normal,
        api,
        api_err,
        status: None,
        tx,
    };
    let r = run(&mut app, rx);
    ratatui::restore();
    if let Err(e) = r {
        eprintln!("fcvm-top: {e}");
        std::process::exit(1);
    }
}
