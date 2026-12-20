use std::{
    env,
    path::Path,
    time::{Duration, Instant},
};

use eframe::egui;
use regulus_core::{
    Entry, Session, SessionTarget, SshAuth, SshTunnelKind, Uuid, resolve_jump_hosts,
};
use regulus_ssh::{Connection, Endpoint, Event, KnownHosts, SshClient, Trust};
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
    terminal::Terminal,
};

#[derive(Default)]
pub struct SshTabs {
    tabs: Vec<Tab>,
    active: Option<Uuid>,
    focus: bool,
    client: Option<SshClient>,
    rename: Option<(Uuid, String)>,
}

struct Tab {
    id: Uuid,
    session: Session,
    alias: Option<String>,
    connection: Option<Connection>,
    terminal: Terminal,
    files: FilePanel,
    monitor: Monitor,
    status: Status,
    prompt: Option<Prompt>,
    input_busy: Option<Instant>,
    reconnect_error: Option<String>,
    tunnel_status: Vec<Option<Result<(), String>>>,
}

enum Status {
    Connecting,
    Connected,
    Closed(String),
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
}

impl Tab {
    fn refresh_session(&mut self, entries: &[Entry]) -> Result<(), String> {
        match sessions::locate(entries, self.session.id, None) {
            Some((_, Entry::Session(session)))
                if matches!(session.target, SessionTarget::Ssh(_)) =>
            {
                self.session = session.clone();
                Ok(())
            }
            _ => Err("A sessão SSH não está mais disponível.".into()),
        }
    }

    fn ready(&mut self, ctx: &egui::Context, preferences: Preferences) {
        if matches!(self.status, Status::Connected) {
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
                Ok(Event::Connected) => {
                    self.status = Status::Connected;
                    ctx.request_repaint();
                }
                Ok(Event::Monitor(sample)) => self.monitor.record(sample),
                Ok(Event::Tunnel { index, error }) => {
                    if let Some(status) = self.tunnel_status.get_mut(index) {
                        *status = Some(error.map_or(Ok(()), Err));
                    }
                }
                Ok(Event::Output(data)) => {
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
                Ok(Event::Closed(result)) => {
                    self.status = Status::Closed(match result {
                        Ok(Some(code)) => format!("O shell remoto encerrou (código {code})."),
                        Ok(None) => "A conexão foi encerrada.".into(),
                        Err(error) => error.to_string(),
                    });
                    self.connection = None;
                    self.files.disconnected();
                    self.monitor.record(None);
                    self.prompt = None;
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.status = Status::Closed("A conexão foi encerrada.".into());
                    self.connection = None;
                    self.files.disconnected();
                    self.monitor.record(None);
                    self.prompt = None;
                    return;
                }
            }
        }
        ctx.request_repaint();
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        client: &SshClient,
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: &Path,
    ) -> Result<(), String> {
        let jumps = resolve_jump_hosts(entries, &self.session)
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|hop| {
                endpoint(hop, vault).map_err(|error| format!("Salto SSH «{}»: {error}", hop.name))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let destination = endpoint(&self.session, vault)?;
        let tunnel_count = destination.settings.tunnels.len();
        let known_hosts = KnownHosts {
            openssh: env::home_dir().map(|path| path.join(".ssh").join("known_hosts")),
            regulus: dir.join("known_hosts"),
        };
        let ctx = ctx.clone();
        let size = self.terminal.size;
        self.terminal.reset_for_connection();
        self.files.disconnected();
        self.monitor = Monitor::connecting();
        self.prompt = None;
        self.connection =
            Some(
                client.connect_via(destination, jumps, known_hosts, size, move || {
                    ctx.request_repaint();
                }),
            );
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
        preferences: Preferences,
    ) {
        let online = matches!(self.status, Status::Connected);
        self.show_tunnels(ui);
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
        if let SessionTarget::Ssh(settings) = &self.session.target
            && settings.remote_monitor
        {
            let min_terminal_height = self.terminal.height_for_rows(ui, preferences, 4);
            self.monitor.show(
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
        self.files
            .show(ui, client, allow_input, preferences.confirm_overwrite);
        let keyboard = allow_input && !self.files.has_dialog();
        let output = self.terminal.show(
            ui,
            focus && keyboard,
            online,
            keyboard,
            self.files.path_has_focus(ui.ctx()),
            preferences,
        );
        if let Some(connection) = &self.connection {
            connection.resize(self.terminal.size);
            for data in output {
                if !connection.input(data) {
                    self.input_busy = Some(Instant::now());
                    ui.ctx().request_repaint();
                    break;
                }
            }
        }
    }

    fn show_tunnels(&self, ui: &mut egui::Ui) {
        let SessionTarget::Ssh(settings) = &self.session.target else {
            return;
        };
        if settings.tunnels.is_empty() {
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
        egui::CollapsingHeader::new(heading)
            .id_salt("ssh-tunnels")
            .default_open(true)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("tunnel-status")
                    .max_height(84.0)
                    .show(ui, |ui| {
                        for (index, tunnel) in settings.tunnels.iter().enumerate() {
                            let port = tunnel.listen_port;
                            let label = match &tunnel.kind {
                                SshTunnelKind::Local { host, port: target } => {
                                    format!("-L · local 127.0.0.1:{port} → {host} ({target})")
                                }
                                SshTunnelKind::Remote { host, port: target } => {
                                    format!("-R · remoto 127.0.0.1:{port} → {host} ({target})")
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
                                    (_, Some(Ok(()))) => {
                                        ui.strong("Ativo");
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
            });
    }
}

fn endpoint(session: &Session, vault: Option<&Vault>) -> Result<Endpoint, String> {
    let SessionTarget::Ssh(settings) = &session.target else {
        return Err("A sessão não usa SSH.".into());
    };
    let password = if matches!(settings.auth, SshAuth::Password) {
        let id = session
            .credential_id
            .ok_or("Salve uma senha no cofre para esta sessão.")?;
        let vault = vault
            .filter(|vault| vault.is_unlocked())
            .ok_or("Desbloqueie o cofre para usar a senha da sessão.")?;
        let password = vault
            .get_password(id)
            .map_err(|error| error.to_string())?
            .ok_or("A senha da sessão não foi encontrada no cofre.")?;
        Some(Zeroizing::new(password.to_owned()))
    } else {
        None
    };
    Ok(Endpoint {
        settings: settings.clone(),
        password,
    })
}

impl SshTabs {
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
            if self.client.is_none() {
                self.client = Some(SshClient::new().map_err(|error| error.to_string())?);
            }
            tab.start(ctx, self.client.as_ref().unwrap(), entries, vault, dir)
        })();
        self.focus = true;
        match result {
            Ok(()) => true,
            Err(error) => {
                if tab.connection.is_some() {
                    tab.reconnect_error = Some(error);
                } else {
                    tab.status = Status::Closed(error);
                }
                false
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
            terminal: Terminal::default(),
            files: FilePanel::default(),
            monitor: Monitor::default(),
            status: Status::Connecting,
            prompt: None,
            input_busy: None,
            reconnect_error: None,
            tunnel_status: Vec::new(),
        });
        self.active = Some(id);
        self.start_tab(ctx, id, entries, vault, dir);
    }

    pub fn poll(&mut self, ctx: &egui::Context, preferences: Preferences) {
        for tab in &mut self.tabs {
            tab.ready(ctx, preferences);
        }
    }

    pub fn hide(&mut self) {
        self.active = None;
    }

    pub fn tab_ids(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.tabs.iter().map(|tab| tab.id)
    }

    pub fn active(&self) -> Option<Uuid> {
        self.active
    }

    pub fn select(&mut self, id: Uuid) {
        self.active = Some(id);
        self.focus = true;
    }

    pub fn blocks_shortcuts(&self) -> bool {
        self.rename.is_some()
            || self.tabs.iter().any(|tab| {
                tab.prompt.is_some()
                    || (Some(tab.id) == self.active
                        && (tab.terminal.has_focus || tab.files.has_dialog()))
            })
    }

    pub fn tabs(
        &mut self,
        ui: &mut egui::Ui,
        entries: &[Entry],
        vault: Option<&Vault>,
        dir: Option<&Path>,
    ) -> bool {
        let mut action = None;
        let mut selected = false;
        for tab in &self.tabs {
            ui.push_id(tab.id, |ui| {
                let (status, detail) = match &tab.status {
                    Status::Connecting => (ConnectionStatus::Connecting, ""),
                    Status::Connected => (ConnectionStatus::Connected, ""),
                    Status::Closed(message) => (ConnectionStatus::Disconnected, message.as_str()),
                };
                let (clicked, item) = design::connection_tab(
                    ui,
                    design::icons::TERMINAL_WINDOW,
                    tab.alias.as_deref().unwrap_or(&tab.session.name),
                    self.active == Some(tab.id),
                    status,
                    detail,
                );
                if clicked {
                    self.active = Some(tab.id);
                    self.focus = true;
                    selected = true;
                }
                if let Some(item) = item {
                    action = Some((tab.id, item));
                }
            });
        }
        if let Some((id, TabAction::Close)) = action
            && let Some(index) = self.tabs.iter().position(|tab| tab.id == id)
        {
            self.tabs.remove(index);
            if self.active == Some(id) {
                self.active = self
                    .tabs
                    .get(index)
                    .or_else(|| self.tabs.last())
                    .map(|tab| tab.id);
                self.focus = true;
            }
        }
        if let Some((id, item)) = action
            && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id)
        {
            match item {
                TabAction::Close => {}
                TabAction::Rename => {
                    self.rename =
                        Some((id, tab.alias.as_ref().unwrap_or(&tab.session.name).clone()))
                }
                TabAction::Duplicate => {
                    if let Some(dir) = dir {
                        let session = tab.session.clone();
                        self.open(ui.ctx(), session, entries, vault, dir);
                        selected = true;
                    }
                }
                TabAction::Reconnect => {
                    if let Some(dir) = dir {
                        let previous = tab.session.clone();
                        match tab.refresh_session(entries) {
                            Ok(()) => {
                                if !self.start_tab(ui.ctx(), id, entries, vault, dir)
                                    && let Some(tab) = self
                                        .tabs
                                        .iter_mut()
                                        .find(|tab| tab.id == id && tab.connection.is_some())
                                {
                                    tab.session = previous;
                                }
                            }
                            Err(error) => {
                                tab.connection = None;
                                tab.files.disconnected();
                                tab.prompt = None;
                                tab.reconnect_error = None;
                                tab.status = Status::Closed(error);
                            }
                        }
                        self.select(id);
                        selected = true;
                    }
                }
            }
        }
        selected
    }

    pub fn sftp_toggle(&mut self, ui: &mut egui::Ui) {
        if let Some(tab) = self.tabs.iter_mut().find(|tab| Some(tab.id) == self.active)
            && matches!(tab.status, Status::Connected)
            && ui
                .add(
                    egui::Button::new(format!("{}  SFTP", design::icons::FOLDER_SIMPLE))
                        .selected(tab.files.open)
                        .min_size(egui::vec2(82.0, 43.0)),
                )
                .on_hover_text("Alternar painel SFTP")
                .clicked()
        {
            tab.files.open = !tab.files.open;
        }
    }

    pub fn has_sftp_toggle(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| Some(tab.id) == self.active && matches!(tab.status, Status::Connected))
    }

    pub fn workspace(
        &mut self,
        ui: &mut egui::Ui,
        blocked: bool,
        preferences: Preferences,
    ) -> bool {
        let Some(id) = self.active else { return false };
        let allow_input =
            !blocked && self.rename.is_none() && !self.tabs.iter().any(|tab| tab.prompt.is_some());
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            let focus = self.focus && allow_input;
            self.focus &= !allow_input;
            ui.push_id(id, |ui| tab.show(ui, focus, allow_input, preferences));
        }
        true
    }

    pub fn prompt(&mut self, ctx: &egui::Context) {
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
                Prompt::Passphrase { reply, secret, .. } => {
                    let _ = reply.send((!matches!(decision, Trust::Reject)).then_some(secret));
                }
            }
            self.focus = self.active == Some(tab.id) || self.focus;
        } else {
            tab.prompt = Some(prompt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regulus_core::{ConnectionSettings, SshSettings};

    #[test]
    fn reconnect_with_a_locked_vault_keeps_the_current_ssh_session_connected() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = SshTabs::default();
        let mut session = Session {
            id: Uuid::new_v4(),
            name: "SSH".into(),
            credential_id: Some(Uuid::new_v4()),
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "127.0.0.1".into(),
                    port: 0,
                    username: Some("tester".into()),
                },
                auth: SshAuth::Agent,
                keepalive_seconds: 30,
                remote_monitor: false,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            }),
        };
        tabs.open(&ctx, session.clone(), &[], None, dir.path());
        tabs.tabs[0].status = Status::Connected;
        let SessionTarget::Ssh(settings) = &mut session.target else {
            unreachable!()
        };
        settings.auth = SshAuth::Password;
        tabs.tabs[0].session = session;
        let vault = Vault::new(dir.path().join("vault.bin"));
        assert!(!vault.is_unlocked());
        tabs.start_tab(&ctx, tabs.active().unwrap(), &[], Some(&vault), dir.path());
        assert!(tabs.tabs[0].connection.is_some());
        assert!(matches!(tabs.tabs[0].status, Status::Connected));
        assert!(
            tabs.tabs[0]
                .reconnect_error
                .as_deref()
                .unwrap()
                .contains("Desbloqueie o cofre")
        );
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
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "127.0.0.1".into(),
                    port: 0,
                    username: Some("tester".into()),
                },
                auth: SshAuth::Agent,
                keepalive_seconds: 30,
                remote_monitor: false,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            }),
        };
        let mut tab = Tab {
            alias: None,
            id: Uuid::new_v4(),
            session: saved.clone(),
            connection: None,
            terminal: Terminal::default(),
            files: FilePanel::default(),
            monitor: Monitor::default(),
            status: Status::Connecting,
            prompt: None,
            input_busy: None,
            reconnect_error: None,
            tunnel_status: Vec::new(),
        };
        tab.start(&ui, &client, &[], None, dir.path()).unwrap();
        tab.status = Status::Connected;
        tab.files = FilePanel::with_pending_overwrite();
        assert!(tab.files.has_dialog());
        if let SessionTarget::Ssh(settings) = &mut saved.target {
            settings.connection.host = "127.0.0.2".into();
        }
        tab.refresh_session(&[Entry::Session(saved)]).unwrap();
        tab.start(&ui, &client, &[], None, dir.path()).unwrap();
        assert!(!tab.files.has_dialog());
        assert!(tab.files.open);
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
                    target: SessionTarget::Ssh(SshSettings {
                        connection: ConnectionSettings {
                            host: "example.test".into(),
                            port: 22,
                            username: None,
                        },
                        auth: SshAuth::Password,
                        keepalive_seconds: 30,
                        remote_monitor: false,
                        jump_hosts: Vec::new(),
                        tunnels: Vec::new(),
                    }),
                },
                alias: None,
                connection: None,
                terminal: Terminal::default(),
                files: FilePanel::default(),
                monitor: Monitor::default(),
                status: Status::Connected,
                prompt: None,
                input_busy: None,
                reconnect_error: None,
                tunnel_status: Vec::new(),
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
                            Preferences {
                                terminal_custom_font: false,
                                ..Preferences::default()
                            },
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
    fn reconnect_refreshes_credential_and_does_not_use_a_deleted_session() {
        let mut saved = Session {
            id: Uuid::new_v4(),
            name: "SSH".into(),
            credential_id: Some(Uuid::new_v4()),
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "example.test".into(),
                    port: 22,
                    username: Some("tester".into()),
                },
                auth: SshAuth::Password,
                keepalive_seconds: 30,
                remote_monitor: false,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            }),
        };
        let mut tab = Tab {
            alias: None,
            id: Uuid::new_v4(),
            session: saved.clone(),
            connection: None,
            terminal: Terminal::default(),
            files: FilePanel::default(),
            monitor: Monitor::default(),
            status: Status::Closed("Offline".into()),
            prompt: None,
            input_busy: None,
            reconnect_error: None,
            tunnel_status: Vec::new(),
        };
        saved.credential_id = Some(Uuid::new_v4());
        tab.refresh_session(&[Entry::Session(saved.clone())])
            .unwrap();
        assert_eq!(tab.session.credential_id, saved.credential_id);
        assert!(tab.refresh_session(&[]).is_err());
    }
}
