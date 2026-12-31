use std::{
    collections::VecDeque,
    io::Read,
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use regulus_core::{Entry, Session, SessionTarget, Uuid};

use crate::design::{self, icons};

const INTERVAL: Duration = Duration::from_secs(3);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const HISTORY: usize = 8;

pub struct Target {
    name: String,
    host: String,
    port: u16,
    protocol: &'static str,
    uses_jump: bool,
}

impl Target {
    pub fn from_saved(entries: &[Entry], id: Uuid) -> Option<Self> {
        let (_, Entry::Session(session)) = crate::sessions::locate(entries, id, None)? else {
            return None;
        };
        Self::from_session(session)
    }

    fn from_session(session: &Session) -> Option<Self> {
        let (connection, protocol, uses_jump) = match &session.target {
            SessionTarget::Ssh(settings) => {
                (&settings.connection, "SSH", !settings.jump_hosts.is_empty())
            }
            SessionTarget::Rdp(settings) => (&settings.connection, "RDP", false),
            SessionTarget::Wsl(_) => return None,
        };
        Some(Self {
            name: session.name.clone(),
            host: connection.host.clone(),
            port: connection.port,
            protocol,
            uses_jump,
        })
    }
}

fn request_id() -> egui::Id {
    egui::Id::new("server-monitor-request")
}

pub fn monitor_button(ui: &mut egui::Ui, session: &Session, enabled: bool) {
    if !matches!(session.target, SessionTarget::Wsl(_))
        && ui
            .add_enabled(enabled, egui::Button::new("Monitorar"))
            .clicked()
    {
        ui.ctx()
            .data_mut(|data| data.insert_temp(request_id(), session.id));
    }
}

pub fn take_request(ctx: &egui::Context) -> Option<Uuid> {
    ctx.data_mut(|data| data.remove_temp(request_id()))
}

#[derive(Debug, PartialEq)]
enum Ping {
    Reply(String),
    NoReply,
    Unavailable,
}

impl Ping {
    fn detail(&self) -> &str {
        match self {
            Self::Reply(latency) => latency,
            Self::NoReply => "Sem resposta ao ping",
            Self::Unavailable => "Ping indisponível",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Port {
    Open,
    NoConnection,
    Unavailable,
}

enum ProbeState {
    Success,
    Failure,
    Probing,
    Unavailable,
}

impl ProbeState {
    fn show(self, ui: &mut egui::Ui, label: &str) {
        let dark = ui.visuals().dark_mode;
        let (icon, color) = match self {
            Self::Success => (
                icons::CHECK_CIRCLE,
                design::hex(if dark { 0x71dbad } else { 0x146743 }),
            ),
            Self::Failure => (
                icons::X_CIRCLE,
                design::hex(if dark { 0xffa4a9 } else { 0xa8293b }),
            ),
            Self::Probing => (icons::HOURGLASS, ui.visuals().weak_text_color()),
            Self::Unavailable => (icons::MINUS_CIRCLE, ui.visuals().weak_text_color()),
        };
        ui.add(
            egui::Label::new(egui::RichText::new(format!("{icon}  {label}")).color(color))
                .truncate(),
        );
    }
}

struct Sample {
    elapsed: Duration,
    ping: Ping,
    port: Port,
}

pub struct ServerMonitor {
    target: Target,
    start: Instant,
    receiver: mpsc::Receiver<Sample>,
    cancelled: Arc<AtomicBool>,
    _wake: mpsc::Sender<()>,
    history: VecDeque<Sample>,
    replies: usize,
    no_reply: usize,
    last_latency: Option<String>,
}

impl ServerMonitor {
    pub fn open(ctx: &egui::Context, target: Target) -> Result<Self, String> {
        let (sender, receiver) = mpsc::channel();
        let (wake, waiting) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let ctx = ctx.clone();
        let start = Instant::now();
        let endpoint = (target.host.clone(), target.port);
        thread::Builder::new()
            .name("server-monitor".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let cycle = Instant::now();
                    let sample = probe(&endpoint.0, endpoint.1, start, &stop);
                    if stop.load(Ordering::Relaxed) || sender.send(sample).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                    if waiting.recv_timeout(INTERVAL.saturating_sub(cycle.elapsed()))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Não foi possível iniciar o monitoramento: {error}"))?;
        Ok(Self {
            target,
            start,
            receiver,
            cancelled,
            _wake: wake,
            history: VecDeque::new(),
            replies: 0,
            no_reply: 0,
            last_latency: None,
        })
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        while let Ok(sample) = self.receiver.try_recv() {
            match &sample.ping {
                Ping::Reply(latency) => {
                    self.replies += 1;
                    self.last_latency = Some(latency.clone());
                }
                Ping::NoReply => self.no_reply += 1,
                Ping::Unavailable => {}
            }
            self.history.push_front(sample);
            self.history.truncate(HISTORY);
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        let modal = design::modal(ctx, egui::Id::new("server-monitor"));
        let frame_margin = modal.frame.as_ref().unwrap().total_margin().sum();
        let content_size = ctx.content_rect().size() - frame_margin - egui::Vec2::splat(16.0);
        let modal = modal.show(ctx, |ui| {
            let width = content_size.x.clamp(1.0, 560.0);
            ui.set_width(width);
            let close = design::dialog_heading(
                ui,
                icons::ACTIVITY,
                "Monitorar servidor",
                &format!("MONITORAR · {}", self.target.protocol),
            );
            ui.separator();
            let separator_height = 6.0;
            let button_height = ui.spacing().interact_size.y.max(
                ui.text_style_height(&egui::TextStyle::Button)
                    + 2.0 * ui.spacing().button_padding.y,
            );
            let header_height = ui.cursor().top() - ui.min_rect().top();
            let footer_height =
                separator_height + button_height + 2.0 * ui.spacing().item_spacing.y;
            let body_height = (content_size.y - header_height - footer_height).max(1.0);
            egui::ScrollArea::vertical()
                .max_height(body_height)
                .min_scrolled_height(0.0)
                .auto_shrink([false, true])
                .show(ui, |ui| self.show_samples(ui));
            ui.add(egui::Separator::default().spacing(separator_height));
            ui.allocate_ui_with_layout(
                egui::vec2(width, button_height),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| ui.button("Parar e fechar").clicked(),
            )
            .inner
                || close
        });
        modal.inner || modal.should_close()
    }

    fn show_samples(&self, ui: &mut egui::Ui) {
        ui.label(format!(
            "{} · {} s decorridos",
            self.target.name,
            self.start.elapsed().as_secs()
        ));
        if self.target.uses_jump {
            ui.weak("Sondagens diretas, sem passar pelo salto SSH.");
        }
        ui.separator();
        let latest = self.history.front();
        ui.horizontal(|ui| {
            ui.colored_label(ui.visuals().hyperlink_color, "Ping (ICMP)");
            let (state, label) = match latest.map(|sample| &sample.ping) {
                Some(Ping::Reply(_)) => (ProbeState::Success, "Respondendo"),
                Some(ping @ Ping::NoReply) => (ProbeState::Failure, ping.detail()),
                Some(ping @ Ping::Unavailable) => (ProbeState::Unavailable, ping.detail()),
                None => (ProbeState::Probing, "Sondando…"),
            };
            state.show(ui, label);
        });
        ui.weak(format!(
            "Última resposta: {} · {} respostas · {} sem resposta",
            self.last_latency.as_deref().unwrap_or("—"),
            self.replies,
            self.no_reply,
        ));
        ui.separator();
        ui.horizontal(|ui| {
            ui.colored_label(
                ui.visuals().hyperlink_color,
                format!("Porta {} · TCP {}", self.target.protocol, self.target.port),
            );
            let (state, label) = match latest.map(|sample| &sample.port) {
                Some(Port::Open) => (ProbeState::Success, "Aceitando conexões"),
                Some(Port::NoConnection) => (ProbeState::Failure, "Sem conexão"),
                Some(Port::Unavailable) => (ProbeState::Unavailable, "Endereço indisponível"),
                None => (ProbeState::Probing, "Sondando…"),
            };
            state.show(ui, label);
        });
        ui.weak("Checagem direta da porta, sem autenticação.");
        ui.separator();
        ui.colored_label(ui.visuals().hyperlink_color, "Tentativas de ping");
        for sample in &self.history {
            let seconds = sample.elapsed.as_secs();
            ui.monospace(format!(
                "{:02}:{:02}    {}",
                seconds / 60,
                seconds % 60,
                sample.ping.detail()
            ));
        }
        ui.weak(format!(
            "Responder ao ping não significa que o {} já aceita conexões.",
            self.target.protocol
        ));
    }
}

impl Drop for ServerMonitor {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

fn probe(host: &str, port: u16, start: Instant, stop: &AtomicBool) -> Sample {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .into_iter()
        .flatten()
        .collect();
    let (ping, port) = if !addresses.is_empty() {
        thread::scope(|scope| {
            let ping = scope.spawn(|| ping_addresses(&addresses, stop, ping));
            let port = tcp(&addresses, stop);
            (ping.join().unwrap_or(Ping::Unavailable), port)
        })
    } else {
        (Ping::Unavailable, Port::Unavailable)
    };
    Sample {
        elapsed: start.elapsed(),
        ping,
        port,
    }
}

fn try_addresses<T>(
    addresses: &[SocketAddr],
    stop: &AtomicBool,
    mut attempt: impl FnMut(SocketAddr, Duration) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    for (index, &address) in addresses.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let budget = remaining / (addresses.len() - index) as u32;
        if budget.is_zero() || stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(reply) = attempt(address, budget) {
            return Some(reply);
        }
    }
    None
}

fn tcp(addresses: &[SocketAddr], stop: &AtomicBool) -> Port {
    try_addresses(addresses, stop, |address, budget| {
        TcpStream::connect_timeout(&address, budget)
            .ok()
            .map(|_| Port::Open)
    })
    .unwrap_or(Port::NoConnection)
}

fn ping_addresses(
    addresses: &[SocketAddr],
    stop: &AtomicBool,
    mut attempt: impl FnMut(SocketAddr, Duration, &AtomicBool) -> Ping,
) -> Ping {
    let mut fallback = Ping::Unavailable;
    try_addresses(addresses, stop, |address, budget| {
        match attempt(address, budget, stop) {
            reply @ Ping::Reply(_) => Some(reply),
            Ping::NoReply => {
                fallback = Ping::NoReply;
                None
            }
            Ping::Unavailable => None,
        }
    })
    .unwrap_or(fallback)
}

#[cfg(windows)]
fn system_ping() -> Option<Command> {
    use std::{
        ffi::OsString,
        os::windows::{ffi::OsStringExt, process::CommandExt},
        path::PathBuf,
    };
    use windows_sys::Win32::System::{
        SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
    };
    let mut buffer = [0; 260];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    let mut command =
        Command::new(PathBuf::from(OsString::from_wide(&buffer[..len])).join("PING.EXE"));
    command
        .args(["-n", "1", "-w", "1000"])
        .creation_flags(CREATE_NO_WINDOW);
    Some(command)
}

#[cfg(not(windows))]
fn system_ping() -> Option<Command> {
    let mut command = Command::new("ping");
    command
        .args(["-n", "-c", "1", "-W", "1"])
        .env("LC_ALL", "C");
    Some(command)
}

fn ping_address(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(address) if address.scope_id() != 0 => {
            format!("{}%{}", address.ip(), address.scope_id())
        }
        address => address.ip().to_string(),
    }
}

fn ping(address: SocketAddr, budget: Duration, stop: &AtomicBool) -> Ping {
    if stop.load(Ordering::Relaxed) {
        return Ping::Unavailable;
    }
    let Some(mut command) = system_ping() else {
        return Ping::Unavailable;
    };
    let started = Instant::now();
    let deadline = started + budget;
    let Ok(mut child) = command
        .arg(ping_address(address))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Ping::Unavailable;
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if stop.load(Ordering::Relaxed) || remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Ping::NoReply;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut output = Vec::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = stdout.read_to_end(&mut output);
                }
                return ping_result(
                    status.code(),
                    &String::from_utf8_lossy(&output),
                    started.elapsed(),
                    cfg!(windows) && address.is_ipv4(),
                );
            }
            Ok(None) => thread::sleep(remaining.min(Duration::from_millis(25))),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Ping::Unavailable;
            }
        }
    }
}

fn ping_result(code: Option<i32>, output: &str, elapsed: Duration, require_ttl: bool) -> Ping {
    match code {
        Some(0) if !require_ttl || output.contains("TTL=") => Ping::Reply(
            ping_latency(output)
                .unwrap_or_else(|| format!("~{:.1} ms", elapsed.as_secs_f64() * 1000.0)),
        ),
        Some(0 | 1) => Ping::NoReply,
        _ => Ping::Unavailable,
    }
}

fn ping_latency(output: &str) -> Option<String> {
    // Both programs print the RTT on the reply line, before a localized summary.
    for line in output.lines() {
        for (index, part) in line.match_indices(['=', '<']) {
            let rhs = &line[index + 1..];
            let end = rhs
                .find(|ch: char| !ch.is_ascii_digit() && ch != '.' && ch != ',')
                .unwrap_or(rhs.len());
            let (value, unit) = rhs.split_at(end);
            if !value.is_empty() && unit.trim_start().starts_with("ms") {
                return Some(format!("{}{value} ms", if part == "<" { "<" } else { "" }));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn monitor_request_resolves_an_edited_host_and_port_from_the_saved_session() {
        let config = regulus_core::Config::from_toml(
            r#"
            [[entries]]
            kind = "session"
            id = "d3d871b6-ef42-4a7f-9137-bf559c4c50fa"
            name = "Test"
            [entries.target]
            protocol = "ssh"
            host = "old.example.test"
            port = 22
            [entries.target.auth]
            auth_method = "agent"
        "#,
        )
        .unwrap();
        let mut saved = config.entries;
        let Entry::Session(tab_session) = saved[0].clone() else {
            unreachable!();
        };
        let Entry::Session(session) = &mut saved[0] else {
            unreachable!();
        };
        let SessionTarget::Ssh(settings) = &mut session.target else {
            unreachable!();
        };
        settings.connection.host = "new.example.test".into();
        settings.connection.port = 2222;
        let ctx = egui::Context::default();
        ctx.data_mut(|data| data.insert_temp(request_id(), tab_session.id));
        let id = take_request(&ctx).unwrap();
        let stale = Target::from_session(&tab_session).unwrap();
        assert_eq!((stale.host.as_str(), stale.port), ("old.example.test", 22));
        let target = Target::from_saved(&saved, id).unwrap();
        assert_eq!(
            (target.host.as_str(), target.port),
            ("new.example.test", 2222)
        );
        assert!(Target::from_saved(&[], id).is_none());
        assert!(take_request(&ctx).is_none());
    }

    #[test]
    fn tcp_reports_a_listener_disappearing_and_returning() {
        let stop = AtomicBool::new(false);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        assert_eq!(tcp(&[address], &stop), Port::Open);
        drop(listener);
        assert_eq!(tcp(&[address], &stop), Port::NoConnection);
        let _listener = TcpListener::bind(address).unwrap();
        assert_eq!(tcp(&[address], &stop), Port::Open);
        stop.store(true, Ordering::Relaxed);
        assert_eq!(tcp(&[address], &stop), Port::NoConnection);
    }

    #[test]
    fn open_monitor_shows_independent_probe_states_without_moving_the_status_rows() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        ctx.set_visuals(egui::Visuals::light());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        let (wake, _waiting) = mpsc::channel();
        let mut monitor = ServerMonitor {
            target: Target {
                name: "API QA".into(),
                host: address.ip().to_string(),
                port: address.port(),
                protocol: "SSH",
                uses_jump: false,
            },
            start: Instant::now(),
            receiver,
            cancelled: Arc::new(AtomicBool::new(false)),
            _wake: wake,
            history: VecDeque::new(),
            replies: 0,
            no_reply: 0,
            last_latency: None,
        };
        let mut draw = |ping, port| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(480.0, 320.0),
                )),
                ..Default::default()
            };
            let mut render = |ctx: &egui::Context| assert!(!monitor.show(ctx));
            let _ = ctx.run(input.clone(), &mut render);
            let output = ctx.run(input, render);
            let labels: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text),
                    _ => None,
                })
                .collect();
            let status = |(icon, label, color), index| {
                let expected = format!("{icon}  {label}");
                let found = labels
                    .iter()
                    .filter(|text| text.galley.text() == expected)
                    .nth(index)
                    .unwrap_or_else(|| panic!("Missing status: {label}"));
                assert_eq!(found.galley.job.sections[0].format.color, color);
                assert!(!found.galley.elided, "{label}");
                found.pos
            };
            let heading = labels
                .iter()
                .find(|text| text.galley.text() == "Ping (ICMP)")
                .unwrap()
                .pos;
            (
                status(ping, 0) - heading,
                status(port, usize::from(ping == port)) - heading,
            )
        };
        let green = design::hex(0x146743);
        let red = design::hex(0xa8293b);
        let neutral = egui::Visuals::light().weak_text_color();
        let probing = (icons::HOURGLASS, "Sondando…", neutral);
        let replying = (icons::CHECK_CIRCLE, "Respondendo", green);
        let open = (icons::CHECK_CIRCLE, "Aceitando conexões", green);
        let closed = (icons::X_CIRCLE, "Sem conexão", red);
        let positions = draw(probing, probing);

        let send = |ping| {
            sender
                .send(Sample {
                    elapsed: Duration::ZERO,
                    ping,
                    port: tcp(&[address], &AtomicBool::new(false)),
                })
                .unwrap();
        };
        send(Ping::Reply("0.1 ms".into()));
        assert_eq!(draw(replying, open), positions);
        drop(listener);
        send(Ping::Reply("0.1 ms".into()));
        assert_eq!(draw(replying, closed), positions);
        let _listener = TcpListener::bind(address).unwrap();
        send(Ping::NoReply);
        assert_eq!(
            draw((icons::X_CIRCLE, "Sem resposta ao ping", red), open),
            positions
        );
        sender
            .send(Sample {
                elapsed: Duration::ZERO,
                ping: Ping::Unavailable,
                port: Port::Unavailable,
            })
            .unwrap();
        assert_eq!(
            draw(
                (icons::MINUS_CIRCLE, "Ping indisponível", neutral),
                (icons::MINUS_CIRCLE, "Endereço indisponível", neutral),
            ),
            positions
        );
    }

    #[test]
    fn monitor_dialog_shrinks_to_short_content_and_keeps_controls_inside_the_viewport() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        ctx.style_mut(|style| style.animation_time = 0.0);
        let (sender, receiver) = mpsc::channel();
        let (wake, _waiting) = mpsc::channel();
        let mut monitor = ServerMonitor {
            target: Target {
                name: "API QA".into(),
                host: "127.0.0.1".into(),
                port: 2222,
                protocol: "SSH",
                uses_jump: false,
            },
            start: Instant::now(),
            receiver,
            cancelled: Arc::new(AtomicBool::new(false)),
            _wake: wake,
            history: VecDeque::new(),
            replies: 0,
            no_reply: 0,
            last_latency: None,
        };
        let mut draw = |size, events| {
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut close = false;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(viewport),
                    events,
                    ..Default::default()
                },
                |ctx| close = monitor.show(ctx),
            );
            (viewport, output, close)
        };
        let mut inspect = |size| {
            draw(size, vec![]);
            let (viewport, output, close) = draw(size, vec![]);
            assert!(!close);
            let fill = egui::Frame::popup(&ctx.style()).fill;
            let popup = output
                .shapes
                .iter()
                .flat_map(|shape| match &shape.shape {
                    egui::Shape::Vec(shapes) => shapes.as_slice(),
                    shape => std::slice::from_ref(shape),
                })
                .find_map(|shape| match shape {
                    egui::Shape::Rect(rect) if rect.fill == fill => Some(rect.rect),
                    _ => None,
                })
                .unwrap();
            assert!(viewport.shrink(4.0).contains_rect(popup), "{popup:?}");
            let visible = |label| {
                let (text, clip) = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => {
                            Some((text, shape.clip_rect))
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("Missing label: {label}"));
                let rect = text.visual_bounding_rect();
                assert!(clip.contains_rect(rect), "{label}: {rect:?}, {clip:?}");
                assert!(popup.contains_rect(rect), "{label}: {rect:?}, {popup:?}");
                rect
            };
            visible("Monitorar servidor");
            visible(icons::X);
            visible("Ping (ICMP)");
            visible("Porta SSH · TCP 2222");
            let footer = visible("Parar e fechar");
            (popup, footer.center())
        };
        let default_size = egui::vec2(960.0, 600.0);
        let minimum_size = egui::vec2(480.0, 320.0);
        let (short, _) = inspect(default_size);
        let (tall_short, _) = inspect(egui::vec2(1440.0, 881.0));
        assert_eq!(short.size(), tall_short.size());
        for elapsed in 0..HISTORY as u64 {
            sender
                .send(Sample {
                    elapsed: Duration::from_secs(3 * elapsed),
                    ping: Ping::Reply("0.1 ms".into()),
                    port: Port::NoConnection,
                })
                .unwrap();
        }
        let (full, _) = inspect(default_size);
        assert!(full.height() > short.height());
        let (_, stop) = inspect(minimum_size);
        let click = [true, false]
            .map(|pressed| egui::Event::PointerButton {
                pos: stop,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            })
            .to_vec();
        assert!(draw(minimum_size, click).2);
    }

    #[test]
    fn probes_fall_back_in_order_without_spending_the_whole_budget_on_the_first_address() {
        let stop = AtomicBool::new(false);
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addresses = [closed.local_addr().unwrap(), listener.local_addr().unwrap()];
        drop(closed);
        assert_eq!(tcp(&addresses[..1], &stop), Port::NoConnection);
        assert_eq!(tcp(&addresses, &stop), Port::Open);
        let addresses = ["127.0.0.2:22".parse::<SocketAddr>().unwrap(), addresses[1]];
        let mut attempts = Vec::new();
        let reply = ping_addresses(&addresses, &stop, |address, budget, _| {
            attempts.push(address);
            if address == addresses[0] {
                assert!(budget <= PROBE_TIMEOUT / 2, "{budget:?}");
                Ping::NoReply
            } else {
                Ping::Reply("0.1 ms".into())
            }
        });
        assert_eq!(attempts, addresses);
        assert_eq!(reply, Ping::Reply("0.1 ms".into()));
    }

    #[test]
    fn ping_argument_preserves_the_ipv6_scope_without_adding_a_port() {
        assert_eq!(ping_address("[fe80::1%3]:22".parse().unwrap()), "fe80::1%3");
        assert_eq!(ping_address("[::1]:22".parse().unwrap()), "::1");
        assert_eq!(ping_address("127.0.0.1:22".parse().unwrap()), "127.0.0.1");
    }

    #[test]
    fn parses_linux_and_localized_windows_rtt_but_not_unreachable() {
        assert_eq!(
            ping_latency("64 bytes from 127.0.0.1: icmp_seq=1 ttl=64 time=0.036 ms"),
            Some("0.036 ms".into())
        );
        assert_eq!(
            ping_latency("\nDisparando ::1\nResposta de ::1: tempo<1ms"),
            Some("<1 ms".into())
        );
        assert_eq!(
            ping_latency("Reply from 192.0.2.1: Destination host unreachable."),
            None
        );
    }

    #[test]
    fn windows_ipv4_requires_success_and_ttl_but_not_an_english_rtt_unit() {
        let rtt = Duration::from_millis(17);
        let localized = "Ответ от 127.0.0.1: число байт=32 время<1мс TTL=128";
        assert_eq!(ping_latency(localized), None);
        assert_eq!(
            ping_result(Some(0), localized, rtt, true),
            Ping::Reply("~17.0 ms".into())
        );
        assert_eq!(ping_result(Some(1), localized, rtt, true), Ping::NoReply);
        assert_eq!(
            ping_result(
                Some(0),
                "Reply from 192.0.2.1: Destination host unreachable.",
                rtt,
                true
            ),
            Ping::NoReply
        );
        let ipv6 = "Resposta de ::1: tempo<1ms";
        assert_eq!(
            ping_result(Some(0), ipv6, rtt, false),
            Ping::Reply("<1 ms".into())
        );
    }
}
