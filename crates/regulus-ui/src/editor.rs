use eframe::egui;
use regulus_core::{
    ConnectionSettings, Entry, RdpSettings, Session, SessionTarget, SshAuth, SshSettings,
    SshTunnel, SshTunnelKind, Uuid,
};
use zeroize::Zeroizing;

use crate::{
    design::{self, icons},
    secret_input::password_field,
};

#[derive(Clone, Copy, PartialEq)]
enum Protocol {
    Ssh,
    Rdp,
}

#[derive(Clone, Copy, PartialEq)]
enum Auth {
    Password,
    Key,
    Agent,
}

pub struct SessionEditor {
    pub parent: Option<Uuid>,
    pub existing: Option<Uuid>,
    original_credential: Option<Uuid>,
    original_ssh_key: bool,
    name: String,
    host: String,
    port: String,
    username: String,
    domain: String,
    key_path: String,
    keepalive: String,
    remote_monitor: bool,
    jump_hosts: Vec<Uuid>,
    tunnels: Vec<SshTunnel>,
    protocol: Protocol,
    auth: Auth,
    password: Zeroizing<String>,
    forget_password: bool,
}

impl SessionEditor {
    pub fn new(parent: Option<Uuid>, session: Option<&Session>) -> Self {
        let mut editor = Self {
            parent,
            existing: None,
            original_credential: None,
            original_ssh_key: false,
            name: String::new(),
            host: String::new(),
            port: "22".into(),
            username: String::new(),
            domain: String::new(),
            key_path: String::new(),
            keepalive: regulus_core::default_ssh_keepalive().to_string(),
            remote_monitor: false,
            jump_hosts: Vec::new(),
            tunnels: Vec::new(),
            protocol: Protocol::Ssh,
            auth: Auth::Password,
            password: Zeroizing::default(),
            forget_password: false,
        };
        if let Some(session) = session {
            editor.existing = Some(session.id);
            editor.original_credential = session.credential_id;
            editor.name.clone_from(&session.name);
            let connection = session.target.connection();
            editor.host.clone_from(&connection.host);
            editor.port = connection.port.to_string();
            editor.username = connection.username.clone().unwrap_or_default();
            match &session.target {
                SessionTarget::Ssh(settings) => {
                    editor.keepalive = settings.keepalive_seconds.to_string();
                    editor.remote_monitor = settings.remote_monitor;
                    editor.jump_hosts.clone_from(&settings.jump_hosts);
                    editor.tunnels.clone_from(&settings.tunnels);
                    match &settings.auth {
                        SshAuth::Password => {}
                        SshAuth::Agent => editor.auth = Auth::Agent,
                        SshAuth::Key { key_path } => {
                            editor.original_ssh_key = true;
                            editor.auth = Auth::Key;
                            editor.key_path = key_path.to_string_lossy().into_owned();
                        }
                    }
                }
                SessionTarget::Rdp(settings) => {
                    editor.protocol = Protocol::Rdp;
                    editor.domain = settings.domain.clone().unwrap_or_default();
                }
            }
        }
        editor
    }

    pub fn title(&self) -> &'static str {
        if self.existing.is_some() {
            "Editar host"
        } else {
            "Novo host"
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, folder: &str, entries: &[Entry]) {
        let mut protocol = self.protocol;
        ui.horizontal_wrapped(|ui| {
            design::segmented(
                ui,
                &mut protocol,
                &[(Protocol::Ssh, "SSH"), (Protocol::Rdp, "RDP")],
            );
            ui.weak(format!("{}  Pasta: {folder}", icons::FOLDER_SIMPLE));
        });
        if protocol != self.protocol {
            if (protocol == Protocol::Ssh && self.port == "3389")
                || (protocol == Protocol::Rdp && self.port == "22")
            {
                self.port = if protocol == Protocol::Ssh {
                    "22"
                } else {
                    "3389"
                }
                .into();
            }
            self.protocol = protocol;
        }

        ui.separator();
        ui.strong("Conexão");
        let width = ui.available_width();
        text_field(ui, "Nome", &mut self.name, width);
        let wide = (width - ui.spacing().item_spacing.x) * 0.67;
        let narrow = width - wide - ui.spacing().item_spacing.x;
        ui.horizontal(|ui| {
            text_field(ui, "Host", &mut self.host, wide);
            text_field(ui, "Porta", &mut self.port, narrow);
        });
        ui.horizontal(|ui| {
            text_field(ui, "Usuário (opcional)", &mut self.username, wide);
            if protocol == Protocol::Rdp {
                text_field(ui, "Domínio (opcional)", &mut self.domain, narrow);
            } else {
                text_field(ui, "Keepalive (s)", &mut self.keepalive, narrow);
            }
        });
        if protocol == Protocol::Ssh {
            ui.weak("Use 0 para desativar o keepalive.");
            ui.checkbox(&mut self.remote_monitor, "Monitorar servidor Linux");
        }
        ui.separator();
        ui.strong("Autenticação");
        if protocol == Protocol::Ssh {
            self.show_auth(ui);
            if self.auth == Auth::Key {
                text_field(ui, "Caminho da chave", &mut self.key_path, width);
            }
        }
        if self.accepts_password() {
            ui.weak("Senha (opcional)");
            ui.add_enabled_ui(!self.forget_password, |ui| {
                ui.spacing_mut().text_edit_width = f32::INFINITY;
                let hint = if self.original_credential.is_some() {
                    "Em branco para manter"
                } else {
                    "Informe uma senha"
                };
                password_field(ui, &mut self.password, hint);
            });
            ui.weak(format!(
                "{}  Se informada, a senha será salva no cofre desbloqueado.",
                icons::VAULT
            ));
        }

        if self.original_credential.is_some() && self.accepts_password() {
            ui.checkbox(&mut self.forget_password, "Remover credencial salva");
        }
        if protocol == Protocol::Ssh {
            self.show_jump_hosts(ui, entries);
            self.show_tunnels(ui);
        }
    }

    fn show_jump_hosts(&mut self, ui: &mut egui::Ui, entries: &[Entry]) {
        ui.separator();
        ui.strong("Saltos SSH (ProxyJump)");
        ui.weak("O primeiro salto é conectado antes dos demais. Cada host usa sua própria autenticação.");
        let mut choices = Vec::new();
        saved_ssh(entries, &mut choices);
        let mut swap = None;
        let mut remove = None;
        for (index, id) in self.jump_hosts.iter().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let name = choices
                        .iter()
                        .find(|session| session.id == *id)
                        .map_or("Host SSH indisponível", |session| &session.name);
                    ui.label(format!("{}. {name}", index + 1));
                    if ui
                        .add_enabled(index > 0, egui::Button::new("↑"))
                        .on_hover_text("Mover para cima")
                        .clicked()
                    {
                        swap = Some((index, index - 1));
                    }
                    if ui
                        .add_enabled(index + 1 < self.jump_hosts.len(), egui::Button::new("↓"))
                        .on_hover_text("Mover para baixo")
                        .clicked()
                    {
                        swap = Some((index, index + 1));
                    }
                    if ui.button("Remover").clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            self.jump_hosts.remove(index);
        } else if let Some((a, b)) = swap {
            self.jump_hosts.swap(a, b);
        }
        let mut choices = choices
            .into_iter()
            .filter(|session| {
                self.existing != Some(session.id) && !self.jump_hosts.contains(&session.id)
            })
            .peekable();
        if choices.peek().is_none() {
            ui.weak("Nenhum outro host SSH salvo disponível.");
            return;
        }
        let mut add = None;
        egui::ComboBox::from_id_salt("jump-hosts")
            .selected_text("Adicionar salto…")
            .show_ui(ui, |ui| {
                for session in choices {
                    let address = session.target.connection();
                    if ui
                        .selectable_label(
                            false,
                            format!("{} · {} ({})", session.name, address.host, address.port),
                        )
                        .clicked()
                    {
                        add = Some(session.id);
                    }
                }
            });
        self.jump_hosts.extend(add);
    }

    fn show_tunnels(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.strong("Túneis SSH");
        ui.weak("Escuta em 127.0.0.1. Para -R, o servidor SSH precisa manter GatewayPorts desativado ou em clientspecified.");
        let mut remove = None;
        for (index, tunnel) in self.tunnels.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let label = match tunnel.kind {
                        SshTunnelKind::Local { .. } => "-L · Local",
                        SshTunnelKind::Remote { .. } => "-R · Remoto",
                        SshTunnelKind::Dynamic => "-D · SOCKS5",
                    };
                    ui.strong(label);
                    ui.label("Porta de escuta");
                    ui.add(egui::DragValue::new(&mut tunnel.listen_port).range(1..=u16::MAX));
                    if ui.button("Remover").clicked() {
                        remove = Some(index);
                    }
                });
                if let SshTunnelKind::Local { host, port } | SshTunnelKind::Remote { host, port } =
                    &mut tunnel.kind
                {
                    let width = ui.available_width();
                    ui.horizontal_wrapped(|ui| {
                        text_field(ui, "Host de destino", host, (width * 0.65).max(1.0));
                        ui.vertical(|ui| {
                            ui.weak("Porta de destino");
                            ui.add(egui::DragValue::new(port).range(1..=u16::MAX));
                        });
                    });
                }
                ui.add_space(4.0);
            });
        }
        if let Some(index) = remove {
            self.tunnels.remove(index);
        }
        ui.horizontal_wrapped(|ui| {
            let host = || "127.0.0.1".into();
            let local = ui.button("+ Local (-L)").clicked();
            let remote = ui.button("+ Remoto (-R)").clicked();
            let dynamic = ui.button("+ SOCKS5 (-D)").clicked();
            let (listen_port, kind) = if local {
                (
                    8080,
                    SshTunnelKind::Local {
                        host: host(),
                        port: 80,
                    },
                )
            } else if remote {
                (
                    8080,
                    SshTunnelKind::Remote {
                        host: host(),
                        port: 80,
                    },
                )
            } else if dynamic {
                (1080, SshTunnelKind::Dynamic)
            } else {
                return;
            };
            self.tunnels.push(SshTunnel { listen_port, kind });
        });
    }

    fn show_auth(&mut self, ui: &mut egui::Ui) -> egui::Response {
        design::segmented(
            ui,
            &mut self.auth,
            &[
                (Auth::Password, "Senha"),
                (Auth::Key, "Chave"),
                (Auth::Agent, "Agente SSH"),
            ],
        )
    }

    fn accepts_password(&self) -> bool {
        self.protocol == Protocol::Rdp || self.auth == Auth::Password
    }

    pub fn session(&self) -> Result<Session, &'static str> {
        let name = self.name.trim();
        let host = self.host.trim();
        if name.is_empty() || host.is_empty() {
            return Err("Preencha o nome e o host.");
        }
        if host.chars().any(char::is_whitespace) {
            return Err("O host não pode conter espaços.");
        }
        let port = self
            .port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or("A porta deve estar entre 1 e 65535.")?;
        let connection = ConnectionSettings {
            host: host.into(),
            port,
            username: optional_field(&self.username),
        };
        if self.protocol == Protocol::Ssh {
            for tunnel in &self.tunnels {
                tunnel.validate()?;
            }
        }
        let target = match self.protocol {
            Protocol::Ssh => SessionTarget::Ssh(SshSettings {
                connection,
                remote_monitor: self.remote_monitor,
                jump_hosts: self.jump_hosts.clone(),
                tunnels: self.tunnels.clone(),
                keepalive_seconds: self
                    .keepalive
                    .trim()
                    .parse()
                    .map_err(|_| "Informe um keepalive entre 0 e 65535 segundos.")?,
                auth: match self.auth {
                    Auth::Password => SshAuth::Password,
                    Auth::Agent => SshAuth::Agent,
                    Auth::Key => {
                        if self.key_path.trim().is_empty() {
                            return Err("Informe o caminho da chave.");
                        }
                        SshAuth::Key {
                            key_path: self.key_path.trim().into(),
                        }
                    }
                },
            }),
            Protocol::Rdp => SessionTarget::Rdp(RdpSettings {
                connection,
                domain: optional_field(&self.domain),
            }),
        };
        let retains_credential = if self.original_ssh_key {
            self.protocol == Protocol::Ssh && self.auth == Auth::Key
        } else {
            self.accepts_password()
        };
        Ok(Session {
            id: self.existing.unwrap_or_else(Uuid::new_v4),
            name: name.into(),
            credential_id: if retains_credential && !self.forget_password {
                self.original_credential
            } else {
                None
            },
            target,
        })
    }

    pub fn password(&self) -> Option<&Zeroizing<String>> {
        (self.accepts_password() && !self.forget_password && !self.password.is_empty())
            .then_some(&self.password)
    }
}

fn saved_ssh<'a>(entries: &'a [Entry], result: &mut Vec<&'a Session>) {
    for entry in entries {
        match entry {
            Entry::Folder(folder) => saved_ssh(&folder.entries, result),
            Entry::Session(session) if matches!(session.target, SessionTarget::Ssh(_)) => {
                result.push(session)
            }
            _ => {}
        }
    }
}

fn text_field(ui: &mut egui::Ui, label: &str, value: &mut String, width: f32) {
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.weak(label);
        ui.add_sized(
            [width, 36.0],
            design::input(egui::TextEdit::singleline(value)),
        );
    });
}

fn optional_field(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authentication_segment_changes_selection_without_closing_the_modal() {
        let ctx = egui::Context::default();
        let modal_id = egui::Id::new("session_action");
        let mut editor = SessionEditor::new(None, None);
        let mut frame = |events, raise_modal| {
            let mut response = None;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    let modal = egui::Modal::new(modal_id).show(ctx, |ui| editor.show_auth(ui));
                    if raise_modal {
                        ctx.move_to_top(modal.response.layer_id);
                    }
                    response = Some((modal.inner.rect, modal.should_close()));
                },
            );
            response.unwrap()
        };
        frame(vec![], false);
        let rect = frame(vec![], true).0;
        let pos = egui::pos2(rect.left() + 103.0, rect.center().y);
        for pressed in [true, false] {
            let (_, closed) = frame(
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                false,
            );
            assert!(!closed);
        }
        assert!(editor.auth == Auth::Key);
    }

    #[test]
    fn renaming_legacy_ssh_key_session_keeps_its_vault_reference() {
        let credential_id = Uuid::new_v4();
        let session = Session {
            id: Uuid::new_v4(),
            name: "Original".into(),
            credential_id: Some(credential_id),
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "example.test".into(),
                    port: 22,
                    username: None,
                },
                auth: SshAuth::Key {
                    key_path: "id".into(),
                },
                keepalive_seconds: 30,
                remote_monitor: false,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            }),
        };
        let mut editor = SessionEditor::new(None, Some(&session));
        editor.name = "Renomeada".into();
        assert_eq!(editor.session().unwrap().credential_id, Some(credential_id));
        assert!(editor.password().is_none());
        editor.auth = Auth::Agent;
        assert_eq!(editor.session().unwrap().credential_id, None);
        editor.auth = Auth::Password;
        assert_eq!(editor.session().unwrap().credential_id, None);
    }
}
