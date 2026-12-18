use eframe::egui;
use regulus_core::{
    ConnectionSettings, RdpSettings, Session, SessionTarget, SshAuth, SshSettings, Uuid,
};
use zeroize::Zeroizing;

use crate::secret_input::password_field;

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

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading(if self.existing.is_some() {
            "Editar sessão"
        } else {
            "Nova sessão"
        });

        let mut protocol = self.protocol;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut protocol, Protocol::Ssh, "SSH");
            ui.selectable_value(&mut protocol, Protocol::Rdp, "RDP");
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

        egui::Grid::new("session_fields").show(ui, |ui| {
            text_row(ui, "Nome", &mut self.name);
            text_row(ui, "Host", &mut self.host);
            text_row(ui, "Porta", &mut self.port);
            text_row(ui, "Usuário", &mut self.username);

            if self.protocol == Protocol::Rdp {
                text_row(ui, "Domínio", &mut self.domain);
            } else {
                text_row(ui, "Keepalive (s, 0 desativa)", &mut self.keepalive);
                ui.label("Autenticação");
                egui::ComboBox::from_id_salt("auth")
                    .selected_text(match self.auth {
                        Auth::Password => "Senha",
                        Auth::Key => "Chave",
                        Auth::Agent => "Agente SSH",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.auth, Auth::Password, "Senha");
                        ui.selectable_value(&mut self.auth, Auth::Key, "Chave");
                        ui.selectable_value(&mut self.auth, Auth::Agent, "Agente SSH");
                    });
                ui.end_row();
                if self.auth == Auth::Key {
                    text_row(ui, "Caminho da chave", &mut self.key_path);
                }
            }
            if self.accepts_password() {
                ui.label("Senha");
                ui.add_enabled_ui(!self.forget_password, |ui| {
                    let hint = if self.original_credential.is_some() {
                        "Em branco para manter"
                    } else {
                        "Opcional"
                    };
                    password_field(ui, &mut self.password, hint);
                });
                ui.end_row();
            }
        });

        if self.original_credential.is_some() && self.accepts_password() {
            ui.checkbox(&mut self.forget_password, "Remover credencial salva");
        }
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

fn text_row(ui: &mut egui::Ui, label: &str, value: &mut String) {
    ui.label(label);
    ui.text_edit_singleline(value);
    ui.end_row();
}

fn optional_field(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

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
