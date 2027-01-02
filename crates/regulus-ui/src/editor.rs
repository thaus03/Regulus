use eframe::egui;
use regulus_core::{
    ConnectionSettings, Entry, RdpSettings, Session, SessionTarget, SshAuth, SshSettings,
    SshTunnel, SshTunnelKind, Uuid, resolve_jump_hosts,
};
use regulus_vault::Vault;
use zeroize::Zeroizing;

use crate::{
    design::{self, icons},
    secret_input::password_field,
};

#[derive(Clone, Copy, PartialEq)]
enum Protocol {
    Ssh,
    Rdp,
    Wsl,
}

const HOST_FIELD_HEIGHT: f32 = 28.0;
const PROTOCOL_CHOICES: &[(Protocol, &str, &str)] = &[
    (Protocol::Ssh, "SSH", icons::TERMINAL_WINDOW),
    (Protocol::Rdp, "RDP", icons::MONITOR),
    #[cfg(windows)]
    (Protocol::Wsl, "WSL local", icons::LINUX_LOGO),
];

fn protocol_selector(ui: &mut egui::Ui, protocol: &mut Protocol) -> egui::Response {
    let width = 116.0;
    let spacing = 4.0;
    let row_width = (width + spacing) * PROTOCOL_CHOICES.len() as f32 - spacing;
    ui.allocate_ui_with_layout(
        egui::vec2(row_width, HOST_FIELD_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = spacing;
            for &(choice, label, icon) in PROTOCOL_CHOICES {
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(width, HOST_FIELD_HEIGHT),
                    egui::Sense::click(),
                );
                let selected = *protocol == choice;
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::SelectableLabel,
                        ui.is_enabled(),
                        selected,
                        label,
                    )
                });
                let painter = ui.painter();
                let visuals = ui.visuals();
                if selected {
                    painter.rect_filled(rect, 6, visuals.selection.bg_fill);
                }
                if response.hovered() || response.has_focus() {
                    painter.rect_stroke(
                        rect,
                        6,
                        ui.style().interact(&response).bg_stroke,
                        egui::StrokeKind::Inside,
                    );
                }
                let y = rect.center().y;
                for (x, text, size) in [(8.0, icon, 14.0), (28.0, label, 13.0)] {
                    painter.text(
                        egui::pos2(rect.left() + x, y),
                        egui::Align2::LEFT_CENTER,
                        text,
                        egui::FontId::proportional(size),
                        visuals.text_color(),
                    );
                }
                if selected {
                    painter.text(
                        egui::pos2(rect.right() - 8.0, y),
                        egui::Align2::RIGHT_CENTER,
                        icons::CHECK_CIRCLE,
                        egui::FontId::proportional(13.0),
                        visuals.hyperlink_color,
                    );
                }
                if response.clicked() {
                    *protocol = choice;
                }
            }
        },
    )
    .response
}

#[derive(Clone, Copy, PartialEq)]
enum Auth {
    Password,
    Key,
    Agent,
    Inherited,
}

fn auth_method_label(method: Option<Auth>) -> &'static str {
    match method {
        Some(Auth::Password) => "Senha",
        Some(Auth::Key) => "Chave SSH",
        Some(Auth::Agent) => "Agente SSH",
        Some(Auth::Inherited) => "Herdar da pasta",
        None => "Credencial do cofre",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorTab {
    General,
    JumpHosts,
    Tunnels,
}

#[derive(Debug)]
pub(super) struct EditorError {
    tab: EditorTab,
    pub message: &'static str,
}

impl EditorError {
    fn general(message: &'static str) -> Self {
        Self {
            tab: EditorTab::General,
            message,
        }
    }
}

pub struct SessionEditor {
    pub parent: Option<Uuid>,
    pub existing: Option<Uuid>,
    scroll_id: Uuid,
    original_credential: Option<Uuid>,
    original_ssh_key: bool,
    name: String,
    host: String,
    port: String,
    username: String,
    domain: String,
    key_path: String,
    keepalive: String,
    startup_command: String,
    jump_hosts: Vec<Uuid>,
    tunnels: Vec<SshTunnel>,
    protocol: Protocol,
    tab: EditorTab,
    jump_error: bool,
    show_validation: bool,
    auth: Auth,
    use_named_credential: bool,
    inherit_credential: bool,
    named_credential_id: Option<Uuid>,
    prompt_for_password: bool,
    password: Zeroizing<String>,
    forget_password: bool,
    #[cfg(windows)]
    wsl_distro: String,
    #[cfg(windows)]
    wsl_user: String,
    #[cfg(windows)]
    wsl_directory: String,
    #[cfg(windows)]
    wsl_distros: crate::wsl::Discovery,
}

impl SessionEditor {
    pub fn new(parent: Option<Uuid>, session: Option<&Session>) -> Self {
        let mut editor = Self {
            parent,
            existing: None,
            scroll_id: Uuid::new_v4(),
            original_credential: None,
            original_ssh_key: false,
            name: String::new(),
            host: String::new(),
            port: "22".into(),
            username: String::new(),
            domain: String::new(),
            key_path: String::new(),
            keepalive: regulus_core::default_ssh_keepalive().to_string(),
            startup_command: String::new(),
            jump_hosts: Vec::new(),
            tunnels: Vec::new(),
            protocol: Protocol::Ssh,
            tab: EditorTab::General,
            jump_error: false,
            show_validation: false,
            auth: Auth::Password,
            use_named_credential: false,
            inherit_credential: false,
            named_credential_id: None,
            prompt_for_password: false,
            password: Zeroizing::default(),
            forget_password: false,
            #[cfg(windows)]
            wsl_distro: String::new(),
            #[cfg(windows)]
            wsl_user: String::new(),
            #[cfg(windows)]
            wsl_directory: String::new(),
            #[cfg(windows)]
            wsl_distros: Default::default(),
        };
        if let Some(session) = session {
            editor.existing = Some(session.id);
            editor.original_credential = session.credential_id;
            editor.named_credential_id = session.named_credential_id;
            editor.use_named_credential = editor.named_credential_id.is_some();
            editor.inherit_credential = session.inherit_credential;
            editor.use_named_credential |= session.inherit_credential;
            editor.prompt_for_password = session.prompt_for_password;
            editor.name.clone_from(&session.name);
            if let Some(connection) = session.target.connection() {
                editor.host.clone_from(&connection.host);
                editor.port = connection.port.to_string();
                editor.username = connection.username.clone().unwrap_or_default();
            }
            match &session.target {
                SessionTarget::Ssh(settings) => {
                    editor.keepalive = settings.keepalive_seconds.to_string();
                    editor.startup_command = settings.startup_command.clone().unwrap_or_default();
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
                SessionTarget::Wsl(settings) => {
                    editor.protocol = Protocol::Wsl;
                    #[cfg(windows)]
                    {
                        editor.wsl_distro.clone_from(&settings.distro);
                        editor.wsl_user = settings.username.clone().unwrap_or_default();
                        editor.wsl_directory = settings.directory.clone().unwrap_or_default();
                    }
                    #[cfg(not(windows))]
                    let _ = settings;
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

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        entries: &[Entry],
        height: f32,
        vault: Option<&Vault>,
    ) {
        let top = ui.next_widget_position().y;
        let mut protocol = self.protocol;
        protocol_selector(ui, &mut protocol);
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
            self.tab = EditorTab::General;
            self.jump_error = false;
            self.show_validation = false;
        }

        let height = (height - (ui.next_widget_position().y - top)).max(1.0);
        egui::ScrollArea::vertical()
            .id_salt(("host-form", self.scroll_id, protocol as u8))
            .max_height(height)
            .min_scrolled_height(0.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.spacing_mut().interact_size.y = HOST_FIELD_HEIGHT;
                if protocol == Protocol::Wsl {
                    self.show_wsl(ui);
                } else {
                    self.show_general(ui, entries, vault);
                }
            });
    }

    fn show_wsl(&mut self, ui: &mut egui::Ui) {
        #[cfg(not(windows))]
        ui.weak("Sessões WSL locais estão disponíveis apenas no Windows.");
        #[cfg(windows)]
        {
            let result = self
                .wsl_distros
                .poll(ui.ctx())
                .map(|result| result.map_err(String::as_str));
            if wsl_connection_fields(
                ui,
                &mut self.name,
                &mut self.wsl_distro,
                &mut self.wsl_user,
                &mut self.wsl_directory,
                result,
            ) {
                self.wsl_distros = Default::default();
                ui.ctx().request_repaint();
            }
        }
    }

    fn show_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in self.tabs() {
                let marked = self.tab_has_error(tab);
                let label = if marked {
                    egui::RichText::new(format!("{label}  ·  Erro"))
                        .color(ui.visuals().error_fg_color)
                } else {
                    egui::RichText::new(label)
                };
                if ui
                    .add(egui::Button::new(label).selected(self.tab == tab))
                    .clicked()
                {
                    self.tab = tab;
                }
            }
        });
    }

    fn tabs(&self) -> [(EditorTab, String); 3] {
        let counted = |label: &str, count| {
            if count == 0 {
                label.to_owned()
            } else {
                format!("{label} ({count})")
            }
        };
        [
            (EditorTab::General, "Opções da sessão".into()),
            (
                EditorTab::JumpHosts,
                counted("Jump hosts", self.jump_hosts.len()),
            ),
            (EditorTab::Tunnels, counted("Túneis", self.tunnels.len())),
        ]
    }

    pub(super) fn show_session_error(&mut self, error: &EditorError) {
        self.show_validation = true;
        self.tab = error.tab;
    }

    pub(super) fn show_jump_error(&mut self) {
        if self.protocol == Protocol::Ssh {
            self.jump_error = true;
            self.tab = EditorTab::JumpHosts;
        }
    }

    fn tab_has_error(&self, tab: EditorTab) -> bool {
        match tab {
            EditorTab::General => {
                self.show_validation
                    && (self.validate_connection().is_err() || self.ssh_options().is_err())
            }
            EditorTab::JumpHosts => self.jump_error,
            EditorTab::Tunnels => {
                self.show_validation && self.tunnels.iter().any(|tunnel| tunnel.validate().is_err())
            }
        }
    }

    fn show_username(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        entries: &[Entry],
        vault: Option<&Vault>,
    ) {
        if self.use_named_credential {
            let mut username = self
                .credential_id(entries)
                .and_then(|id| {
                    crate::credentials::lookup_for(vault, id, self.protocol == Protocol::Rdp).ok()
                })
                .map_or("—", |credential| credential.username.as_str());
            ui.vertical(|ui| {
                ui.weak("Usuário da credencial");
                ui.add_sized(
                    [width, ui.spacing().interact_size.y],
                    egui::TextEdit::singleline(&mut username).interactive(false),
                );
            });
        } else {
            text_field(ui, "Usuário", &mut self.username, width);
        }
    }

    fn show_general(&mut self, ui: &mut egui::Ui, entries: &[Entry], vault: Option<&Vault>) {
        let width = ui.available_width();
        ui.strong("Conexão");
        let wide = (width - ui.spacing().item_spacing.x) * 0.67;
        let narrow = width - wide - ui.spacing().item_spacing.x;
        ui.horizontal_top(|ui| {
            text_field(ui, "Nome", &mut self.name, wide);
            self.show_username(ui, narrow, entries, vault);
        });
        ui.horizontal(|ui| {
            text_field(ui, "Host", &mut self.host, wide);
            text_field(ui, "Porta", &mut self.port, narrow);
        });
        if self.protocol == Protocol::Rdp {
            let label = if self.use_named_credential {
                "Sobrescrever domínio"
            } else {
                "Domínio"
            };
            text_field(ui, label, &mut self.domain, wide);
            if self.use_named_credential {
                let domain = self
                    .credential_id(entries)
                    .and_then(|id| crate::credentials::rdp_credential(vault, id).ok())
                    .and_then(|credential| credential.domain.as_deref())
                    .unwrap_or("nenhum");
                ui.weak(format!("Em branco usa o domínio da credencial: {domain}."));
            }
        }
        ui.add_space(8.0);
        ui.strong("Autenticação");
        let method_width = (width - ui.spacing().item_spacing.x) * 0.4;
        let secret_width = width - method_width - ui.spacing().item_spacing.x;
        let credential = ui
            .horizontal_top(|ui| {
                ui.vertical(|ui| self.show_auth_method(ui, method_width));
                if self.inherit_credential {
                    ui.vertical(|ui| {
                        ui.set_width(secret_width);
                        ui.weak("Origem da credencial");
                        let origin = match self.inherited_origin(entries, vault) {
                            Ok(origin) | Err(origin) => origin,
                        };
                        ui.add_sized(
                            [ui.available_width(), ui.spacing().interact_size.y],
                            egui::Label::new(origin).truncate().selectable(false),
                        );
                    });
                    None
                } else if self.use_named_credential {
                    Some(
                        ui.vertical(|ui| {
                            ui.set_width(secret_width);
                            self.show_credential_selector(ui, entries, vault)
                        })
                        .inner,
                    )
                } else {
                    if self.accepts_password() {
                        ui.vertical(|ui| {
                            ui.set_width(secret_width);
                            self.show_password(ui);
                        });
                    } else if self.protocol == Protocol::Ssh && self.auth == Auth::Key {
                        text_field(ui, "Caminho da chave", &mut self.key_path, secret_width);
                    }
                    None
                }
            })
            .inner;
        match credential {
            Some(Ok(Some(uses))) => {
                ui.horizontal_wrapped(|ui| {
                    ui.weak(format!(
                        "{}  O segredo é lido do cofre ao conectar.",
                        icons::VAULT
                    ));
                    ui.weak(format!("·  {uses} vínculo(s)"));
                });
            }
            Some(Err(message)) => {
                ui.weak(message);
            }
            _ => {}
        }
        if self.accepts_password() {
            ui.weak(format!(
                "{}  Se informada, a senha será salva no cofre desbloqueado.",
                icons::VAULT
            ));
            if self.prompt_for_password {
                ui.weak("Sem senha salva, será solicitada ao conectar.");
            }
        }

        if self.original_credential.is_some() && self.accepts_password() {
            ui.checkbox(&mut self.forget_password, "Remover credencial salva");
        }
        if self.protocol == Protocol::Ssh {
            ui.add_space(8.0);
            self.show_tabs(ui);
            match self.tab {
                EditorTab::General => {
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            text_field(ui, "Executar comando", &mut self.startup_command, wide);
                            ui.weak("Salvo em texto simples; não inclua segredos.");
                        });
                        ui.vertical(|ui| {
                            text_field(ui, "Keepalive (s)", &mut self.keepalive, narrow);
                            ui.weak("0 desativa.");
                        });
                    });
                }
                EditorTab::JumpHosts => self.show_jump_hosts(ui, entries, vault),
                EditorTab::Tunnels => self.show_tunnels(ui, entries, vault),
            }
        }
    }

    fn show_password(&mut self, ui: &mut egui::Ui) {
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
    }

    fn show_credential_selector(
        &mut self,
        ui: &mut egui::Ui,
        entries: &[Entry],
        vault: Option<&Vault>,
    ) -> Result<Option<usize>, &'static str> {
        let Some(credentials) = vault.and_then(|vault| vault.named_credentials().ok()) else {
            return Err("Abra o cofre para consultar ou escolher uma credencial.");
        };
        let compatible = |credential: &regulus_vault::NamedCredential| {
            self.protocol == Protocol::Ssh
                || matches!(
                    credential.secret,
                    regulus_vault::CredentialSecret::Password(_)
                )
        };
        let selected = self
            .named_credential_id
            .and_then(|id| credentials.get(&id))
            .filter(|credential| compatible(credential));
        let label = |credential: &regulus_vault::NamedCredential| {
            format!(
                "{} ({} · {})",
                credential.name,
                credential.username,
                credential.secret.kind()
            )
        };
        ui.weak("Credencial");
        egui::ComboBox::from_id_salt("named-credential")
            .width(ui.available_width())
            .truncate()
            .selected_text(selected.map_or_else(
                || {
                    if self.named_credential_id.is_some() {
                        "Credencial indisponível".to_owned()
                    } else {
                        "Selecione uma credencial".to_owned()
                    }
                },
                label,
            ))
            .show_ui(ui, |ui| {
                for (&id, credential) in credentials {
                    if compatible(credential) {
                        ui.selectable_value(
                            &mut self.named_credential_id,
                            Some(id),
                            label(credential),
                        );
                    }
                }
            });
        if self
            .named_credential_id
            .and_then(|id| credentials.get(&id))
            .is_some_and(|credential| !compatible(credential))
        {
            return Err(crate::credentials::RDP_KEY_ERROR);
        }
        if !credentials.values().any(compatible) {
            return Err("Crie uma credencial em Cofre → Credenciais.");
        }
        Ok(self
            .named_credential_id
            .filter(|id| credentials.contains_key(id))
            .map(|id| crate::credentials::used_by(entries, id).len()))
    }

    fn show_jump_hosts(&mut self, ui: &mut egui::Ui, entries: &[Entry], vault: Option<&Vault>) {
        ui.strong("Saltos SSH (ProxyJump)");
        ui.weak("O primeiro salto é conectado antes dos demais. Cada host usa sua própria autenticação.");
        let mut choices = Vec::new();
        saved_ssh(entries, &mut choices);
        let mut swap = None;
        let mut remove = None;
        for (index, id) in self.jump_hosts.iter().enumerate() {
            let session = choices.iter().find(|session| session.id == *id);
            ui.push_id(index, |ui| {
                if let Some(session) = session
                    && let Ok(upstream) = resolve_jump_hosts(entries, session)
                {
                    for hop in upstream {
                        ui.weak(format!(
                            "{} (salto de {}) · {}",
                            hop.name,
                            session.name,
                            crate::credentials::session_origin(vault, hop, entries),
                        ));
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    let name =
                        session.map_or("Host SSH indisponível", |session| session.name.as_str());
                    ui.label(format!("{}. {name}", index + 1));
                    if let Some(session) = session {
                        ui.weak(crate::credentials::session_origin(vault, session, entries));
                    }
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
        ui.weak(format!(
            "Destino: {} · {}",
            self.name,
            self.credential_origin(entries, vault)
        ));
        if let Some(index) = remove {
            self.jump_hosts.remove(index);
            self.jump_error = false;
        } else if let Some((a, b)) = swap {
            self.jump_hosts.swap(a, b);
            self.jump_error = false;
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
                    let Some(address) = session.target.connection() else {
                        continue;
                    };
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
        if add.is_some() {
            self.jump_error = false;
        }
    }

    fn show_tunnels(&mut self, ui: &mut egui::Ui, entries: &[Entry], vault: Option<&Vault>) {
        ui.strong("Túneis SSH");
        ui.weak(format!(
            "Os túneis usam a autenticação desta sessão ({})",
            self.credential_origin(entries, vault),
        ));
        ui.weak("Escuta em 127.0.0.1. Para -R, o servidor SSH precisa manter GatewayPorts desativado ou em clientspecified.");
        let mut remove = None;
        for (index, tunnel) in self.tunnels.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                let validation = self
                    .show_validation
                    .then(|| tunnel.validate().err())
                    .flatten();
                ui.horizontal_wrapped(|ui| {
                    let label = match tunnel.kind {
                        SshTunnelKind::Local { .. } => "-L · Local",
                        SshTunnelKind::Remote { .. } => "-R · Remoto",
                        SshTunnelKind::Dynamic => "-D · SOCKS5",
                    };
                    ui.strong(label);
                    ui.label("Porta de escuta");
                    let invalid = validation.is_some() && tunnel.listen_port == 0;
                    invalid_input_style(ui, invalid, |ui| {
                        ui.add(egui::DragValue::new(&mut tunnel.listen_port).range(1..=u16::MAX));
                    });
                    if ui.button("Remover").clicked() {
                        remove = Some(index);
                    }
                });
                if let SshTunnelKind::Local { host, port } | SshTunnelKind::Remote { host, port } =
                    &mut tunnel.kind
                {
                    let width = ui.available_width();
                    ui.horizontal_wrapped(|ui| {
                        let invalid_host = validation.is_some()
                            && (host.is_empty()
                                || host.chars().any(|c| c.is_whitespace() || c.is_control()));
                        invalid_input_style(ui, invalid_host, |ui| {
                            text_field(ui, "Host de destino", host, (width * 0.65).max(1.0));
                        });
                        let invalid_port = validation.is_some() && *port == 0;
                        invalid_input_style(ui, invalid_port, |ui| {
                            ui.vertical(|ui| {
                                ui.weak("Porta de destino");
                                ui.add(egui::DragValue::new(port).range(1..=u16::MAX));
                            });
                        });
                    });
                }
                if let Some(message) = validation {
                    ui.colored_label(ui.visuals().error_fg_color, message);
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

    fn show_auth_method(&mut self, ui: &mut egui::Ui, width: f32) -> egui::Response {
        let mut method = if self.inherit_credential {
            Some(Auth::Inherited)
        } else {
            (!self.use_named_credential).then_some(if self.protocol == Protocol::Ssh {
                self.auth
            } else {
                Auth::Password
            })
        };
        let original = method;
        ui.weak("Método");
        let response = egui::ComboBox::from_id_salt("auth-method")
            .width(width)
            .truncate()
            .selected_text(auth_method_label(method))
            .show_ui(ui, |ui| {
                let methods: &[_] = if self.protocol == Protocol::Ssh {
                    &[
                        Some(Auth::Password),
                        Some(Auth::Key),
                        Some(Auth::Agent),
                        None,
                        Some(Auth::Inherited),
                    ]
                } else {
                    &[Some(Auth::Password), None, Some(Auth::Inherited)]
                };
                for &option in methods {
                    ui.selectable_value(&mut method, option, auth_method_label(option));
                }
            })
            .response;
        if method != original {
            self.inherit_credential = method == Some(Auth::Inherited);
            self.use_named_credential = method.is_none() || self.inherit_credential;
            if self.protocol == Protocol::Ssh
                && let Some(auth) = method.filter(|auth| *auth != Auth::Inherited)
            {
                self.auth = auth;
            }
        }
        response
    }

    fn credential_id(&self, entries: &[Entry]) -> Option<Uuid> {
        if self.inherit_credential {
            crate::credentials::inherited(entries, self.parent)
                .ok()
                .map(|(id, _)| id)
        } else {
            self.named_credential_id
        }
    }

    fn credential_origin(&self, entries: &[Entry], vault: Option<&Vault>) -> String {
        if self.inherit_credential {
            match self.inherited_origin(entries, vault) {
                Ok(origin) => format!("Herdada de: {origin}"),
                Err(error) => error,
            }
        } else {
            crate::credentials::origin(
                vault,
                self.named_credential_id
                    .filter(|_| self.use_named_credential),
            )
        }
    }

    fn inherited_origin(&self, entries: &[Entry], vault: Option<&Vault>) -> Result<String, String> {
        let (id, path) = crate::credentials::inherited(entries, self.parent)?;
        crate::credentials::lookup_for(vault, id, self.protocol == Protocol::Rdp)
            .map(|credential| format!("{path} → {}", credential.name))
            .map_err(|error| format!("{path} — {error}"))
    }

    fn accepts_password(&self) -> bool {
        self.protocol != Protocol::Wsl
            && !self.use_named_credential
            && (self.protocol == Protocol::Rdp || self.auth == Auth::Password)
    }

    fn validate_connection(&self) -> Result<ConnectionSettings, &'static str> {
        let host = self.host.trim();
        if self.name.trim().is_empty() || host.is_empty() {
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
        Ok(ConnectionSettings {
            host: host.into(),
            port,
            username: optional_field(&self.username).filter(|_| !self.use_named_credential),
        })
    }

    fn ssh_options(&self) -> Result<(u16, SshAuth), &'static str> {
        let keepalive = self
            .keepalive
            .trim()
            .parse()
            .map_err(|_| "Informe um keepalive entre 0 e 65535 segundos.")?;
        let auth = match self.auth {
            _ if self.use_named_credential => SshAuth::Password,
            Auth::Password | Auth::Inherited => SshAuth::Password,
            Auth::Agent => SshAuth::Agent,
            Auth::Key => {
                if self.key_path.trim().is_empty() {
                    return Err("Informe o caminho da chave.");
                }
                SshAuth::Key {
                    key_path: self.key_path.trim().into(),
                }
            }
        };
        Ok((keepalive, auth))
    }

    pub(super) fn session(&self) -> Result<Session, EditorError> {
        if self.protocol == Protocol::Wsl {
            return self.wsl_session();
        }
        let named_credential_id = if self.use_named_credential && !self.inherit_credential {
            Some(
                self.named_credential_id
                    .ok_or_else(|| EditorError::general("Selecione uma credencial."))?,
            )
        } else {
            None
        };
        let connection = self.validate_connection().map_err(EditorError::general)?;
        if self.protocol == Protocol::Ssh {
            for tunnel in &self.tunnels {
                tunnel.validate().map_err(|message| EditorError {
                    tab: EditorTab::Tunnels,
                    message,
                })?;
            }
        }
        let target = match self.protocol {
            Protocol::Ssh => {
                let (keepalive_seconds, auth) = self.ssh_options().map_err(EditorError::general)?;
                SessionTarget::Ssh(SshSettings {
                    connection,
                    jump_hosts: self.jump_hosts.clone(),
                    tunnels: self.tunnels.clone(),
                    keepalive_seconds,
                    startup_command: optional_field(&self.startup_command),
                    auth,
                })
            }
            Protocol::Rdp => SessionTarget::Rdp(RdpSettings {
                connection,
                domain: optional_field(&self.domain),
            }),
            Protocol::Wsl => unreachable!(),
        };
        let retains_credential = if self.original_ssh_key {
            self.protocol == Protocol::Ssh && self.auth == Auth::Key
        } else {
            self.accepts_password()
        };
        Ok(Session {
            id: self.existing.unwrap_or_else(Uuid::new_v4),
            name: self.name.trim().into(),
            credential_id: if retains_credential
                && !self.forget_password
                && !self.use_named_credential
            {
                self.original_credential
            } else {
                None
            },
            named_credential_id,
            inherit_credential: self.inherit_credential,
            prompt_for_password: self.prompt_for_password
                && self.accepts_password()
                && self.password().is_none(),
            target,
        })
    }

    fn wsl_session(&self) -> Result<Session, EditorError> {
        #[cfg(not(windows))]
        return Err(EditorError::general(
            "Sessões WSL locais estão disponíveis apenas no Windows.",
        ));
        #[cfg(windows)]
        {
            if self.name.trim().is_empty() {
                return Err(EditorError::general("Preencha o nome da sessão."));
            }
            let settings = regulus_core::WslSettings {
                distro: self.wsl_distro.clone(),
                username: optional_field(&self.wsl_user),
                directory: optional_field(&self.wsl_directory),
            };
            crate::wsl::arguments(&settings, self.wsl_distros.installed())
                .map_err(EditorError::general)?;
            Ok(Session {
                id: self.existing.unwrap_or_else(Uuid::new_v4),
                name: self.name.trim().into(),
                credential_id: None,
                named_credential_id: None,
                inherit_credential: false,
                prompt_for_password: false,
                target: SessionTarget::Wsl(settings),
            })
        }
    }

    pub fn password(&self) -> Option<&Zeroizing<String>> {
        (self.accepts_password() && !self.forget_password && !self.password.is_empty())
            .then_some(&self.password)
    }
}

#[cfg(any(windows, test))]
fn wsl_connection_fields(
    ui: &mut egui::Ui,
    name: &mut String,
    distro: &mut String,
    user: &mut String,
    directory: &mut String,
    result: Option<Result<&[String], &str>>,
) -> bool {
    let columns = ui.available_width() - ui.spacing().item_spacing.x;
    let wide = columns * 0.67;
    let narrow = columns - wide;
    ui.strong("Sessão local");
    ui.horizontal_top(|ui| {
        text_field(ui, "Nome", name, wide);
        text_field(ui, "Usuário", user, narrow);
    });
    let refresh = ui
        .horizontal_top(|ui| {
            let refresh = ui
                .vertical(|ui| {
                    ui.set_width(wide);
                    wsl_distro_picker(ui, distro, result)
                })
                .inner;
            text_field(ui, "Diretório inicial", directory, narrow);
            refresh
        })
        .inner;
    ui.weak("Em branco, usa o usuário e o diretório padrão da distribuição.");
    refresh
}

#[cfg(any(windows, test))]
fn wsl_distro_picker(
    ui: &mut egui::Ui,
    distro: &mut String,
    result: Option<Result<&[String], &str>>,
) -> bool {
    let distros = result.and_then(Result::ok).unwrap_or_default();
    if matches!(result, Some(Ok(_))) && !distros.contains(distro) {
        distro.clear();
    }
    ui.weak("Distribuição instalada");
    let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    let refresh = ui
        .allocate_ui_with_layout(
            row,
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let refresh =
                    ui.add_enabled(result.is_some(), egui::Button::new("Atualizar lista"));
                ui.add_enabled_ui(!distros.is_empty(), |ui| {
                    egui::ComboBox::from_id_salt("wsl-distro")
                        .width(ui.available_width())
                        .truncate()
                        .selected_text(if distro.is_empty() {
                            "Selecionar distribuição…"
                        } else {
                            distro.as_str()
                        })
                        .show_ui(ui, |ui| {
                            for installed in distros {
                                ui.selectable_value(distro, installed.clone(), installed);
                            }
                        });
                });
                refresh.clicked()
            },
        )
        .inner;
    match result {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Listando distribuições WSL…");
            });
        }
        Some(Ok([])) => {
            ui.weak("Nenhuma distribuição WSL instalada.");
        }
        Some(Err(error)) => {
            ui.weak(error);
        }
        Some(Ok(_)) => {}
    }
    refresh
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
            [width, ui.spacing().interact_size.y],
            design::input(egui::TextEdit::singleline(value))
                .min_size(egui::vec2(0.0, ui.spacing().interact_size.y))
                .margin(egui::Margin::symmetric(11, 4)),
        );
    });
}

fn invalid_input_style(ui: &mut egui::Ui, invalid: bool, show: impl FnOnce(&mut egui::Ui)) {
    ui.scope(|ui| {
        if invalid {
            let visuals = ui.visuals_mut();
            let error = visuals.error_fg_color;
            visuals.override_text_color = Some(error);
            let stroke = egui::Stroke::new(1.0_f32, error);
            visuals.widgets.inactive.bg_stroke = stroke;
            visuals.widgets.hovered.bg_stroke = stroke;
            visuals.selection.stroke = stroke;
        }
        show(ui);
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
    fn protocol_segments_match_field_height_and_mark_only_the_active_choice() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut segments = Vec::new();
        for &(choice, label, _) in PROTOCOL_CHOICES {
            let mut selected = choice;
            let mut selection_fill = egui::Color32::TRANSPARENT;
            let mut field_fill = egui::Color32::TRANSPARENT;
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    selection_fill = ui.visuals().selection.bg_fill;
                    field_fill = ui.visuals().text_edit_bg_color();
                    protocol_selector(ui, &mut selected);
                    ui.spacing_mut().interact_size.y = HOST_FIELD_HEIGHT;
                    text_field(ui, "Host", &mut String::new(), 240.0);
                });
            });
            let rect_with_fill = |fill| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.fill == fill => Some(rect.rect),
                        _ => None,
                    })
                    .expect("control background")
            };
            let segment = rect_with_fill(selection_fill);
            assert_eq!(segment.height(), rect_with_fill(field_fill).height());
            let marked: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == icons::CHECK_CIRCLE => {
                        Some(text.visual_bounding_rect())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(marked.len(), 1);
            assert!(
                segment.contains_rect(marked[0]),
                "missing marker on {label}"
            );
            segments.push(segment);
        }
        for pair in segments.windows(2) {
            assert_eq!(pair[0].width(), pair[1].width());
            assert_eq!(pair[0].top(), pair[1].top());
            assert_eq!(pair[1].left() - pair[0].right(), 4.0);
        }
    }

    #[test]
    fn wsl_connection_fields_fit_two_columns_without_scrolling() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let installed = ["Ubuntu".to_owned()];
        for result in [
            None,
            Some(Ok(installed.as_slice())),
            Some(Ok(&[][..])),
            Some(Err("WSL indisponível")),
        ] {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui(egui::vec2(558.0, 320.0), |ui| {
                            let body = egui::ScrollArea::vertical()
                                .max_height(320.0)
                                .min_scrolled_height(0.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    ui.spacing_mut().interact_size.y = HOST_FIELD_HEIGHT;
                                    wsl_connection_fields(
                                        ui,
                                        &mut "Local QA".into(),
                                        &mut "Ubuntu".into(),
                                        &mut "operacoes".into(),
                                        &mut "/home/operacoes".into(),
                                        result,
                                    );
                                });
                            assert!(
                                body.content_size.y <= 320.0,
                                "WSL form needs scrolling: {body_size:?}",
                                body_size = body.content_size,
                            );
                            assert!(body.content_size.x <= 559.0, "{:?}", body.content_size);
                        });
                    });
                },
            );
            let visible = |label| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => {
                            let rect = text.galley.rect.translate(text.pos.to_vec2());
                            shape.clip_rect.contains_rect(rect).then_some(rect)
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("hidden: {label}"))
            };
            let name = visible("Nome");
            let user = visible("Usuário");
            let distro = visible("Distribuição instalada");
            let directory = visible("Diretório inicial");
            for (left, right) in [(name, user), (distro, directory)] {
                assert!(left.right() < right.left());
                assert!((left.top() - right.top()).abs() < 1.0);
            }
            assert!(distro.top() > name.top());
            visible("operacoes");
            visible("/home/operacoes");
            visible("Atualizar lista");
        }
    }

    #[test]
    fn wsl_picker_keeps_refresh_visible_and_preserves_installed_selection() {
        let ctx = egui::Context::default();
        let mut selected = "Ubuntu".to_owned();
        let installed = ["Debian".to_owned(), selected.clone()];
        for (result, expected) in [
            (Some(Ok(installed.as_slice())), "Ubuntu"),
            (None, "Ubuntu"),
            (Some(Err("WSL indisponível")), "Ubuntu"),
            (Some(Ok(installed.as_slice())), "Ubuntu"),
            (Some(Ok(&installed[..1])), ""),
            (Some(Ok(&[][..])), ""),
        ] {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(!wsl_distro_picker(ui, &mut selected, result));
                });
            });
            assert_eq!(selected, expected);
            let position = |label: &str| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {label}"))
            };
            let combo = position(if expected.is_empty() {
                "Selecionar distribuição…"
            } else {
                expected
            });
            let refresh = position("Atualizar lista");
            assert!(refresh.x > combo.x);
            assert!((refresh.y - combo.y).abs() < 1.0);
        }
    }

    #[test]
    fn startup_command_is_optional_and_only_saved_for_ssh() {
        let mut editor = SessionEditor::new(None, None);
        editor.name = "Web 01".into();
        editor.host = "example.test".into();
        let SessionTarget::Ssh(settings) = editor.session().unwrap().target else {
            panic!("expected SSH");
        };
        assert_eq!(settings.startup_command, None);

        editor.startup_command = "  tmux attach || tmux  ".into();
        let session = editor.session().unwrap();
        assert_eq!(
            SessionEditor::new(None, Some(&session)).startup_command,
            "tmux attach || tmux"
        );
        editor.protocol = Protocol::Rdp;
        assert!(matches!(
            editor.session().unwrap().target,
            SessionTarget::Rdp(_)
        ));
    }

    #[test]
    fn correcting_a_tunnel_field_keeps_keyboard_focus() {
        let ctx = egui::Context::default();
        let mut host = String::new();
        let mut focused_id = None;
        for invalid in [true, false] {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    invalid_input_style(ui, invalid, |ui| {
                        let response = ui.text_edit_singleline(&mut host);
                        if invalid {
                            response.request_focus();
                            focused_id = Some(response.id);
                        } else {
                            assert_eq!(Some(response.id), focused_id);
                            assert!(response.has_focus());
                        }
                    });
                });
            });
            host.push('a');
        }
    }

    #[test]
    fn tunnel_validation_selects_and_marks_its_tab_until_corrected() {
        let mut editor = SessionEditor::new(None, None);
        editor.name = "Web 01".into();
        editor.host = "example.test".into();
        editor.jump_hosts = vec![Uuid::new_v4(), Uuid::new_v4()];
        assert_eq!(editor.tabs()[2].1, "Túneis");
        editor.tunnels.push(SshTunnel {
            listen_port: 8443,
            kind: SshTunnelKind::Remote {
                host: String::new(),
                port: 443,
            },
        });
        assert_eq!(editor.tabs()[1].1, "Jump hosts (2)");
        assert_eq!(editor.tabs()[2].1, "Túneis (1)");

        let error = editor.session().unwrap_err();
        editor.show_session_error(&error);
        assert_eq!(editor.tab, EditorTab::Tunnels);
        assert!(editor.tab_has_error(EditorTab::Tunnels));
        assert!(!editor.tab_has_error(EditorTab::General));

        let SshTunnelKind::Remote { host, .. } = &mut editor.tunnels[0].kind else {
            unreachable!()
        };
        *host = "127.0.0.1".into();
        assert!(!editor.tab_has_error(EditorTab::Tunnels));
        assert!(editor.session().is_ok());

        editor.tab = EditorTab::JumpHosts;
        editor.port = "0".into();
        let error = editor.session().unwrap_err();
        editor.show_session_error(&error);
        assert_eq!(editor.tab, EditorTab::General);
        assert!(editor.tab_has_error(EditorTab::General));
    }

    #[test]
    fn authentication_menu_selects_a_key_without_closing_the_modal() {
        let ctx = egui::Context::default();
        let modal_id = egui::Id::new("session_action");
        let mut editor = SessionEditor::new(None, None);
        let mut frame = |events| {
            let mut trigger = egui::Pos2::ZERO;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    let modal = design::modal_with_popups(ctx, modal_id)
                        .show(ctx, |ui| editor.show_auth_method(ui, 176.0));
                    ctx.move_to_top(modal.response.layer_id);
                    assert!(!modal.should_close());
                    trigger = modal.inner.rect.center();
                },
            );
            let key = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "Chave SSH" => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            });
            (trigger, key)
        };
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };
        frame(vec![]);
        let (trigger, _) = frame(vec![]);
        frame(click(trigger));
        let (_, key) = frame(vec![]);
        frame(click(key.expect("Chave SSH appears in the open menu")));
        assert!(editor.auth == Auth::Key);
    }

    #[test]
    fn inherited_origin_is_displayed_beside_the_authentication_method() {
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("master").unwrap();
        let credential = Uuid::new_v4();
        vault
            .set_named_credential(
                credential,
                regulus_vault::NamedCredential {
                    name: "prod-root".into(),
                    username: "root".into(),
                    domain: None,
                    secret: regulus_vault::CredentialSecret::Password(Zeroizing::new(
                        "demo".into(),
                    )),
                },
            )
            .unwrap();
        let folder = Uuid::new_v4();
        let entries = [Entry::Folder(regulus_core::Folder {
            id: folder,
            name: "Produção".into(),
            entries: Vec::new(),
            default_credential_id: Some(credential),
        })];
        for protocol in [Protocol::Ssh, Protocol::Rdp] {
            let mut editor = SessionEditor::new(Some(folder), None);
            editor.protocol = protocol;
            editor.inherit_credential = true;
            editor.use_named_credential = true;
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_width(520.0);
                    editor.show_general(ui, &entries, Some(&vault));
                });
            });
            let position = |label: &str| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {label}"))
            };
            let method = position("Método");
            let origin = position("Origem da credencial");
            assert!(origin.x > method.x);
            assert!((origin.y - method.y).abs() < 1.0);
            position("Produção → prod-root");
        }
    }

    #[test]
    fn renaming_legacy_ssh_key_session_keeps_its_vault_reference() {
        let credential_id = Uuid::new_v4();
        let session = Session {
            id: Uuid::new_v4(),
            name: "Original".into(),
            credential_id: Some(credential_id),
            named_credential_id: None,
            inherit_credential: false,
            prompt_for_password: false,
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
                startup_command: None,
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
