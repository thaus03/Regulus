use eframe::egui;
use regulus_core::{
    ConnectionSettings, RdpSettings, Session, SessionTarget, SshAuth, SshSettings, Uuid,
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

    pub fn show(&mut self, ui: &mut egui::Ui, folder: &str) {
        ui.weak("CADASTRO DE SERVIDOR");
        ui.label(design::title(
            if self.existing.is_some() {
                "Editar host"
            } else {
                "Novo host"
            },
            23.0,
        ));

        let mut protocol = self.protocol;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut protocol, Protocol::Ssh, "SSH");
            ui.selectable_value(&mut protocol, Protocol::Rdp, "RDP");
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
    }

    fn show_auth(&mut self, ui: &mut egui::Ui) -> egui::Response {
        let modal_layer = ui.layer_id();
        egui::ComboBox::from_id_salt("auth")
            .selected_text(match self.auth {
                Auth::Password => "Senha",
                Auth::Key => "Chave",
                Auth::Agent => "Agente SSH",
            })
            .show_ui(ui, |ui| {
                ui.ctx().set_sublayer(modal_layer, ui.layer_id());
                ui.selectable_value(&mut self.auth, Auth::Password, "Senha");
                ui.selectable_value(&mut self.auth, Auth::Key, "Chave");
                ui.selectable_value(&mut self.auth, Auth::Agent, "Agente SSH");
            })
            .response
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
        let target = match self.protocol {
            Protocol::Ssh => SessionTarget::Ssh(SshSettings {
                connection,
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

fn text_field(ui: &mut egui::Ui, label: &str, value: &mut String, width: f32) {
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.weak(label);
        ui.add(egui::TextEdit::singleline(value).desired_width(width));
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
    fn authentication_popup_stays_interactive_above_its_modal() {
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
                    response = Some((modal.inner.id, modal.should_close()));
                },
            );
            response.unwrap()
        };
        let popup_id = frame(vec![], false).0.with("popup");
        egui::Popup::open_id(&ctx, popup_id);
        frame(vec![], false);
        frame(vec![], true);
        let pos = ctx.memory(|mem| mem.area_rect(popup_id)).unwrap().center();
        assert_eq!(ctx.layer_id_at(pos).map(|layer| layer.id), Some(popup_id));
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
