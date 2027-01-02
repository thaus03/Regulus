use std::{
    collections::HashSet,
    env,
    path::Path,
    time::{Duration, Instant},
};

use eframe::egui;
use regulus_core::{
    ConnectionSettings, Entry, Session, SessionTarget, SshAuth, SshTunnelKind, Uuid,
    resolve_jump_hosts,
};
use regulus_ssh::{
    Connection, Endpoint, Event, KnownHosts, REMOTE_FORWARD_BIND_ADDRESS, SshClient, SshOptions,
    Trust,
};
use regulus_vault::Vault;
use tokio::sync::{mpsc::error::TryRecvError, oneshot};
use zeroize::Zeroizing;

use crate::{
    design::{self, ConnectionStatus, TabAction},
    preferences::Preferences,
    secret_input::password_field,
    sessions,
    ssh_files::FilePanel,
    ssh_monitor::Monitor,
    ssh_multi_transfer::{Batch, Host, MultiTransfer, host_label},
    terminal::{Terminal, TerminalInput},
    terminal_export::TerminalExport,
};

const MAX_MULTI_EXEC_TABS: usize = 15;

#[derive(Default)]
pub struct SshTabs {
    tabs: Vec<Tab>,
    active: Option<Uuid>,
    focus: bool,
    client: Option<SshClient>,
    options: SshOptions,
    rename: Option<(Uuid, String)>,
    export: Option<(Uuid, TerminalExport)>,
    multi_exec: Option<MultiExec>,
    multi_transfer: MultiTransfer,
    transfer_routes: Vec<(Uuid, Option<Vec<FileEndpoint>>)>,
    unlock_request: Option<Uuid>,
}

struct MultiExec {
    receiving: HashSet<Uuid>,
    previous_sizes: Vec<(Uuid, regulus_ssh::Size)>,
}

impl MultiExec {
    fn new(connected: impl IntoIterator<Item = Uuid>) -> Self {
        Self {
            receiving: connected.into_iter().collect(),
            previous_sizes: Vec::new(),
        }
    }

    fn targets<'a>(
        &'a self,
        source: Uuid,
        connected: &'a [Uuid],
    ) -> impl Iterator<Item = Uuid> + 'a {
        let broadcast = self.receiving.contains(&source);
        let live = connected.contains(&source);
        connected
            .iter()
            .copied()
            .filter(move |id| live && (*id == source || (broadcast && self.receiving.contains(id))))
    }

    fn set_receiving(&mut self, id: Uuid, enabled: bool) {
        if enabled {
            self.receiving.insert(id);
        } else {
            self.receiving.remove(&id);
        }
    }

    fn includes(&self, id: Uuid) -> bool {
        self.previous_sizes.iter().any(|(member, _)| *member == id)
    }
}

struct Tab {
    id: Uuid,
    session: Session,
    alias: Option<String>,
    connection: Option<Connection>,
    #[cfg(windows)]
    wsl: Option<crate::wsl::Connection>,
    terminal: Terminal,
    files: FilePanel,
    monitor: Option<Monitor>,
    status: Status,
    prompt: Option<Prompt>,
    input_busy: Option<Instant>,
    reconnect_error: Option<String>,
    tunnel_status: Vec<Option<Result<Option<u32>, String>>>,
    file_route: Option<Vec<FileEndpoint>>,
    unread_output: Option<Instant>,
}

const OUTPUT_FLASH: Duration = Duration::from_millis(150);

#[derive(Clone, PartialEq, Eq)]
struct FileEndpoint {
    connection: ConnectionSettings,
    auth: SshAuth,
    credential: Option<Uuid>,
    prompt_for_password: bool,
}

impl FileEndpoint {
    fn resolved(
        session: &Session,
        endpoint: &Endpoint,
        entries: &[Entry],
    ) -> Result<Self, StartError> {
        let named = crate::credentials::reference(session, entries)?.map(|(id, _)| id);
        Ok(Self {
            connection: endpoint.settings.connection.clone(),
            auth: endpoint.settings.auth.clone(),
            credential: named.or(session.credential_id),
            prompt_for_password: endpoint.prompt_for_password,
        })
    }
}

enum Status {
    Connecting,
    Connected { compressed: bool },
    Closed(String),
}

#[derive(Debug)]
struct StartError {
    message: String,
    unlock: bool,
}

impl From<String> for StartError {
    fn from(message: String) -> Self {
        Self {
            message,
            unlock: false,
        }
    }
}

enum Prompt {
    Host {
        host: String,
        fingerprint: String,
        reply: oneshot::Sender<Trust>,
    },
    Passphrase {
        host: String,
        reply: oneshot::Sender<Option<Zeroizing<String>>>,
        secret: Zeroizing<String>,
    },
    Password {
        host: String,
        username: String,
        reply: oneshot::Sender<Option<Zeroizing<String>>>,
        secret: Zeroizing<String>,
    },
}

impl Tab {
    fn record_output(&mut self, viewed: bool) {
        if !viewed && self.connected() {
            self.unread_output = Some(Instant::now());
        }
    }

    fn flash_remaining(&self) -> Option<Duration> {
        let remaining = OUTPUT_FLASH.checked_sub(self.unread_output?.elapsed())?;
        (!remaining.is_zero()).then_some(remaining)
    }

    fn spec(&self) -> design::TabSpec<'_> {
        let unread = self.unread_output;
        let (status, detail) = match &self.status {
            Status::Connecting => (ConnectionStatus::Connecting, ""),
            Status::Connected { .. } if unread.is_some() => (ConnectionStatus::Unread, ""),
            Status::Connected { compressed } => (
                ConnectionStatus::Connected,
                if *compressed {
                    "Compressão SSH ativa (zlib@openssh.com)"
                } else {
                    ""
                },
            ),
            Status::Closed(message) => (ConnectionStatus::Disconnected, message.as_str()),
        };
        design::TabSpec {
            id: self.id,
            icon: if matches!(self.session.target, SessionTarget::Wsl(_)) {
                design::icons::TERMINAL
            } else {
                design::icons::TERMINAL_WINDOW
            },
            name: self.alias.as_deref().unwrap_or(&self.session.name),
            status,
            detail,
            flash: matches!(status, ConnectionStatus::Unread) && self.flash_remaining().is_some(),
        }
    }

    fn connected(&self) -> bool {
        self.has_transport() && matches!(self.status, Status::Connected { .. })
    }

    fn has_transport(&self) -> bool {
        #[cfg(windows)]
        if self.wsl.is_some() {
            return true;
        }
        self.connection.is_some()
    }

    fn ssh_connected(&self) -> bool {
        self.connection.is_some() && self.connected()
    }

    fn same_terminal_type(&self, target: &SessionTarget) -> bool {
        matches!(
            (&self.session.target, target),
            (SessionTarget::Ssh(_), SessionTarget::Ssh(_))
                | (SessionTarget::Wsl(_), SessionTarget::Wsl(_))
        )
    }

    fn input(&self, bytes: Vec<u8>) -> bool {
        #[cfg(windows)]
        if let Some(wsl) = &self.wsl {
            return wsl.input(bytes);
        }
        self.connection
            .as_ref()
            .is_some_and(|connection| connection.input(bytes))
    }

    fn resize(&self, size: regulus_ssh::Size) {
        #[cfg(windows)]
        if let Some(wsl) = &self.wsl {
            wsl.resize(size);
        }
        if let Some(connection) = &self.connection {
            connection.resize(size);
        }
    }

    fn send_user_input(&mut self, ctx: &egui::Context, events: &[TerminalInput]) {
        if self.has_transport() {
            for data in self.terminal.encode_input(events) {
                if !self.input(data) {
                    self.input_busy = Some(Instant::now());
                    ctx.request_repaint();
                    break;
                }
            }
        }
    }

    fn refresh_session(&mut self, entries: &[Entry]) -> Result<(), String> {
        match sessions::locate(entries, self.session.id, None) {
            Some((_, Entry::Session(session))) if self.same_terminal_type(&session.target) => {
                if let (SessionTarget::Ssh(old), SessionTarget::Ssh(new)) =
                    (&self.session.target, &session.target)
                    && (old.connection != new.connection
                        || old.jump_hosts != new.jump_hosts
                        || old.auth != new.auth
                        || self.session.credential_id != session.credential_id
                        || self.session.named_credential_id != session.named_credential_id)
                {
                    self.files.changed_server();
                }
                self.session = session.clone();
                Ok(())
            }
            _ if matches!(self.session.target, SessionTarget::Wsl(_)) => {
                Err("A sessão WSL não está mais disponível.".into())
            }
            _ => Err("A sessão SSH não está mais disponível.".into()),
        }
    }

    fn ready(&mut self, ctx: &egui::Context, preferences: Preferences, output: &mut bool) {
        #[cfg(windows)]
        if self.wsl.is_some() {
            self.ready_wsl(ctx, preferences, output);
            return;
        }
        if self.ssh_connected() {
            self.files.poll(
                ctx,
                self.connection.as_ref().map(|connection| &connection.files),
            );
        }
        let Some(connection) = &mut self.connection else {
            return;
        };
        for _ in 0..64 {
            match connection.events.try_recv() {
                Ok(Event::Connected { compressed }) => {
                    self.status = Status::Connected { compressed };
                    ctx.request_repaint();
                }
                Ok(Event::Monitor(sample)) => {
                    if let Some(monitor) = &mut self.monitor {
                        monitor.record(sample);
                    }
                }
                Ok(Event::Tunnel {
                    index,
                    error,
                    reported_port,
                }) => {
                    if let Some(status) = self.tunnel_status.get_mut(index) {
                        *status = Some(error.map_or(Ok(reported_port), Err));
                    }
                }
                Ok(Event::Output(data)) => {
                    *output |= !data.is_empty();
                    for reply in self.terminal.advance(&data, preferences.terminal_colors) {
                        if !connection.input(reply) {
                            self.input_busy = Some(Instant::now());
                        }
                    }
                }
                Ok(Event::VerifyHost {
                    host,
                    fingerprint,
                    reply,
                }) => {
                    self.prompt = Some(Prompt::Host {
                        host,
                        fingerprint,
                        reply,
                    });
                }
                Ok(Event::Passphrase { host, reply }) => {
                    self.prompt = Some(Prompt::Passphrase {
                        host,
                        reply,
                        secret: Zeroizing::default(),
                    });
                }
                Ok(Event::Password {
                    host,
                    username,
                    reply,
                }) => {
                    self.prompt = Some(Prompt::Password {
                        host,
                        username,
                        reply,
                        secret: Zeroizing::default(),
                    });
                }
                Ok(Event::Closed(result)) => {
                    self.status = Status::Closed(match result {
                        Ok(Some(code)) => format!("O shell remoto encerrou (código {code})."),
                        Ok(None) => "A conexão foi encerrada.".into(),
                        Err(error) => error.to_string(),
                    });
                    self.connection = None;
                    self.files.disconnected();
                    if let Some(monitor) = &mut self.monitor {
                        monitor.record(None);
                    }
                    self.prompt = None;
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.status = Status::Closed("A conexão foi encerrada.".into());
                    self.connection = None;
                    self.files.disconnected();
                    if let Some(monitor) = &mut self.monitor {
                        monitor.record(None);
                    }
                    self.prompt = None;
                    return;
                }
            }
        }
        ctx.request_repaint();
    }

    #[cfg(windows)]
    fn ready_wsl(&mut self, ctx: &egui::Context, preferences: Preferences, output: &mut bool) {
        let wsl = self.wsl.as_ref().unwrap();
        for _ in 0..64 {
            let error = match wsl.events.try_recv() {
                Ok(crate::wsl::Event::Connected) => {
                    self.status = Status::Connected { compressed: false };
                    continue;
                }
                Ok(crate::wsl::Event::Output(bytes)) => {
                    *output |= !bytes.is_empty();
                    for reply in self.terminal.advance(&bytes, preferences.terminal_colors) {
                        if !wsl.input(reply) {
                            self.input_busy = Some(Instant::now());
                        }
                    }
                    continue;
                }
                Ok(crate::wsl::Event::Closed(error)) => error,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    "A sessão WSL foi encerrada.".into()
                }
            };
            self.wsl = None;
            self.status = Status::Closed(error);
            return;
        }
        ctx.request_repaint();
    }

    #[cfg(windows)]
    fn start_wsl(
        &mut self,
        ctx: &egui::Context,
        settings: regulus_core::WslSettings,
    ) -> Result<(), StartError> {
        let connection = crate::wsl::Connection::open(ctx, settings, self.terminal.size)?;
        self.wsl = Some(connection);
        self.terminal.reset_for_connection();
        self.status = Status::Connecting;
        self.input_busy = None;
        self.reconnect_error = None;
        Ok(())
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        client: &SshClient,
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: &Path,
        options: StartOptions,
    ) -> Result<(), StartError> {
        let mut file_route = Vec::new();
        let jumps = resolve_jump_hosts(entries, &self.session)
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|hop| -> Result<Endpoint, StartError> {
                let resolved = endpoint(hop, entries, vault).map_err(|mut error| {
                    error.message = format!("Salto SSH «{}»: {}", hop.name, error.message);
                    error
                })?;
                file_route.push(FileEndpoint::resolved(hop, &resolved, entries)?);
                Ok(resolved)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut destination = endpoint(&self.session, entries, vault)?;
        file_route.push(FileEndpoint::resolved(
            &self.session,
            &destination,
            entries,
        )?);
        let same_terminal_route = self.file_route.as_ref().is_some_and(|previous| {
            previous
                .iter()
                .map(|endpoint| &endpoint.connection)
                .eq(file_route.iter().map(|endpoint| &endpoint.connection))
        });
        if self
            .file_route
            .as_ref()
            .is_some_and(|old| old != &file_route)
        {
            self.files.changed_server();
        }
        self.file_route = Some(file_route);
        if options.multi_exec_active {
            destination.settings.startup_command = None;
        }
        let tunnel_count = destination.settings.tunnels.len();
        let known_hosts = KnownHosts {
            openssh: env::home_dir().map(|path| path.join(".ssh").join("known_hosts")),
            regulus: dir.join("known_hosts"),
        };
        let ctx = ctx.clone();
        let size = self.terminal.size;
        if same_terminal_route {
            self.terminal.reset_preserving_history();
        } else {
            self.terminal.reset_for_connection();
        }
        self.files.disconnected();
        self.monitor = options.ssh.remote_monitor.then(Monitor::connecting);
        self.prompt = None;
        self.connection = Some(client.connect_via(
            destination,
            jumps,
            options.ssh,
            known_hosts,
            size,
            move || {
                ctx.request_repaint();
            },
        ));
        self.status = Status::Connecting;
        self.tunnel_status = vec![None; tunnel_count];
        self.input_busy = None;
        self.reconnect_error = None;
        Ok(())
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        focus: bool,
        allow_input: bool,
        preferences: &mut Preferences,
        compact: bool,
    ) -> bool {
        let reconnect = if let Status::Closed(error) = &self.status {
            if !self.terminal.has_output() {
                return self.terminal.show_disconnected(
                    ui,
                    error,
                    &self.session,
                    allow_input,
                    *preferences,
                );
            }
            ui.horizontal(|ui| {
                let reconnect = ui
                    .add_enabled(allow_input, egui::Button::new("Reconectar"))
                    .clicked();
                crate::server_monitor::monitor_button(ui, &self.session, allow_input);
                ui.add(egui::Label::new(error).truncate())
                    .on_hover_text(error);
                reconnect
            })
            .inner
        } else {
            false
        };
        let online = matches!(self.status, Status::Connected { .. });
        self.show_input_warning(ui);
        if !compact && matches!(self.session.target, SessionTarget::Ssh(_)) {
            let preferred_terminal_height = self.terminal.height_for_rows(ui, *preferences, 4);
            let monitor_height = self
                .monitor
                .as_ref()
                .map_or(0.0, |monitor| monitor.summary_height(ui));
            let min_terminal_height = if monitor_height > 0.0
                && preferred_terminal_height + monitor_height > ui.available_height()
            {
                (1..4)
                    .rev()
                    .map(|rows| self.terminal.height_for_rows(ui, *preferences, rows))
                    .find(|height| height + monitor_height <= ui.available_height())
                    .unwrap_or(preferred_terminal_height)
            } else {
                preferred_terminal_height
            };
            self.show_tunnels(ui, min_terminal_height + monitor_height);
            if let SessionTarget::Ssh(settings) = &self.session.target
                && let Some(monitor) = &mut self.monitor
            {
                monitor.show(
                    ui,
                    &settings.connection.host,
                    online,
                    allow_input,
                    min_terminal_height,
                );
            }
            let client = self
                .connection
                .as_ref()
                .filter(|_| online)
                .map(|connection| &connection.files);
            self.files.show(ui, client, allow_input, preferences);
        }
        let keyboard = allow_input && (compact || !self.files.has_dialog());
        let output = self.terminal.show(
            ui,
            focus && keyboard,
            online,
            keyboard,
            !compact && self.files.path_has_focus(ui.ctx()),
            *preferences,
        );
        if self.has_transport() {
            self.resize(self.terminal.size);
            for data in output {
                if !self.input(data) {
                    self.input_busy = Some(Instant::now());
                    ui.ctx().request_repaint();
                    break;
                }
            }
        }
        reconnect
    }

    fn show_input_warning(&self, ui: &mut egui::Ui) {
        if self.reconnect_error.is_some()
            || self
                .input_busy
                .is_some_and(|since| since.elapsed() < Duration::from_secs(4))
        {
            ui.horizontal_wrapped(|ui| {
                if let Some(error) = &self.reconnect_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if let Some(since) = self.input_busy
                    && since.elapsed() < Duration::from_secs(4)
                {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        "Envio congestionado: parte da entrada não foi enviada.",
                    );
                    ui.ctx().request_repaint_after(
                        Duration::from_secs(4).saturating_sub(since.elapsed()),
                    );
                }
            });
        }
    }

    fn tile(
        &mut self,
        ui: &mut egui::Ui,
        focus: bool,
        allow_input: bool,
        receiving: &mut bool,
        amber: egui::Color32,
        preferences: Preferences,
    ) -> Vec<TerminalInput> {
        let connected = self.connected();
        let stroke = if *receiving {
            egui::Stroke::new(1.0_f32, amber)
        } else {
            ui.visuals().widgets.noninteractive.bg_stroke
        };
        let dense = ui.available_height() < 76.0;
        let narrow = dense || ui.available_width() < 160.0;
        egui::Frame::new()
            .stroke(stroke)
            .corner_radius(if dense { 4 } else { 6 })
            .inner_margin(if dense {
                egui::Margin::symmetric(2, 1)
            } else {
                egui::Margin::same(4)
            })
            .show(ui, |ui| {
                let spacing = ui.spacing_mut();
                spacing.item_spacing = if dense {
                    egui::vec2(4.0, 1.0)
                } else {
                    egui::Vec2::splat(4.0)
                };
                spacing.interact_size.y = if dense { 12.0 } else { 18.0 };
                if dense {
                    spacing.icon_width = 10.0;
                    spacing.icon_width_inner = 6.0;
                }
                let header = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                let status = match &self.status {
                    Status::Closed(error) => Some(error.as_str()),
                    Status::Connecting => Some("Conectando…"),
                    Status::Connected { .. } => None,
                };
                let layout = egui::Layout::right_to_left(egui::Align::Center);
                let mut draw_header = |ui: &mut egui::Ui| {
                    let label = if *receiving { "Recebendo" } else { "Excluído" };
                    let checkbox = ui
                        .add_enabled(
                            allow_input && connected,
                            egui::Checkbox::new(receiving, if narrow { "" } else { label }),
                        )
                        .on_hover_text(label);
                    if narrow {
                        checkbox.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::Checkbox,
                                allow_input && connected,
                                *receiving,
                                "Receber comandos",
                            )
                        });
                    }
                    if checkbox.changed() {
                        ui.ctx().request_repaint();
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let name = self.alias.as_deref().unwrap_or(&self.session.name);
                        let mut title = if narrow {
                            egui::RichText::new(name)
                        } else {
                            egui::RichText::new(format!(
                                "{}  {name}",
                                design::icons::TERMINAL_WINDOW
                            ))
                        };
                        if dense {
                            title = title.size(10.0);
                            let busy = self
                                .input_busy
                                .filter(|since| since.elapsed() < Duration::from_secs(4));
                            if let Some(since) = busy {
                                ui.ctx().request_repaint_after(
                                    Duration::from_secs(4).saturating_sub(since.elapsed()),
                                );
                            }
                            for warning in [
                                status,
                                self.reconnect_error.as_deref(),
                                busy.map(
                                    |_| "Envio congestionado: parte da entrada não foi enviada.",
                                ),
                            ]
                            .into_iter()
                            .flatten()
                            {
                                ui.label(egui::RichText::new(design::icons::WARNING).size(10.0))
                                    .on_hover_text(warning);
                            }
                        }
                        ui.add(egui::Label::new(title).truncate())
                            .on_hover_text(name);
                    });
                };
                if dense {
                    let (_, rect) = ui.allocate_space(header);
                    let mut header_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt("header")
                            .max_rect(rect)
                            .layout(layout),
                    );
                    header_ui.set_clip_rect(header_ui.clip_rect().intersect(rect));
                    draw_header(&mut header_ui);
                } else {
                    ui.allocate_ui_with_layout(header, layout, draw_header);
                }
                if !dense {
                    if let Some(status) = status {
                        ui.add(egui::Label::new(egui::RichText::new(status).weak()).truncate())
                            .on_hover_text(status);
                    }
                    self.show_input_warning(ui);
                }
                let input = self.terminal.show_multi_exec(
                    ui,
                    focus && allow_input,
                    connected && allow_input,
                    preferences,
                );
                self.resize(self.terminal.size);
                input
            })
            .inner
    }

    fn show_tunnels(&self, ui: &mut egui::Ui, reserved_height: f32) {
        let SessionTarget::Ssh(settings) = &self.session.target else {
            return;
        };
        if settings.tunnels.is_empty() {
            return;
        }
        let spacing = ui.spacing().item_spacing.y;
        let header_height = ui.spacing().interact_size.y + spacing;
        if ui.available_height() < reserved_height + header_height {
            return;
        }
        let failed = self
            .tunnel_status
            .iter()
            .filter(|status| matches!(status, Some(Err(_))))
            .count();
        let heading = if failed != 0 && !matches!(self.status, Status::Closed(_)) {
            format!("Túneis SSH · {failed} com erro")
        } else {
            format!("Túneis SSH · {}", settings.tunnels.len())
        };
        let show_list = |ui: &mut egui::Ui, height: f32| {
            egui::ScrollArea::vertical()
                    .id_salt("tunnel-status")
                    .max_height(height.min(84.0))
                    .min_scrolled_height(0.0)
                    .show(ui, |ui| {
                        for (index, tunnel) in settings.tunnels.iter().enumerate() {
                            let port = tunnel.listen_port;
                            let label = match &tunnel.kind {
                                SshTunnelKind::Local { host, port: target } => {
                                    format!("-L · local 127.0.0.1:{port} → {host} ({target})")
                                }
                                SshTunnelKind::Remote { host, port: target } => {
                                    remote_tunnel_label(port, host, *target)
                                }
                                SshTunnelKind::Dynamic => format!("-D · SOCKS5 127.0.0.1:{port}"),
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.label(label);
                                match (
                                    &self.status,
                                    self.tunnel_status.get(index).and_then(Option::as_ref),
                                ) {
                                    (Status::Closed(_), _) => {
                                        ui.weak("Fechado");
                                    }
                                    (_, Some(Ok(reported_port))) => {
                                        ui.strong("Ativo");
                                        if matches!(tunnel.kind, SshTunnelKind::Remote { .. }) {
                                            ui.weak("O servidor não informa o endereço de escuta real (GatewayPorts).");
                                            if let Some(warning) = remote_tunnel_port_warning(port, *reported_port) {
                                                ui.colored_label(ui.visuals().warn_fg_color, warning);
                                            }
                                        }
                                    }
                                    (_, Some(Err(error))) => {
                                        ui.colored_label(ui.visuals().error_fg_color, error);
                                    }
                                    _ => {
                                        ui.weak("Aguardando…");
                                    }
                                }
                            });
                        }
                    });
        };
        let body_height = ui.available_height() - reserved_height - header_height - spacing;
        if body_height < ui.text_style_height(&egui::TextStyle::Body) {
            let width = ui.available_width().min(440.0);
            egui::containers::menu::MenuButton::new(heading)
                .config(
                    egui::containers::menu::MenuConfig::new()
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
                )
                .ui(ui, |ui| {
                    ui.set_width(width);
                    show_list(ui, 84.0);
                });
        } else {
            egui::CollapsingHeader::new(heading)
                .id_salt("ssh-tunnels")
                .default_open(true)
                .show(ui, |ui| show_list(ui, body_height));
        }
    }
}

fn remote_tunnel_label(port: u16, host: &str, target: u16) -> String {
    format!("-R · solicitado {REMOTE_FORWARD_BIND_ADDRESS}:{port} → {host} ({target})")
}

fn remote_tunnel_port_warning(requested: u16, reported: Option<u32>) -> Option<String> {
    reported
        .filter(|&port| port != u32::from(requested))
        .map(|port| format!("O servidor informou a porta {port}, diferente da solicitada."))
}

fn endpoint(
    session: &Session,
    entries: &[Entry],
    vault: Option<&Vault>,
) -> Result<Endpoint, StartError> {
    let SessionTarget::Ssh(settings) = &session.target else {
        return Err("A sessão não usa SSH.".to_owned().into());
    };
    let mut settings = settings.clone();
    let reference = crate::credentials::reference(session, entries)?;
    let mut shared_key = None;
    let password = if let Some((id, _)) = reference {
        let vault = vault
            .filter(|vault| vault.is_unlocked())
            .ok_or_else(|| StartError {
                message: "Desbloqueie o cofre para usar a credencial.".into(),
                unlock: vault.is_some_and(|vault| matches!(vault.exists(), Ok(true))),
            })?;
        let credential = vault
            .named_credentials()
            .map_err(|error| error.to_string())?
            .get(&id)
            .ok_or_else(|| {
                "Credencial não encontrada no cofre. Edite o host para escolher outra autenticação."
                    .to_owned()
            })?;
        settings.connection.username = Some(credential.username.clone());
        settings.auth = SshAuth::Password;
        match &credential.secret {
            regulus_vault::CredentialSecret::Password(password) => Some(password.clone()),
            regulus_vault::CredentialSecret::SshKey {
                private_key,
                passphrase,
            } => {
                shared_key = Some(regulus_ssh::SharedKey {
                    private_key: private_key.clone(),
                    passphrase: passphrase.clone(),
                });
                None
            }
        }
    } else if matches!(settings.auth, SshAuth::Password) && !session.prompt_for_password {
        let id = session
            .credential_id
            .ok_or_else(|| "Salve uma senha no cofre para esta sessão.".to_owned())?;
        let vault = vault
            .filter(|vault| vault.is_unlocked())
            .ok_or_else(|| StartError {
                message: "Desbloqueie o cofre para usar a senha da sessão.".into(),
                unlock: vault.is_some_and(|vault| matches!(vault.exists(), Ok(true))),
            })?;
        let password = vault
            .get_password(id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "A senha da sessão não foi encontrada no cofre.".to_owned())?;
        Some(Zeroizing::new(password.to_owned()))
    } else {
        None
    };
    Ok(Endpoint {
        settings,
        password,
        shared_key,
        prompt_for_password: reference.is_none() && session.prompt_for_password,
    })
}

#[derive(Default)]
struct StartOptions {
    ssh: SshOptions,
    multi_exec_active: bool,
}

impl SshTabs {
    pub fn set_options(&mut self, options: SshOptions) {
        self.options = options;
    }

    fn start_tab(
        &mut self,
        ctx: &egui::Context,
        id: Uuid,
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: &Path,
    ) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return false;
        };
        let result = (|| {
            if let SessionTarget::Wsl(settings) = &tab.session.target {
                #[cfg(windows)]
                return tab.start_wsl(ctx, settings.clone());
                #[cfg(not(windows))]
                {
                    let _ = settings;
                    return Err("Sessões WSL locais estão disponíveis apenas no Windows."
                        .to_owned()
                        .into());
                }
            }
            if self.client.is_none() {
                self.client = Some(SshClient::new().map_err(|error| error.to_string())?);
            }
            tab.start(
                ctx,
                self.client.as_ref().unwrap(),
                entries,
                vault,
                dir,
                StartOptions {
                    ssh: self.options,
                    multi_exec_active: self
                        .multi_exec
                        .as_ref()
                        .is_some_and(|mode| mode.includes(id)),
                },
            )
        })();
        self.focus = true;
        match result {
            Ok(()) => {
                if let Some(host) = self
                    .multi_transfer
                    .hosts
                    .iter_mut()
                    .find(|host| host.id == id)
                {
                    host.disconnect();
                }
                if let Some(mode) = &mut self.multi_exec {
                    mode.set_receiving(id, false);
                }
                true
            }
            Err(error) => {
                if error.unlock {
                    self.unlock_request = Some(id);
                }
                if tab.has_transport() {
                    tab.reconnect_error = Some(error.message);
                } else {
                    tab.status = Status::Closed(error.message);
                }
                false
            }
        }
    }

    pub fn take_unlock_request(&mut self) -> Option<Uuid> {
        self.unlock_request.take()
    }

    pub fn reconnect(
        &mut self,
        ctx: &egui::Context,
        id: Uuid,
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: &Path,
    ) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let previous = tab.session.clone();
        match tab.refresh_session(entries) {
            Ok(()) => {
                if !self.start_tab(ctx, id, entries, vault, dir)
                    && let Some(tab) = self
                        .tabs
                        .iter_mut()
                        .find(|tab| tab.id == id && tab.has_transport())
                {
                    tab.session = previous;
                }
            }
            Err(error) => {
                tab.connection = None;
                #[cfg(windows)]
                {
                    tab.wsl = None;
                }
                tab.files.disconnected();
                tab.prompt = None;
                tab.reconnect_error = None;
                tab.status = Status::Closed(error);
            }
        }
    }

    pub fn open(
        &mut self,
        ctx: &egui::Context,
        session: Session,
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: &Path,
    ) {
        let id = Uuid::new_v4();
        self.tabs.push(Tab {
            id,
            session,
            alias: None,
            connection: None,
            #[cfg(windows)]
            wsl: None,
            terminal: Terminal::default(),
            files: FilePanel::default(),
            monitor: None,
            status: Status::Connecting,
            prompt: None,
            input_busy: None,
            reconnect_error: None,
            tunnel_status: Vec::new(),
            file_route: None,
            unread_output: None,
        });
        self.select(id);
        self.start_tab(ctx, id, entries, vault, dir);
    }

    pub fn poll(&mut self, ctx: &egui::Context, preferences: Preferences) {
        for tab in &mut self.tabs {
            let mut output = false;
            tab.ready(ctx, preferences, &mut output);
            let viewed = Some(tab.id) == self.active;
            if viewed || !tab.connected() {
                tab.unread_output = None;
            }
            if output {
                tab.record_output(viewed);
            }
            if let Some(remaining) = tab.flash_remaining() {
                ctx.request_repaint_after(remaining);
            }
            if !tab.connected()
                && let Some(mode) = &mut self.multi_exec
            {
                mode.set_receiving(tab.id, false);
            }
        }
        for host in &mut self.multi_transfer.hosts {
            let tab = self.tabs.iter().find(|tab| tab.id == host.id);
            if let Some(tab) = tab
                && self
                    .transfer_routes
                    .iter()
                    .any(|(id, route)| *id == tab.id && *route == tab.file_route)
            {
                host.poll(
                    ctx,
                    tab.connection
                        .as_ref()
                        .filter(|_| tab.ssh_connected())
                        .map(|c| &c.files),
                    preferences.confirm_overwrite,
                );
            } else {
                host.invalidate();
            }
        }
    }

    pub fn hide(&mut self) {
        self.active = None;
        if self.in_multi_exec() {
            self.stop_multi_exec();
        }
    }

    pub fn tab_ids(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.tabs.iter().map(|tab| tab.id)
    }

    pub fn active(&self) -> Option<Uuid> {
        self.active
    }

    pub fn select(&mut self, id: Uuid) {
        if self
            .multi_exec
            .as_ref()
            .is_some_and(|mode| !mode.includes(id))
        {
            self.stop_multi_exec();
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            tab.unread_output = None;
        }
        self.active = Some(id);
        self.focus = true;
    }

    pub fn blocks_shortcuts(&self) -> bool {
        self.has_modal()
            || self
                .tabs
                .iter()
                .any(|tab| Some(tab.id) == self.active && tab.terminal.has_focus)
    }

    pub fn has_modal(&self) -> bool {
        self.rename.is_some()
            || self.export.is_some()
            || self.multi_transfer.open
            || self.tabs.iter().any(|tab| {
                tab.prompt.is_some()
                    || (Some(tab.id) == self.active
                        && self.multi_exec.is_none()
                        && tab.files.has_dialog())
            })
    }

    pub fn tab_specs(&self) -> impl Iterator<Item = design::TabSpec<'_>> {
        self.tabs.iter().map(Tab::spec)
    }

    pub fn tabs(
        &mut self,
        ui: &mut egui::Ui,
        widths: &[Option<f32>],
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: Option<&Path>,
        focus_action: Option<&str>,
    ) -> (bool, bool) {
        let mut action = None;
        let mut selected = None;
        for (tab, width) in self.tabs.iter().zip(widths) {
            let Some(width) = *width else { continue };
            ui.push_id(tab.id, |ui| {
                let (clicked, item) = design::connection_tab(
                    ui,
                    tab.spec(),
                    width,
                    self.active == Some(tab.id),
                    design::TabMenu {
                        focus: focus_action,
                        terminal_export: true,
                    },
                );
                if clicked {
                    selected = Some(tab.id);
                }
                if let Some(item) = item {
                    action = Some((tab.id, item));
                }
            });
        }
        if let Some(id) = selected {
            self.select(id);
        }
        let (acted, focus) = action.map_or((false, false), |(id, item)| {
            self.tab_action(ui.ctx(), id, Some(item), entries, vault, dir)
        });
        (selected.is_some() || acted, focus)
    }

    pub fn tab_action(
        &mut self,
        ctx: &egui::Context,
        id: Uuid,
        item: Option<TabAction>,
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: Option<&Path>,
    ) -> (bool, bool) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return (false, false);
        };
        if matches!(item, Some(TabAction::Close)) {
            self.tabs.remove(index);
            if let Some(mode) = &mut self.multi_exec {
                mode.set_receiving(id, false);
                mode.previous_sizes.retain(|(member, _)| *member != id);
                if mode.previous_sizes.is_empty() {
                    self.multi_exec = None;
                }
            }
            if self.active == Some(id) {
                let next = if let Some(mode) = &self.multi_exec {
                    mode.previous_sizes.first().map(|(id, _)| *id)
                } else {
                    self.tabs
                        .get(index)
                        .or_else(|| self.tabs.last())
                        .map(|tab| tab.id)
                };
                if let Some(id) = next {
                    self.select(id);
                } else {
                    self.active = None;
                    self.focus = true;
                }
            }
            return (false, false);
        }
        if item.is_none() || matches!(item, Some(TabAction::Focus)) {
            self.select(id);
            return (true, item.is_some());
        }
        if let Some(item) = item {
            let tab = &self.tabs[index];
            match item {
                TabAction::Close | TabAction::Focus => {}
                TabAction::Rename => {
                    self.rename =
                        Some((id, tab.alias.as_ref().unwrap_or(&tab.session.name).clone()))
                }
                TabAction::Export => {
                    self.export = Some((
                        id,
                        TerminalExport::new(
                            tab.alias.as_ref().unwrap_or(&tab.session.name).clone(),
                        ),
                    ));
                }
                TabAction::Duplicate => {
                    if let Some(dir) = dir
                        && let Some((_, Entry::Session(session))) =
                            sessions::locate(entries, tab.session.id, None)
                        && tab.same_terminal_type(&session.target)
                    {
                        let session = session.clone();
                        self.open(ctx, session, entries, vault, dir);
                        return (true, false);
                    }
                }
                TabAction::Reconnect => {
                    if let Some(dir) = dir {
                        self.reconnect(ctx, id, entries, vault, dir);
                        self.select(id);
                        return (true, false);
                    }
                }
            }
        }
        (false, false)
    }

    pub fn sftp_toggle(&mut self, ui: &mut egui::Ui) {
        if let Some(tab) = self.tabs.iter_mut().find(|tab| Some(tab.id) == self.active)
            && matches!(tab.session.target, SessionTarget::Ssh(_))
            && matches!(tab.status, Status::Connected { .. })
            && ui
                .add_enabled(
                    self.multi_exec.is_none(),
                    egui::Button::new(format!("{}  SFTP", design::icons::FOLDER_SIMPLE))
                        .selected(tab.files.open),
                )
                .on_hover_text("Alternar painel SFTP")
                .clicked()
        {
            tab.files.open = !tab.files.open;
        }
    }

    pub fn has_multi_transfer_toggle(&self) -> bool {
        self.ssh_hosts().next().is_some() || !self.multi_transfer.hosts.is_empty()
    }

    fn ssh_hosts(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().filter(|tab| tab.ssh_connected())
    }

    pub fn multi_transfer_toggle(&mut self, ui: &mut egui::Ui) {
        if ui
            .button("Multi-SFTP")
            .on_hover_text("Multi-transferência SFTP")
            .clicked()
        {
            self.multi_transfer.open = true;
        }
    }

    fn show_multi_transfer(&mut self, ctx: &egui::Context) {
        let hosts = self
            .ssh_hosts()
            .filter_map(|tab| {
                let connection = &tab.file_route.as_ref()?.last()?.connection;
                let name = tab.alias.as_deref().unwrap_or(&tab.session.name);
                Some((tab.id, host_label(name, connection)))
            })
            .collect::<Vec<_>>();
        if let Some(Batch {
            sources,
            destination,
            commands,
            selected,
        }) = self.multi_transfer.show(ctx, &hosts)
        {
            self.transfer_routes.clear();
            self.multi_transfer.sources = sources;
            self.multi_transfer.destination = destination;
            self.multi_transfer.hosts = self
                .tabs
                .iter()
                .filter(|tab| tab.ssh_connected() && selected.contains(&tab.id))
                .map(|tab| {
                    self.transfer_routes.push((tab.id, tab.file_route.clone()));
                    Host::new(
                        tab.id,
                        tab.alias.as_deref().unwrap_or(&tab.session.name).to_owned(),
                        commands
                            .iter()
                            .map(|(label, command)| (label.clone(), command.clone().resumable()))
                            .collect(),
                    )
                })
                .collect();
            ctx.request_repaint();
        }
    }

    pub fn has_multi_exec_toggle(&self) -> bool {
        !self.tabs.is_empty()
            && (self.tabs.len() <= MAX_MULTI_EXEC_TABS || self.tabs.iter().any(Tab::connected))
    }

    pub fn multi_exec_toggle(&mut self, ui: &mut egui::Ui) -> bool {
        let button = egui::Button::new("MultiExec");
        if !ui.add(button).clicked() {
            return false;
        }
        self.start_multi_exec()
    }

    fn start_multi_exec(&mut self) -> bool {
        let limited = self.tabs.len() > MAX_MULTI_EXEC_TABS;
        let members = self
            .tabs
            .iter()
            .filter(|tab| !limited || tab.connected())
            .take(MAX_MULTI_EXEC_TABS);
        let Some(first) = members.clone().next() else {
            return false;
        };
        let mut mode = MultiExec::new(
            members
                .clone()
                .filter(|tab| tab.connected())
                .map(|tab| tab.id),
        );
        mode.previous_sizes = members.map(|tab| (tab.id, tab.terminal.size)).collect();
        self.active = self
            .active
            .filter(|id| mode.includes(*id))
            .or(Some(first.id));
        self.multi_exec = Some(mode);
        self.focus = true;
        true
    }

    fn stop_multi_exec(&mut self) {
        if let Some(mode) = self.multi_exec.take() {
            for (id, size) in mode.previous_sizes {
                if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
                    tab.terminal.restore_size(size);
                    tab.resize(size);
                }
            }
        }
        self.focus = true;
    }

    pub fn in_multi_exec(&self) -> bool {
        self.multi_exec.is_some()
    }

    pub fn multi_exec_recipients(&self) -> usize {
        self.multi_exec.as_ref().map_or(0, |mode| {
            self.tabs
                .iter()
                .filter(|tab| tab.connected() && mode.receiving.contains(&tab.id))
                .count()
        })
    }

    pub fn multi_exec_limit_notice(&self) -> Option<String> {
        let inside = self.multi_exec.as_ref()?.previous_sizes.len();
        let total = self.tabs.len();
        (inside < total).then(|| {
            format!(
                "{}  {inside}/{total} sessões · {} fora do MultiExec",
                design::icons::WARNING,
                total - inside
            )
        })
    }

    pub fn multi_exec_controls(&mut self, ui: &mut egui::Ui, count: &str, notice: Option<&str>) {
        ui.colored_label(multi_exec_amber(ui), count);
        if let Some(notice) = notice {
            ui.colored_label(multi_exec_amber(ui), notice);
        }
        let label = "Sair do MultiExec";
        let exit = ui
            .add(
                egui::Button::new(design::icons::SIGN_OUT)
                    .min_size(egui::Vec2::splat(design::TAB_HEIGHT)),
            )
            .on_hover_text(label);
        exit.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
        });
        if exit.clicked() {
            self.stop_multi_exec();
            ui.ctx().request_repaint();
        }
    }

    fn multi_exec_workspace(
        &mut self,
        ui: &mut egui::Ui,
        allow_input: bool,
        preferences: Preferences,
    ) {
        let amber = multi_exec_amber(ui);
        let mode = self.multi_exec.as_mut().unwrap();
        let rows = mode.previous_sizes.len().div_ceil(2);
        if rows == 0 {
            return;
        }
        let (_, grid) = ui.allocate_space(ui.available_size());
        let gap = if grid.height() / (rows as f32) < 40.0 {
            2.0
        } else {
            4.0
        };
        let width = ((grid.width() - gap) / 2.0).max(0.0);
        let height = ((grid.height() - gap * (rows - 1) as f32) / rows as f32).max(0.0);
        let mut pending = Vec::new();
        let mut index = 0;
        for tab in &mut self.tabs {
            if !mode.includes(tab.id) {
                continue;
            }
            let rect = egui::Rect::from_min_size(
                grid.min
                    + egui::vec2(
                        (index % 2) as f32 * (width + gap),
                        (index / 2) as f32 * (height + gap),
                    ),
                egui::vec2(width, height),
            );
            index += 1;
            let mut tile = ui.new_child(
                egui::UiBuilder::new()
                    .id(("multi-exec-tile", tab.id))
                    .layout(egui::Layout::top_down(egui::Align::Min))
                    .max_rect(rect),
            );
            tile.set_clip_rect(tile.clip_rect().intersect(rect));
            let focus = self.focus && self.active == Some(tab.id) && allow_input;
            let mut receiving = mode.receiving.contains(&tab.id) && tab.connected();
            let events = tab.tile(
                &mut tile,
                focus,
                allow_input,
                &mut receiving,
                amber,
                preferences,
            );
            mode.set_receiving(tab.id, receiving);
            if !events.is_empty() {
                pending.push((tab.id, events));
            }
        }
        self.focus &= !allow_input;
        let focused = ui.ctx().memory(|memory| memory.focused());
        let source = self
            .tabs
            .iter()
            .find(|tab| {
                focused.is_some() && tab.terminal.focus_id == focused && mode.includes(tab.id)
            })
            .map(|tab| tab.id);
        if let Some(source) = source {
            self.active = Some(source);
            if let Some((_, events)) = pending.into_iter().find(|(id, _)| *id == source) {
                let connected = self
                    .tabs
                    .iter()
                    .filter(|tab| tab.connected() && mode.includes(tab.id))
                    .map(|tab| tab.id)
                    .collect::<Vec<_>>();
                let targets = mode.targets(source, &connected).collect::<HashSet<_>>();
                for tab in self.tabs.iter_mut().filter(|tab| targets.contains(&tab.id)) {
                    tab.send_user_input(ui.ctx(), &events);
                }
            }
        }
    }

    pub fn has_sftp_toggle(&self) -> bool {
        self.tabs.iter().any(|tab| {
            Some(tab.id) == self.active
                && matches!(tab.session.target, SessionTarget::Ssh(_))
                && matches!(tab.status, Status::Connected { .. })
        })
    }

    pub fn workspace(
        &mut self,
        ui: &mut egui::Ui,
        blocked: bool,
        preferences: &mut Preferences,
        compact: bool,
    ) -> (bool, Option<Uuid>) {
        let Some(id) = self.active else {
            return (false, None);
        };
        let allow_input = !blocked
            && self.rename.is_none()
            && self.export.is_none()
            && !self.multi_transfer.open
            && !self.tabs.iter().any(|tab| tab.prompt.is_some());
        if self.multi_exec.is_some() {
            self.multi_exec_workspace(ui, allow_input, *preferences);
            return (true, None);
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            let focus = self.focus && allow_input;
            self.focus &= !allow_input;
            let reconnect = ui
                .push_id(id, |ui| {
                    tab.show(ui, focus, allow_input, preferences, compact)
                })
                .inner;
            return (true, reconnect.then_some(id));
        }
        (true, None)
    }

    pub fn prompt(&mut self, ctx: &egui::Context) {
        if let Some((id, export)) = &mut self.export {
            if self
                .tabs
                .iter()
                .find(|tab| tab.id == *id)
                .is_none_or(|tab| export.show(ctx, &tab.terminal))
            {
                self.export = None;
                self.focus = true;
            }
            return;
        }
        if let Some((id, draft)) = &mut self.rename {
            if let Some(save) = design::rename_tab(ctx, *id, draft) {
                if save && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == *id) {
                    tab.alias = Some(draft.trim().to_owned());
                }
                self.rename = None;
            }
            return;
        }
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.prompt.is_some()) else {
            self.show_multi_transfer(ctx);
            return;
        };
        let Some(mut prompt) = tab.prompt.take() else {
            return;
        };
        let modal = egui::Modal::new(egui::Id::new(("ssh-prompt", tab.id))).show(ctx, |ui| {
            ui.set_max_width(420.0);
            match &mut prompt {
                Prompt::Host { host, fingerprint, .. } => {
                    ui.heading("Chave de servidor SSH desconhecida");
                    ui.label(format!("Sessão: {} • {host}", tab.session.name));
                    ui.monospace(fingerprint.as_str());
                    ui.label("Confirme a impressão digital com o administrador do servidor antes de aceitar.");
                    let mut decision = None;
                    ui.horizontal_wrapped(|ui| {
                        for (label, action) in [("Cancelar", Trust::Reject), ("Aceitar uma vez", Trust::Once), ("Aceitar sempre", Trust::Always)] {
                            if ui.button(label).clicked() { decision = Some(action); }
                        }
                    });
                    decision
                }
                Prompt::Passphrase { host, secret, .. } => {
                    ui.heading("Frase secreta da chave SSH");
                    ui.label(format!("Sessão: {} • {host}", tab.session.name));
                    password_field(ui, secret, "Não será gravada");
                    let mut decision = None;
                    ui.horizontal(|ui| {
                        if ui.button("Cancelar").clicked() {
                            decision = Some(Trust::Reject);
                        }
                        if ui.button("Desbloquear chave").clicked() {
                            decision = Some(Trust::Once);
                        }
                    });
                    decision
                }
                Prompt::Password { host, username, secret, .. } => {
                    ui.heading("Senha SSH");
                    ui.label(format!("{username}@{host}"));
                    password_field(ui, secret, "Não será gravada");
                    ui.horizontal(|ui| {
                        if ui.button("Cancelar").clicked() {
                            Some(Trust::Reject)
                        } else if ui.add_enabled(!secret.is_empty(), egui::Button::new("Conectar")).clicked() {
                            Some(Trust::Once)
                        } else {
                            None
                        }
                    }).inner
                }
            }
        });
        if let Some(decision) = modal
            .inner
            .or_else(|| modal.should_close().then_some(Trust::Reject))
        {
            match prompt {
                Prompt::Host { reply, .. } => {
                    let _ = reply.send(decision);
                }
                Prompt::Passphrase { reply, secret, .. }
                | Prompt::Password { reply, secret, .. } => {
                    let _ = reply.send((!matches!(decision, Trust::Reject)).then_some(secret));
                }
            }
            self.focus = self.active == Some(tab.id) || self.focus;
        } else {
            tab.prompt = Some(prompt);
        }
    }
}

fn multi_exec_amber(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(251, 191, 94)
    } else {
        egui::Color32::from_rgb(145, 81, 12)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn named_password_is_resolved_per_ssh_hop_and_is_not_cached() {
        use regulus_vault::NamedCredential;
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("master").unwrap();
        let mut destination = multi_exec_tabs(1).tabs.remove(0).session;
        let mut hop = destination.clone();
        hop.id = Uuid::new_v4();
        let destination_id = Uuid::new_v4();
        let hop_id = Uuid::new_v4();
        destination.named_credential_id = Some(destination_id);
        hop.named_credential_id = None;
        hop.inherit_credential = true;
        let save = |vault: &mut Vault, id, username: &str, password: &str| {
            vault
                .set_named_credential(
                    id,
                    NamedCredential {
                        name: username.into(),
                        username: username.into(),
                        domain: None,
                        secret: regulus_vault::CredentialSecret::Password(Zeroizing::new(
                            password.into(),
                        )),
                    },
                )
                .unwrap();
        };
        save(
            &mut vault,
            destination_id,
            "destination",
            "destination password",
        );
        save(&mut vault, hop_id, "hop", "hop password");
        let SessionTarget::Ssh(settings) = &mut destination.target else {
            unreachable!()
        };
        settings.jump_hosts = vec![hop.id];
        let entries = [Entry::Folder(regulus_core::Folder {
            id: Uuid::new_v4(),
            name: "Bastions".into(),
            entries: vec![Entry::Session(hop)],
            default_credential_id: Some(hop_id),
        })];
        let [hop] = resolve_jump_hosts(&entries, &destination)
            .unwrap()
            .try_into()
            .unwrap();
        let resolved_hop = endpoint(hop, &entries, Some(&vault)).unwrap();
        assert_eq!(
            resolved_hop.settings.connection.username.as_deref(),
            Some("hop")
        );
        assert_eq!(resolved_hop.password.unwrap().as_str(), "hop password");
        vault
            .set_named_credential(
                hop_id,
                NamedCredential {
                    name: "hop".into(),
                    username: "key-user".into(),
                    domain: None,
                    secret: regulus_vault::CredentialSecret::SshKey {
                        private_key: Zeroizing::new("synthetic key".into()),
                        passphrase: None,
                    },
                },
            )
            .unwrap();
        let resolved_hop = endpoint(hop, &entries, Some(&vault)).unwrap();
        assert_eq!(
            resolved_hop.settings.connection.username.as_deref(),
            Some("key-user")
        );
        assert!(resolved_hop.password.is_none());
        assert!(resolved_hop.shared_key.is_some());
        save(&mut vault, destination_id, "destination", "rotated");
        let resolved = endpoint(&destination, &[], Some(&vault)).unwrap();
        assert_eq!(
            resolved.settings.connection.username.as_deref(),
            Some("destination")
        );
        assert_eq!(resolved.password.unwrap().as_str(), "rotated");
        vault.lock();
        assert!(matches!(
            endpoint(&destination, &[], Some(&vault)),
            Err(StartError { unlock: true, .. })
        ));
    }

    use super::*;
    use regulus_core::{ConnectionSettings, SshSettings};

    #[test]
    fn multi_exec_routes_only_between_live_participants() {
        let [first, second, late, offline] = std::array::from_fn(|_| Uuid::new_v4());
        let mut mode = MultiExec::new([first, second, offline]);
        let live = [first, second, late];
        let route = |mode: &MultiExec, origin| mode.targets(origin, &live).collect::<Vec<_>>();
        assert_eq!(route(&mode, first), [first, second]);
        assert_eq!(route(&mode, second), [first, second]);
        assert_eq!(route(&mode, late), [late]);
        assert!(route(&mode, offline).is_empty());
        mode.set_receiving(second, false);
        assert_eq!(route(&mode, second), [second]);
        mode.set_receiving(late, true);
        assert_eq!(route(&mode, late), [first, late]);
    }

    fn multi_exec_tabs(count: usize) -> SshTabs {
        let tabs: Vec<_> = (0..count)
            .map(|index| {
                let id = Uuid::new_v4();
                Tab {
                    id,
                    session: Session {
                        id,
                        name: format!("Host {index}"),
                        credential_id: None,
                        named_credential_id: None,
                        inherit_credential: false,
                        prompt_for_password: false,
                        target: SessionTarget::Ssh(SshSettings {
                            connection: ConnectionSettings {
                                host: "localhost".into(),
                                port: 22,
                                username: None,
                            },
                            auth: SshAuth::Agent,
                            keepalive_seconds: 30,
                            startup_command: None,
                            jump_hosts: Vec::new(),
                            tunnels: Vec::new(),
                        }),
                    },
                    alias: None,
                    connection: None,
                    #[cfg(windows)]
                    wsl: None,
                    terminal: Terminal::default(),
                    files: FilePanel::default(),
                    monitor: None,
                    status: Status::Connecting,
                    prompt: None,
                    input_busy: None,
                    reconnect_error: None,
                    tunnel_status: Vec::new(),
                    file_route: None,
                    unread_output: None,
                }
            })
            .collect();
        let mut mode = MultiExec::new([]);
        mode.previous_sizes = tabs.iter().map(|tab| (tab.id, tab.terminal.size)).collect();
        SshTabs {
            tabs,
            multi_exec: Some(mode),
            ..Default::default()
        }
    }

    fn draw_multi_exec(ctx: &egui::Context, tabs: &mut SshTabs, width: f32) {
        draw_multi_exec_events(ctx, tabs, egui::vec2(width, 500.0), vec![]);
    }

    #[test]
    fn background_output_restarts_flash_but_unread_lasts_until_selection() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = multi_exec_tabs(1);
        let id = tabs.tabs[0].id;
        let SessionTarget::Ssh(ssh) = &mut tabs.tabs[0].session.target else {
            unreachable!()
        };
        ssh.connection.host = "127.0.0.1".into();
        ssh.connection.port = 0;
        ssh.connection.username = Some("tester".into());
        assert!(tabs.start_tab(&ctx, id, &[], None, dir.path()));
        let tab = &mut tabs.tabs[0];
        tab.status = Status::Connected { compressed: false };
        tab.record_output(true);
        assert!(matches!(tab.spec().status, ConnectionStatus::Connected));
        tab.record_output(false);
        assert!(tab.spec().flash);
        tab.unread_output = Some(Instant::now() - OUTPUT_FLASH);
        assert!(matches!(tab.spec().status, ConnectionStatus::Unread));
        assert!(!tab.spec().flash);
        tab.record_output(false);
        assert!(tab.spec().flash);
        tab.status = Status::Closed("Fim de sessão".into());
        assert!(matches!(tab.spec().status, ConnectionStatus::Disconnected));
        assert!(!tab.spec().flash);
        tab.status = Status::Connected { compressed: false };
        tabs.select(id);
        let spec = tabs.tab_specs().next().unwrap();
        assert!(matches!(spec.status, ConnectionStatus::Connected));
        assert!(!spec.flash);
    }

    fn draw_multi_exec_events(
        ctx: &egui::Context,
        tabs: &mut SshTabs,
        size: egui::Vec2,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let notice = tabs.multi_exec_limit_notice();
                    ui.horizontal(|ui| {
                        tabs.multi_exec_controls(ui, "Terminais recebendo", notice.as_deref())
                    });
                    ui.separator();
                    tabs.workspace(
                        ui,
                        false,
                        &mut Preferences {
                            terminal_custom_font: false,
                            ..Preferences::default()
                        },
                        false,
                    );
                });
            },
        )
    }

    #[test]
    fn remote_tunnel_label_does_not_claim_the_server_bound_to_loopback() {
        assert_eq!(
            remote_tunnel_label(40574, "target", 22),
            "-R · solicitado 127.0.0.1:40574 → target (22)"
        );
        assert_eq!(remote_tunnel_port_warning(40574, None), None);
        assert_eq!(remote_tunnel_port_warning(40574, Some(40574)), None);
        assert_eq!(
            remote_tunnel_port_warning(40574, Some(40575)).as_deref(),
            Some("O servidor informou a porta 40575, diferente da solicitada.")
        );
    }

    #[test]
    fn ssh_connections_and_reconnections_use_the_current_global_options() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut session = multi_exec_tabs(1).tabs.pop().unwrap().session;
        let SessionTarget::Ssh(ssh) = &mut session.target else {
            unreachable!()
        };
        ssh.connection.host = "127.0.0.1".into();
        ssh.connection.port = 0;
        ssh.connection.username = Some("tester".into());
        let entries = [Entry::Session(session.clone())];
        let mut tabs = SshTabs::default();
        tabs.open(&ctx, session.clone(), &entries, None, dir.path());
        let initial = tabs.active.unwrap();
        assert!(tabs.tabs[0].connection.is_some());
        assert!(tabs.tabs[0].monitor.is_none());

        tabs.set_options(SshOptions {
            compression: true,
            remote_monitor: true,
        });
        assert!(tabs.tabs[0].monitor.is_none());
        tabs.reconnect(&ctx, initial, &entries, None, dir.path());
        assert!(tabs.tabs[0].connection.is_some());
        assert!(tabs.tabs[0].monitor.is_some());
        tabs.open(&ctx, session, &entries, None, dir.path());
        assert!(tabs.tabs[1].connection.is_some());
        assert!(tabs.tabs[1].monitor.is_some());

        tabs.set_options(SshOptions::default());
        assert!(tabs.tabs[0].monitor.is_some());
        tabs.reconnect(&ctx, initial, &entries, None, dir.path());
        assert!(tabs.tabs[0].connection.is_some());
        assert!(tabs.tabs[0].monitor.is_none());
        assert!(tabs.tabs[1].monitor.is_some());
    }

    #[test]
    fn minimum_ssh_workspace_keeps_the_monitor_bar_and_terminal_visible() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut tabs = multi_exec_tabs(1);
        let tab = &mut tabs.tabs[0];
        tab.status = Status::Connected { compressed: false };
        tab.monitor = Some(Monitor::default());
        let mut preferences = Preferences::default();
        for (height, terminal_size) in [(136.0, 14), (160.0, 22)] {
            preferences.terminal_size = terminal_size;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(410.0, height),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        tab.show(ui, false, true, &mut preferences, false);
                    });
                },
            );
            for label in ["CPU", design::icons::ARROWS_IN_LINE_VERTICAL] {
                assert!(
                    output.shapes.iter().any(|shape| matches!(
                        &shape.shape,
                        egui::Shape::Text(text) if text.galley.text() == label
                            && shape.clip_rect.contains_rect(text.visual_bounding_rect())
                    )),
                    "workspace height {height}, terminal font {terminal_size}: missing {label}"
                );
            }
            assert!(tab.terminal.size.rows >= 1);
        }
    }

    #[test]
    fn short_ssh_workspace_preserves_as_many_as_four_rows_with_tunnels_and_monitoring() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut tabs = multi_exec_tabs(1);
        tabs.multi_exec = None;
        let tab = &mut tabs.tabs[0];
        tab.status = Status::Connected { compressed: false };
        let SessionTarget::Ssh(settings) = &mut tab.session.target else {
            unreachable!()
        };
        tab.monitor = Some(Monitor::default());
        settings.tunnels = (4000..4010)
            .map(|listen_port| regulus_core::SshTunnel {
                listen_port,
                kind: SshTunnelKind::Dynamic,
            })
            .collect();
        let mut preferences = Preferences {
            terminal_size: 22,
            ..Preferences::default()
        };
        let mut frame = |height, events| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(568.0, height),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        tab.show(ui, false, true, &mut preferences, false);
                    });
                },
            );
            let host = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().ends_with("localhost") => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            });
            (tab.terminal.size.rows, host)
        };
        let (_, host) = frame(330.0, vec![]);
        let pos = host.unwrap();
        frame(330.0, vec![egui::Event::PointerMoved(pos)]);
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(330.0, vec![click(true)]);
        frame(330.0, vec![click(false)]);
        for (height, min_rows) in [(266.0, 4), (238.0, 4), (192.0, 3)] {
            let (rows, host) = frame(height, vec![]);
            assert!(host.is_some(), "workspace height {height}: missing monitor");
            assert!(
                rows >= min_rows,
                "workspace height {height}: only {rows} terminal rows"
            );
        }
    }

    #[test]
    fn ssh_monitor_host_button_opens_details_when_tunnels_use_the_inline_space() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut tabs = multi_exec_tabs(1);
        let tab = &mut tabs.tabs[0];
        tab.status = Status::Connected { compressed: false };
        let SessionTarget::Ssh(settings) = &mut tab.session.target else {
            unreachable!()
        };
        tab.monitor = Some(Monitor::default());
        settings.tunnels = (4000..4010)
            .map(|listen_port| regulus_core::SshTunnel {
                listen_port,
                kind: SshTunnelKind::Dynamic,
            })
            .collect();
        let mut preferences = Preferences {
            terminal_size: 22,
            ..Preferences::default()
        };
        let mut frame = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(568.0, 266.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        tab.show(ui, false, true, &mut preferences, false);
                    });
                },
            )
        };
        let locate = |output: egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().ends_with(label) => {
                    let pos = text.pos + text.galley.size() * 0.5;
                    shape.clip_rect.contains(pos).then_some(pos)
                }
                _ => None,
            })
        };
        let pos = locate(frame(vec![]), "localhost").expect("monitor host button");
        assert!(
            locate(
                frame(vec![egui::Event::PointerMoved(pos)]),
                "Túneis SSH · 10"
            )
            .is_some()
        );
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![click(true)]);
        frame(vec![click(false)]);
        assert!(
            locate(frame(vec![]), "CPU · —").is_some(),
            "missing CPU chart"
        );
    }

    #[test]
    fn very_short_ssh_workspace_keeps_tunnel_errors_accessible() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let scroll_style = egui::style::ScrollStyle::solid();
        ctx.all_styles_mut(|style| style.spacing.scroll = scroll_style);
        let mut tabs = multi_exec_tabs(1);
        let tab = &mut tabs.tabs[0];
        tab.status = Status::Connected { compressed: false };
        let SessionTarget::Ssh(settings) = &mut tab.session.target else {
            unreachable!()
        };
        tab.monitor = Some(Monitor::default());
        settings.tunnels = (4000..4020)
            .map(|listen_port| regulus_core::SshTunnel {
                listen_port,
                kind: SshTunnelKind::Dynamic,
            })
            .collect();
        tab.tunnel_status = vec![Some(Err("Porta ocupada.".into()))];
        let mut preferences = Preferences::default();
        let mut frame = |height, events| {
            let mut compact_height = 0.0;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(568.0, height),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let spacing = ui.spacing().item_spacing.y;
                        compact_height = height - ui.available_height()
                            + tab.terminal.height_for_rows(ui, preferences, 4)
                            + tab.monitor.as_ref().unwrap().summary_height(ui)
                            + ui.spacing().interact_size.y
                            + 1.5 * spacing;
                        tab.show(ui, false, true, &mut preferences, false);
                    });
                },
            );
            let locate = |label: &str| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                        shape.clip_rect.contains_rect(rect).then(|| rect.center())
                    }
                    _ => None,
                })
            };
            let scroll_track_end = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.rect.width() < 16.0 && rect.rect.height() > 50.0 =>
                {
                    Some(rect.rect.center_bottom() - egui::vec2(0.0, 4.0))
                }
                _ => None,
            });
            assert!(tab.terminal.size.rows >= 4);
            (
                compact_height,
                locate("Túneis SSH · 1 com erro"),
                locate("Porta ocupada.").is_some(),
                scroll_track_end,
                locate("-D · SOCKS5 127.0.0.1:4019").is_some(),
            )
        };
        let (height, _, error_visible, _, _) = frame(360.0, vec![]);
        assert!(
            error_visible,
            "the expanded tunnel list should show its error at normal height"
        );
        let (_, button, _, _, _) = frame(height, vec![]);
        let pos = button.expect("the tunnel controls should still fit");
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(height, vec![egui::Event::PointerMoved(pos)]);
        frame(height, vec![click(pos, true)]);
        frame(height, vec![click(pos, false)]);
        let (_, _, error_visible, track, _) = frame(height, vec![]);
        assert!(
            error_visible,
            "the tunnel error must be readable at compact height"
        );
        let track = track.expect("the popup should show a scrollbar track");
        frame(height, vec![egui::Event::PointerMoved(track)]);
        frame(height, vec![click(track, true)]);
        frame(height, vec![click(track, false)]);
        assert!(
            frame(height, vec![]).4,
            "a scrollbar click should reveal the last tunnel without closing the popup"
        );
    }

    #[test]
    fn leaving_multi_exec_restores_every_terminal_grid_without_resetting_the_tabs() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut tabs = multi_exec_tabs(3);
        tabs.multi_exec = None;
        let ids: Vec<_> = tabs.tab_ids().collect();
        let sizes: Vec<_> = tabs
            .tabs
            .iter_mut()
            .enumerate()
            .map(|(index, tab)| {
                tab.status = Status::Connected { compressed: false };
                let size = regulus_ssh::Size {
                    cols: 120 + index as u32,
                    rows: 35,
                    width: 840 + index as u32 * 7,
                    height: 560,
                };
                tab.terminal.restore_size(size);
                size
            })
            .collect();
        tabs.select(ids[0]);
        tabs.start_multi_exec();
        draw_multi_exec(&ctx, &mut tabs, 800.0);
        assert!(
            tabs.tabs
                .iter()
                .zip(&sizes)
                .all(|(tab, size)| tab.terminal.size != *size)
        );
        tabs.stop_multi_exec();
        assert_eq!(tabs.tab_ids().collect::<Vec<_>>(), ids);
        assert!(
            tabs.tabs
                .iter()
                .zip(&sizes)
                .all(|(tab, size)| matches!(tab.status, Status::Connected { .. })
                    && tab.terminal.size == *size)
        );
    }

    #[test]
    fn multi_exec_reserves_terminal_height_in_each_tile() {
        let ctx = egui::Context::default();
        crate::design::install(&ctx);
        let mut tabs = multi_exec_tabs(3);
        for tab in &mut tabs.tabs {
            tab.status = Status::Connected { compressed: false };
        }
        tabs.select(tabs.tabs[0].id);
        for width in [800.0, 550.0] {
            draw_multi_exec(&ctx, &mut tabs, width);
            for (index, tab) in tabs.tabs.iter().enumerate() {
                let rows = tab.terminal.size.rows;
                assert!(
                    rows > 1,
                    "tile {index} at width {width}: just {rows} terminal row"
                );
            }
        }
    }

    #[test]
    fn multi_exec_fits_two_columns_and_keeps_focus_and_recipients_on_resize() {
        for count in [6_usize, 8, 15] {
            let ctx = egui::Context::default();
            design::install(&ctx);
            let dir = tempfile::tempdir().unwrap();
            let mut tabs = multi_exec_tabs(count);
            for index in [0, count - 1] {
                attach_failed_transport(&ctx, &mut tabs, index, dir.path());
            }
            for tab in &mut tabs.tabs {
                tab.terminal
                    .advance(b"Q", Preferences::default().terminal_colors);
            }
            tabs.start_multi_exec();
            let recipients = tabs.multi_exec.as_ref().unwrap().receiving.clone();
            assert_eq!(recipients.len(), 2);
            let mut ids = Vec::new();
            let mut sizes = Vec::new();
            for viewport in [egui::vec2(960.0, 600.0), egui::vec2(480.0, 320.0)] {
                draw_multi_exec_events(&ctx, &mut tabs, viewport, vec![]);
                let frame = draw_multi_exec_events(&ctx, &mut tabs, viewport, vec![]);
                let current_ids: Vec<_> = tabs
                    .tabs
                    .iter()
                    .map(|tab| tab.terminal.focus_id.unwrap())
                    .collect();
                let rects: Vec<_> = current_ids
                    .iter()
                    .map(|id| ctx.read_response(*id).unwrap().rect)
                    .collect();
                let current_sizes: Vec<_> = tabs.tabs.iter().map(|tab| tab.terminal.size).collect();
                assert_eq!(rects.len(), count);
                assert_eq!(rects.chunks(2).len(), count.div_ceil(2));
                for (i, rect) in rects.iter().enumerate() {
                    assert!(
                        egui::Rect::from_min_size(egui::Pos2::ZERO, viewport).contains_rect(*rect),
                        "{count}: {rect:?}"
                    );
                    assert_eq!(rect.left(), rects[i % 2].left());
                    assert!((rect.width() - rects[0].width()).abs() <= 1.0);
                    assert!(current_sizes[i].rows >= 1 && current_sizes[i].cols >= 2);
                    if i % 2 == 1 {
                        assert!(rects[i - 1].right() < rect.left());
                    }
                    if i >= 2 {
                        assert!(rects[i - 2].bottom() < rect.top());
                    }
                }
                let borders: Vec<_> = frame
                    .shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect)
                            if rect.stroke.width == 1.0
                                && matches!(rect.corner_radius.nw, 4 | 6)
                                && rect.rect.width() > 100.0 =>
                        {
                            assert!(
                                shape.clip_rect.expand(1.0).contains_rect(rect.rect),
                                "{:?} clipped by {:?}",
                                rect.rect,
                                shape.clip_rect
                            );
                            Some(rect.rect)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(borders.len(), count);
                let terminal_glyphs: Vec<_> = frame
                    .shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == "Q" => {
                            assert!(
                                shape.clip_rect.expand(0.5).contains_rect(
                                    egui::Rect::from_min_size(text.pos, text.galley.size())
                                ),
                                "{count} at {viewport:?}: glyph at {:?} clipped by {:?}",
                                text.pos,
                                shape.clip_rect
                            );
                            Some(text.pos)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(terminal_glyphs.len(), count);
                for (i, border) in borders.iter().enumerate() {
                    assert!(border.expand(1.0).contains_rect(rects[i]));
                    assert!((border.height() - borders[0].height()).abs() <= 1.0);
                    if i % 2 == 1 {
                        assert!((borders[i - 1].top() - border.top()).abs() <= 1.0);
                    }
                }
                if !ids.is_empty() {
                    assert_eq!(ids, current_ids);
                    assert!(
                        sizes
                            .iter()
                            .zip(&current_sizes)
                            .all(|(old, new)| old != new)
                    );
                    assert_eq!(ctx.memory(|memory| memory.focused()), ids.last().copied());
                }
                ids = current_ids;
                sizes = current_sizes;
                tabs.select(tabs.tabs.last().unwrap().id);
                draw_multi_exec_events(&ctx, &mut tabs, viewport, vec![]);
                assert_eq!(ctx.memory(|memory| memory.focused()), ids.last().copied());
                let after_focus: Vec<_> = ids
                    .iter()
                    .map(|id| ctx.read_response(*id).unwrap().rect)
                    .collect();
                assert_eq!(rects, after_focus);
                assert_eq!(tabs.multi_exec.as_ref().unwrap().receiving, recipients);
            }
        }
    }

    fn attach_failed_transport(ctx: &egui::Context, tabs: &mut SshTabs, index: usize, dir: &Path) {
        let id = tabs.tabs[index].id;
        let SessionTarget::Ssh(settings) = &mut tabs.tabs[index].session.target else {
            unreachable!()
        };
        settings.connection.host = "127.0.0.1".into();
        settings.connection.port = 0;
        settings.connection.username = Some("tester".into());
        assert!(tabs.start_tab(ctx, id, &[], None, dir));
        // Keep the failed transport attached: attempting to send will set input_busy.
        let events = &mut tabs.tabs[index].connection.as_mut().unwrap().events;
        assert!(matches!(events.blocking_recv(), Some(Event::Closed(_))));
        tabs.tabs[index].status = Status::Connected { compressed: false };
    }

    #[test]
    fn multi_exec_limits_panels_and_recipients_in_tab_order_and_warns_about_exclusions() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = multi_exec_tabs(24);
        tabs.multi_exec = None;
        for index in 1..24 {
            attach_failed_transport(&ctx, &mut tabs, index, dir.path());
        }
        let ids: Vec<_> = tabs.tab_ids().collect();
        let expected = &ids[1..16];
        tabs.select(ids[23]);
        assert!(tabs.start_multi_exec());
        assert_eq!(tabs.active(), Some(expected[0]));
        let frame = draw_multi_exec_events(&ctx, &mut tabs, egui::vec2(480.0, 320.0), vec![]);
        let mode = tabs.multi_exec.as_ref().unwrap();
        assert_eq!(tabs.multi_exec_recipients(), 15);
        assert_eq!(
            mode.targets(expected[0], &ids[1..]).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            tabs.tabs
                .iter()
                .filter(|tab| tab.terminal.focus_id.is_some())
                .map(|tab| tab.id)
                .collect::<Vec<_>>(),
            expected,
        );
        assert!(frame.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text().contains("15/24 sessões · 9 fora do MultiExec")
        )));
        tabs.select(ids[23]);
        assert!(!tabs.in_multi_exec());
        assert_eq!(tabs.active(), Some(ids[23]));
        assert_eq!(tabs.tab_ids().count(), 24);
    }

    #[test]
    fn closing_active_multi_exec_tab_selects_and_marks_the_remaining_member_read() {
        let mut tabs = multi_exec_tabs(3);
        let ids = tabs.tab_ids().collect::<Vec<_>>();
        tabs.multi_exec.as_mut().unwrap().previous_sizes.remove(1);
        tabs.select(ids[0]);
        tabs.tabs[2].unread_output = Some(Instant::now());
        tabs.tab_action(
            &egui::Context::default(),
            ids[0],
            Some(TabAction::Close),
            &[],
            None,
            None,
        );
        assert!(tabs.in_multi_exec());
        assert_eq!(tabs.active(), Some(ids[2]));
        assert!(tabs.tabs[1].unread_output.is_none());
    }

    #[test]
    fn multi_exec_does_not_warn_when_all_tabs_fit() {
        let mut tabs = multi_exec_tabs(15);
        assert!(tabs.start_multi_exec());
        assert!(tabs.multi_exec_limit_notice().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn multi_exec_counts_connected_wsl_and_ssh_together_toward_the_limit() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = multi_exec_tabs(24);
        tabs.multi_exec = None;
        let tab = &mut tabs.tabs[1];
        tab.session.target = SessionTarget::Wsl(regulus_core::WslSettings {
            distro: "Test".into(),
            username: None,
            directory: None,
        });
        tab.wsl = Some(crate::wsl::Connection::for_test(tab.terminal.size));
        tab.status = Status::Connected { compressed: false };
        let ids: Vec<_> = tabs.tab_ids().collect();
        assert!(tabs.has_multi_exec_toggle());
        assert!(tabs.start_multi_exec());
        assert_eq!(tabs.multi_exec_recipients(), 1);
        assert!(tabs.multi_exec.as_ref().unwrap().includes(ids[1]));
        tabs.stop_multi_exec();

        for index in 2..24 {
            attach_failed_transport(&ctx, &mut tabs, index, dir.path());
        }
        assert!(tabs.start_multi_exec());
        let mode = tabs.multi_exec.as_ref().unwrap();
        assert_eq!(tabs.multi_exec_recipients(), 15);
        assert_eq!(
            mode.previous_sizes
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            ids[1..16]
        );
        assert_eq!(
            mode.targets(ids[1], &ids[1..]).collect::<Vec<_>>(),
            ids[1..16]
        );
    }

    #[test]
    fn terminal_scroll_keeps_multi_exec_grid_fixed_and_terminal_input_focused() {
        let ctx = egui::Context::default();
        let mut tabs = multi_exec_tabs(6);
        let index = 3;
        let id = tabs.tabs[index].id;
        let dir = tempfile::tempdir().unwrap();
        attach_failed_transport(&ctx, &mut tabs, index, dir.path());
        tabs.select(id);
        draw_multi_exec(&ctx, &mut tabs, 800.0);
        let focus = tabs.tabs[index].terminal.focus_id;
        assert_eq!(ctx.memory(|memory| memory.focused()), focus);
        assert!(!tabs.focus);

        for _ in 0..3 {
            draw_multi_exec(&ctx, &mut tabs, 550.0);
        }
        assert_eq!(ctx.memory(|memory| memory.focused()), focus);
        let rect = ctx.read_response(focus.unwrap()).unwrap().rect;
        let pointer = egui::Event::PointerMoved(rect.center());
        let viewport = egui::vec2(550.0, 500.0);
        draw_multi_exec_events(&ctx, &mut tabs, viewport, vec![pointer.clone()]);
        draw_multi_exec_events(
            &ctx,
            &mut tabs,
            viewport,
            vec![
                pointer,
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 6000.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        for _ in 0..3 {
            draw_multi_exec(&ctx, &mut tabs, 550.0);
        }
        assert_eq!(ctx.read_response(focus.unwrap()).unwrap().rect, rect);
        assert_eq!(ctx.memory(|memory| memory.focused()), focus);
        for event in [
            egui::Event::Text("a".into()),
            egui::Event::Paste("pasted".into()),
        ] {
            tabs.tabs[index].input_busy = None;
            draw_multi_exec_events(&ctx, &mut tabs, viewport, vec![event]);
            assert!(tabs.tabs[index].input_busy.is_some());
            assert_eq!(ctx.read_response(focus.unwrap()).unwrap().rect, rect);
        }
    }

    #[test]
    fn reconnect_with_a_locked_vault_keeps_the_current_ssh_session_connected() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = SshTabs::default();
        let mut session = Session {
            id: Uuid::new_v4(),
            name: "SSH".into(),
            credential_id: Some(Uuid::new_v4()),
            named_credential_id: None,
            inherit_credential: false,
            prompt_for_password: false,
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "127.0.0.1".into(),
                    port: 0,
                    username: Some("tester".into()),
                },
                auth: SshAuth::Agent,
                keepalive_seconds: 30,
                startup_command: None,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            }),
        };
        tabs.open(&ctx, session.clone(), &[], None, dir.path());
        tabs.tabs[0].status = Status::Connected { compressed: false };
        let SessionTarget::Ssh(settings) = &mut session.target else {
            unreachable!()
        };
        settings.auth = SshAuth::Password;
        tabs.tabs[0].session = session;
        let vault = Vault::new(dir.path().join("vault.bin"));
        assert!(!vault.is_unlocked());
        tabs.start_tab(&ctx, tabs.active().unwrap(), &[], Some(&vault), dir.path());
        assert!(tabs.tabs[0].connection.is_some());
        assert!(matches!(tabs.tabs[0].status, Status::Connected { .. }));
        assert!(
            tabs.tabs[0]
                .reconnect_error
                .as_deref()
                .unwrap()
                .contains("Desbloqueie o cofre")
        );
    }

    #[test]
    fn disconnected_shell_keeps_its_terminal_with_a_reconnect_banner() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut tabs = multi_exec_tabs(1);
        let tab = &mut tabs.tabs[0];
        let mut preferences = Preferences::default();
        tab.terminal
            .advance(b"Final output", preferences.terminal_colors);
        tab.status = Status::Closed("O shell remoto encerrou (código 0).".into());

        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert!(!tab.show(ui, true, true, &mut preferences, false));
            });
        });
        assert!(tab.terminal.has_focus);
        for label in ["Reconectar", "O shell remoto encerrou (código 0)."] {
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.text() == label
            )));
        }
        let terminal_text: String = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().chars().count() == 1 => {
                    Some(text.galley.text())
                }
                _ => None,
            })
            .collect();
        assert!(terminal_text.contains("Finaloutput"), "{terminal_text:?}");
    }

    #[test]
    fn locked_password_connection_can_be_retried_from_the_terminal() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("test master password").unwrap();
        let mut tabs = multi_exec_tabs(1);
        let mut session = tabs.tabs[0].session.clone();
        let credential = Uuid::new_v4();
        vault
            .set_password(credential, Zeroizing::new("test SSH password".into()))
            .unwrap();
        vault.lock();
        session.credential_id = Some(credential);
        let SessionTarget::Ssh(settings) = &mut session.target else {
            unreachable!()
        };
        settings.auth = SshAuth::Password;
        settings.connection.port = 0;
        settings.connection.username = Some("tester".into());
        let entries = [Entry::Session(session.clone())];

        tabs = SshTabs::default();
        tabs.open(&ctx, session, &entries, Some(&vault), dir.path());
        let id = tabs.active().unwrap();
        assert_eq!(tabs.take_unlock_request(), Some(id));
        assert_eq!(tabs.take_unlock_request(), None);
        assert!(tabs.tabs[0].connection.is_none());

        let mut retry = None;
        let mut draw = |events| {
            ctx.run(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        retry = tabs
                            .workspace(ui, false, &mut Preferences::default(), false)
                            .1;
                    });
                },
            )
        };
        let output = draw(vec![]);
        let label = |expected: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == expected => {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap()
        };
        let message = label("Desbloqueie o cofre para usar a senha da sessão.");
        assert!(
            (message.x - 400.0).abs() < 4.0 && (message.y - 300.0).abs() < 45.0,
            "{message:?}"
        );
        let pos = label("Reconectar");
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(pos), button(true)]);
        draw(vec![button(false)]);
        assert_eq!(retry, Some(id));
        tabs.reconnect(&ctx, id, &entries, Some(&vault), dir.path());
        assert_eq!(tabs.take_unlock_request(), Some(id));
        vault.unlock("test master password").unwrap();
        tabs.reconnect(&ctx, id, &entries, Some(&vault), dir.path());
        assert_eq!(tabs.active(), Some(id));
        assert!(tabs.tabs[0].connection.is_some());
        assert_eq!(tabs.take_unlock_request(), None);
    }

    #[test]
    fn reconnect_discards_the_old_servers_pending_sftp_confirmation() {
        let ui = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let client = SshClient::new().unwrap();
        let mut saved = Session {
            id: Uuid::new_v4(),
            name: "SSH".into(),
            credential_id: None,
            named_credential_id: None,
            inherit_credential: false,
            prompt_for_password: false,
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "127.0.0.1".into(),
                    port: 0,
                    username: Some("tester".into()),
                },
                auth: SshAuth::Agent,
                keepalive_seconds: 30,
                startup_command: None,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            }),
        };
        let mut tab = Tab {
            alias: None,
            id: Uuid::new_v4(),
            session: saved.clone(),
            connection: None,
            #[cfg(windows)]
            wsl: None,
            terminal: Terminal::default(),
            files: FilePanel::default(),
            monitor: None,
            status: Status::Connecting,
            prompt: None,
            input_busy: None,
            reconnect_error: None,
            tunnel_status: Vec::new(),
            file_route: None,
            unread_output: None,
        };
        tab.start(&ui, &client, &[], None, dir.path(), StartOptions::default())
            .unwrap();
        tab.status = Status::Connected { compressed: false };
        tab.files = FilePanel::with_pending_overwrite();
        assert!(tab.files.has_dialog());
        if let SessionTarget::Ssh(settings) = &mut saved.target {
            settings.connection.host = "127.0.0.2".into();
        }
        tab.refresh_session(&[Entry::Session(saved)]).unwrap();
        tab.start(&ui, &client, &[], None, dir.path(), StartOptions::default())
            .unwrap();
        assert!(!tab.files.has_dialog());
        assert!(tab.files.open);
    }

    #[test]
    fn reconnect_discards_sftp_confirmation_when_inherited_account_changes() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("master").unwrap();
        let client = SshClient::new().unwrap();
        let mut tabs = multi_exec_tabs(1);
        let tab = &mut tabs.tabs[0];
        tab.session.inherit_credential = true;
        let id = Uuid::new_v4();
        let credential = |username: &str| regulus_vault::NamedCredential {
            name: "shared".into(),
            username: username.into(),
            domain: None,
            secret: regulus_vault::CredentialSecret::Password(Zeroizing::new("test".into())),
        };
        let entries = [Entry::Folder(regulus_core::Folder {
            id: Uuid::new_v4(),
            name: "Hosts".into(),
            entries: vec![Entry::Session(tab.session.clone())],
            default_credential_id: Some(id),
        })];
        vault
            .set_named_credential(id, credential("old-user"))
            .unwrap();
        tab.start(
            &ctx,
            &client,
            &entries,
            Some(&vault),
            dir.path(),
            StartOptions::default(),
        )
        .unwrap();
        tab.files = FilePanel::with_pending_overwrite();
        tab.start(
            &ctx,
            &client,
            &entries,
            Some(&vault),
            dir.path(),
            StartOptions::default(),
        )
        .unwrap();
        assert!(
            tab.files.has_dialog(),
            "same effective account must keep the queue"
        );
        vault
            .set_named_credential(id, credential("new-user"))
            .unwrap();
        tab.start(
            &ctx,
            &client,
            &entries,
            Some(&vault),
            dir.path(),
            StartOptions::default(),
        )
        .unwrap();
        assert!(
            !tab.files.has_dialog(),
            "changed effective account must invalidate the queue"
        );
    }

    #[test]
    fn zoom_after_clicking_the_sftp_toggle_stays_in_the_active_terminal() {
        let ctx = egui::Context::default();
        let id = Uuid::new_v4();
        let mut tabs = SshTabs {
            tabs: vec![Tab {
                id,
                session: Session {
                    id,
                    name: "SSH".into(),
                    credential_id: None,
                    named_credential_id: None,
                    inherit_credential: false,
                    prompt_for_password: false,
                    target: SessionTarget::Ssh(SshSettings {
                        connection: ConnectionSettings {
                            host: "example.test".into(),
                            port: 22,
                            username: None,
                        },
                        auth: SshAuth::Password,
                        keepalive_seconds: 30,
                        startup_command: None,
                        jump_hosts: Vec::new(),
                        tunnels: Vec::new(),
                    }),
                },
                alias: None,
                connection: None,
                #[cfg(windows)]
                wsl: None,
                terminal: Terminal::default(),
                files: FilePanel::default(),
                monitor: None,
                status: Status::Connected { compressed: false },
                prompt: None,
                input_busy: None,
                reconnect_error: None,
                tunnel_status: Vec::new(),
                file_route: None,
                unread_output: None,
            }],
            active: Some(id),
            focus: true,
            ..Default::default()
        };
        let mut address = String::new();
        let mut draw = |events, edit_address| {
            let output = ctx.run(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        tabs.sftp_toggle(ui);
                        let response = ui.text_edit_singleline(&mut address);
                        if edit_address {
                            response.request_focus();
                        }
                        tabs.workspace(
                            ui,
                            false,
                            &mut Preferences {
                                terminal_custom_font: false,
                                ..Preferences::default()
                            },
                            false,
                        );
                    });
                },
            );
            let tab = &tabs.tabs[0];
            (
                tab.terminal.size.cols,
                tab.terminal.has_focus,
                tab.files.open,
                output,
            )
        };
        let (cols, focused, opened, output) = draw(vec![], false);
        assert!(focused);
        assert!(opened);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().ends_with("  SFTP") => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            })
            .expect("SFTP button shown");
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(vec![egui::Event::PointerMoved(pos)], false);
        draw(vec![click(true)], false);
        let (_, focused, opened, _) = draw(vec![click(false)], false);
        assert!(!opened);
        assert!(!focused);
        let zoom_key = |key| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
        };
        let (zoomed, focused, _, _) = draw(vec![zoom_key(egui::Key::Equals)], false);
        draw(vec![], false);
        assert_eq!(ctx.zoom_factor(), 1.0, "zoom leaked to the app");
        assert!(zoomed < cols);
        assert!(!focused);
        draw(vec![], true);
        let (editing, _, _, _) = draw(
            vec![zoom_key(egui::Key::Num0), egui::Event::Text("/tmp".into())],
            true,
        );
        assert_eq!(editing, zoomed);
        assert_eq!(address, "/tmp");
    }

    #[test]
    fn reconnect_keeps_two_cycles_of_history_in_only_the_original_tab() {
        use crate::preferences::TerminalColors;
        use crate::terminal::ExportScope;

        let ctx = egui::Context::default();
        let mut tabs = multi_exec_tabs(2);
        let dir = tempfile::tempdir().unwrap();
        let scheme = TerminalColors::Dark;
        let id = tabs.tabs[0].id;
        let mut current = tabs.tabs[0].session.clone();
        let SessionTarget::Ssh(settings) = &mut current.target else {
            unreachable!();
        };
        settings.connection.host = "127.0.0.1".into();
        settings.connection.port = 0;
        settings.connection.username = Some("tester".into());
        tabs.tabs[0].session = current.clone();
        let entries = [Entry::Session(current.clone())];
        assert!(tabs.start_tab(&ctx, id, &entries, None, dir.path()));
        tabs.tabs[0]
            .terminal
            .advance(b"$ uptime\r\nup 8 days\r\n", scheme);
        tabs.tabs[1].terminal.advance(b"independent tab", scheme);
        for prompt in [b"second prompt\r\n".as_slice(), b"third prompt\r\n"] {
            tabs.tabs[0].status = Status::Closed("Offline".into());
            tabs.tabs[0].connection = None;
            tabs.reconnect(&ctx, id, &entries, None, dir.path());
            assert!(matches!(tabs.tabs[0].status, Status::Connecting));
            tabs.tabs[0].terminal.advance(prompt, scheme);
        }
        assert_eq!(
            tabs.tabs[0]
                .terminal
                .export_text(ExportScope::History)
                .as_deref(),
            Some("$ uptime\nup 8 days\nsecond prompt\nthird prompt")
        );
        assert_eq!(
            tabs.tabs[1]
                .terminal
                .export_text(ExportScope::History)
                .as_deref(),
            Some("independent tab")
        );

        let SessionTarget::Ssh(settings) = &mut current.target else {
            unreachable!();
        };
        settings.connection.port = 1;
        tabs.reconnect(&ctx, id, &[Entry::Session(current)], None, dir.path());
        assert!(matches!(tabs.tabs[0].status, Status::Connecting));
        assert!(!tabs.tabs[0].terminal.has_output());
        assert_eq!(
            tabs.tabs[0]
                .terminal
                .export_text(ExportScope::History)
                .as_deref(),
            Some("")
        );
    }

    #[test]
    fn reconnect_keeps_history_after_the_key_file_moves() {
        use crate::preferences::TerminalColors;
        use crate::terminal::ExportScope;

        let ctx = egui::Context::default();
        let mut tabs = multi_exec_tabs(1);
        let dir = tempfile::tempdir().unwrap();
        let id = tabs.tabs[0].id;
        let SessionTarget::Ssh(settings) = &mut tabs.tabs[0].session.target else {
            unreachable!();
        };
        settings.connection.host = "127.0.0.1".into();
        settings.connection.port = 0;
        settings.connection.username = Some("tester".into());
        settings.auth = SshAuth::Key {
            key_path: dir.path().join("old-key"),
        };
        assert!(tabs.start_tab(&ctx, id, &[], None, dir.path()));
        tabs.tabs[0]
            .terminal
            .advance(b"previous output", TerminalColors::Dark);

        let mut current = tabs.tabs[0].session.clone();
        let SessionTarget::Ssh(settings) = &mut current.target else {
            unreachable!();
        };
        settings.auth = SshAuth::Key {
            key_path: dir.path().join("moved-key"),
        };
        tabs.reconnect(&ctx, id, &[Entry::Session(current)], None, dir.path());

        assert!(matches!(tabs.tabs[0].status, Status::Connecting));
        assert_eq!(
            tabs.tabs[0]
                .terminal
                .export_text(ExportScope::History)
                .as_deref(),
            Some("previous output")
        );
    }

    #[test]
    fn reconnect_refreshes_credential_and_does_not_use_a_deleted_session() {
        let mut saved = Session {
            id: Uuid::new_v4(),
            name: "SSH".into(),
            credential_id: Some(Uuid::new_v4()),
            named_credential_id: None,
            inherit_credential: false,
            prompt_for_password: false,
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "example.test".into(),
                    port: 22,
                    username: Some("tester".into()),
                },
                auth: SshAuth::Password,
                keepalive_seconds: 30,
                startup_command: None,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            }),
        };
        let mut tab = Tab {
            alias: None,
            id: Uuid::new_v4(),
            session: saved.clone(),
            connection: None,
            #[cfg(windows)]
            wsl: None,
            terminal: Terminal::default(),
            files: FilePanel::default(),
            monitor: None,
            status: Status::Closed("Offline".into()),
            prompt: None,
            input_busy: None,
            reconnect_error: None,
            tunnel_status: Vec::new(),
            file_route: None,
            unread_output: None,
        };
        saved.credential_id = Some(Uuid::new_v4());
        tab.refresh_session(&[Entry::Session(saved.clone())])
            .unwrap();
        assert_eq!(tab.session.credential_id, saved.credential_id);
        assert!(tab.refresh_session(&[]).is_err());
    }
}
