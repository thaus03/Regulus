use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use eframe::egui;
use regulus_core::{Entry, RdpSettings, Session, SessionTarget, Uuid};
use regulus_rdp::{
    ClipboardShortcut, Command, Connection, Event, MouseButton, MousePosition, Operation,
    PasteModifiers, RdpClient, Size, Trust, WheelRotations,
};
use regulus_vault::Vault;
use zeroize::Zeroizing;

#[cfg(windows)]
use crate::rdp_native_keyboard;
use crate::{
    design::{self, ConnectionStatus, TabAction},
    rdp_input::Keyboard,
    rdp_layout::ClientKeyboard,
    secret_input::password_field,
    sessions,
};

#[derive(Default)]
pub struct RdpTabs {
    client: Option<RdpClient>,
    tabs: Vec<Tab>,
    active: Option<Uuid>,
    rename: Option<(Uuid, String)>,
    system_client_confirmation: Option<RdpSettings>,
    portable_dir: Option<PathBuf>,
    #[cfg(windows)]
    native_window: windows_sys::Win32::Foundation::HWND,
}

struct Certificate {
    endpoint: String,
    fingerprint: String,
    reply: tokio::sync::oneshot::Sender<Trust>,
}

struct TabInput<'a> {
    compact: bool,
    allowed: bool,
    system_client_confirmation: &'a mut Option<RdpSettings>,
    #[cfg(windows)]
    native_window: windows_sys::Win32::Foundation::HWND,
}

struct PasswordPrompt {
    secret: Zeroizing<String>,
    resize: bool,
    closed_connection: Option<Connection>,
}

struct Tab {
    id: Uuid,
    session: Session,
    alias: Option<String>,
    connection: Option<Connection>,
    certificate: Option<Certificate>,
    password_prompt: Option<PasswordPrompt>,
    status: String,
    error_details: Option<String>,
    connected: bool,
    texture: Option<egui::TextureHandle>,
    frame_size: Option<Size>,
    size: Size,
    requested: Size,
    layout: Option<(Size, Instant)>,
    reconnect: bool,
    keyboard: Keyboard,
    #[cfg(windows)]
    native_keyboard: rdp_native_keyboard::Keyboard,
    client_keyboard: Option<ClientKeyboard>,
    #[cfg(any(windows, target_os = "linux"))]
    use_ime: bool,
    #[cfg(windows)]
    native_active: bool,
    input_active: bool,
    clipboard: Option<String>,
    clipboard_owner: ClipboardOwner,
}

#[derive(Default)]
enum ClipboardOwner {
    #[default]
    Local,
    Remote(Option<String>),
}

impl ClipboardOwner {
    fn remote_offer(
        has_formats: bool,
        snapshot: impl FnOnce() -> Result<Option<String>, arboard::Error>,
    ) -> Self {
        if has_formats {
            snapshot().map_or(Self::Local, Self::Remote)
        } else {
            Self::Local
        }
    }

    fn retains_remote(&mut self, current: Option<&str>) -> bool {
        if matches!(self, Self::Remote(snapshot) if snapshot.as_deref() == current) {
            return true;
        }
        *self = Self::Local;
        false
    }

    fn mirror(&mut self, current: Option<&str>, remote: &str) -> bool {
        if !self.retains_remote(current) {
            return false;
        }
        *self = Self::Remote(normalize_clipboard_text(remote));
        true
    }

    fn paste(&mut self, text: &str, modifiers: PasteModifiers) -> Command {
        if self.retains_remote(Some(text)) {
            Command::PasteRemote(modifiers)
        } else {
            Command::Paste(text.to_owned(), modifiers)
        }
    }
}

fn normalize_clipboard_text(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.replace("\r\n", "\n"))
}

fn local_clipboard_text() -> Result<Option<String>, arboard::Error> {
    match arboard::Clipboard::new()?.get_text() {
        Ok(text) => Ok(normalize_clipboard_text(&text)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(error) => Err(error),
    }
}

impl RdpTabs {
    pub fn new(portable_dir: Option<&Path>) -> Self {
        Self {
            portable_dir: portable_dir.map(Path::to_path_buf),
            ..Self::default()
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
        self.hide();
        let size = Size::new(1024, 768);
        let mut tab = Tab {
            id: Uuid::new_v4(),
            session,
            alias: None,
            connection: None,
            certificate: None,
            password_prompt: None,
            status: String::new(),
            error_details: None,
            connected: false,
            texture: None,
            frame_size: None,
            size,
            requested: size,
            layout: None,
            reconnect: false,
            keyboard: Keyboard::default(),
            #[cfg(windows)]
            native_keyboard: rdp_native_keyboard::Keyboard::default(),
            client_keyboard: None,
            #[cfg(any(windows, target_os = "linux"))]
            use_ime: false,
            #[cfg(windows)]
            native_active: false,
            input_active: false,
            clipboard: None,
            clipboard_owner: ClipboardOwner::default(),
        };
        let client = self.client.get_or_insert_with(|| RdpClient::new(dir));
        tab.start(ctx, client, entries, vault, false);
        self.active = Some(tab.id);
        self.tabs.push(tab);
    }

    pub fn hide(&mut self) {
        if let Some(tab) = self.tabs.iter_mut().find(|tab| Some(tab.id) == self.active) {
            tab.release_input();
        }
        self.active = None;
    }

    pub fn tab_ids(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.tabs.iter().map(|tab| tab.id)
    }

    pub fn active(&self) -> Option<Uuid> {
        self.active
    }

    pub fn select(&mut self, id: Uuid) {
        self.hide();
        self.active = Some(id);
    }

    pub fn blocks_shortcuts(&self) -> bool {
        self.has_modal() || self.tabs.iter().any(|tab| tab.input_active)
    }

    pub fn has_modal(&self) -> bool {
        self.rename.is_some()
            || self.system_client_confirmation.is_some()
            || self
                .tabs
                .iter()
                .any(|tab| tab.certificate.is_some() || tab.password_prompt.is_some())
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        for tab in &mut self.tabs {
            tab.poll(ctx);
        }
    }

    pub fn tab_specs(&self) -> impl Iterator<Item = design::TabSpec<'_>> {
        self.tabs.iter().map(|tab| tab.spec())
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
        let mut select = None;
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
                        terminal_export: false,
                    },
                );
                if clicked {
                    select = Some(tab.id);
                }
                if let Some(item) = item {
                    action = Some((tab.id, item));
                }
            });
        }
        if let Some(id) = select {
            self.select(id);
        }
        let (acted, focus) = action.map_or((false, false), |(id, item)| {
            self.tab_action(ui.ctx(), id, Some(item), entries, vault, dir)
        });
        (select.is_some() || acted, focus)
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
            if self.active == Some(id) {
                self.active = None;
            }
            return (false, false);
        }
        if item.is_none() || matches!(item, Some(TabAction::Focus)) {
            if item.is_none() || self.active != Some(id) {
                self.select(id);
            }
            return (true, item.is_some());
        }
        if let Some(item) = item {
            let tab = &mut self.tabs[index];
            match item {
                TabAction::Close | TabAction::Focus | TabAction::Export => {}
                TabAction::Rename => {
                    self.rename =
                        Some((id, tab.alias.as_ref().unwrap_or(&tab.session.name).clone()))
                }
                TabAction::Duplicate => {
                    if let Some(dir) = dir
                        && let Some((_, Entry::Session(session))) =
                            sessions::locate(entries, tab.session.id, None)
                        && matches!(session.target, SessionTarget::Rdp(_))
                    {
                        let session = session.clone();
                        self.hide();
                        self.open(ctx, session, entries, vault, dir);
                        return (true, false);
                    }
                }
                TabAction::Reconnect => {
                    if let Some(client) = &self.client {
                        match tab.refresh_session(entries) {
                            Ok(()) => {
                                tab.release_input();
                                tab.start(ctx, client, entries, vault, false);
                            }
                            Err(error) => tab.status = error,
                        }
                        self.select(id);
                        return (true, false);
                    }
                }
            }
        }
        (false, false)
    }

    pub fn workspace(
        &mut self,
        ui: &mut egui::Ui,
        entries: &[Entry],
        vault: Option<&Vault>,
        blocked: bool,
        compact: bool,
    ) -> bool {
        let allow_input = !blocked
            && self.rename.is_none()
            && self.system_client_confirmation.is_none()
            && !self
                .tabs
                .iter()
                .any(|tab| tab.certificate.is_some() || tab.password_prompt.is_some());
        let Some(tab) = self.tabs.iter_mut().find(|tab| Some(tab.id) == self.active) else {
            return false;
        };
        let Some(client) = self.client.as_ref() else {
            return false;
        };
        ui.push_id(tab.id, |ui| {
            tab.show(
                ui,
                client,
                entries,
                vault,
                TabInput {
                    compact,
                    allowed: allow_input,
                    system_client_confirmation: &mut self.system_client_confirmation,
                    #[cfg(windows)]
                    native_window: self.native_window,
                },
            );
            if allow_input {
                tab.mirror_clipboard(ui.ctx());
            }
        });
        true
    }

    #[cfg(windows)]
    pub fn set_native_window(&mut self, window: windows_sys::Win32::Foundation::HWND) {
        self.native_window = window;
    }

    pub fn open_system_client(
        &mut self,
        session: &Session,
        entries: &[Entry],
        vault: Option<&Vault>,
        error: &mut Option<String>,
    ) {
        if let Err(err) = system_client_settings(session, entries, vault).and_then(|settings| {
            request_system_client(&settings, &mut self.system_client_confirmation)
                .map_err(|error| error.to_string())
        }) {
            *error = Some(err);
        }
    }

    pub fn prompt(&mut self, ctx: &egui::Context, error: &mut Option<String>) -> bool {
        if self.system_client_confirmation.is_some() {
            if let Some(settings) = confirm_system_client(ctx, &mut self.system_client_confirmation)
                && let Err(err) =
                    regulus_rdp::launch_system_client(&settings, self.portable_dir.as_deref())
            {
                *error = Some(err.to_string());
            }
            return true;
        }
        if let Some((id, draft)) = &mut self.rename {
            if let Some(save) = design::rename_tab(ctx, *id, draft) {
                if save && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == *id) {
                    tab.alias = Some(draft.trim().to_owned());
                }
                self.rename = None;
            }
            return true;
        }
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.password_prompt.is_some())
        {
            let secret = &mut tab.password_prompt.as_mut().unwrap().secret;
            let modal =
                design::modal(ctx, egui::Id::new(("rdp-password", tab.id))).show(ctx, |ui| {
                    ui.heading("Senha RDP");
                    ui.label(&tab.session.name);
                    password_field(ui, secret, "Não será gravada");
                    ui.horizontal(|ui| {
                        if ui.button("Cancelar").clicked() {
                            Some(false)
                        } else if ui
                            .add_enabled(!secret.is_empty(), egui::Button::new("Conectar"))
                            .clicked()
                        {
                            Some(true)
                        } else {
                            None
                        }
                    })
                    .inner
                });
            if let Some(connect) = modal
                .inner
                .or_else(|| modal.should_close().then_some(false))
            {
                let prompt = tab.password_prompt.take().unwrap();
                if connect && let Some(client) = &self.client {
                    let previous = tab.reset_for_connection().or(prompt.closed_connection);
                    tab.connect_with_password(
                        ctx,
                        client,
                        settings(&tab.session).clone(),
                        prompt.secret,
                        previous.as_ref().filter(|_| prompt.resize),
                    );
                } else if tab.connected {
                    tab.status = "Conectado".into();
                } else {
                    tab.status = "Conexão cancelada.".into();
                }
            }
            return true;
        }
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.certificate.is_some()) else {
            return false;
        };
        let cert = tab.certificate.as_ref().unwrap();
        let choice = egui::Modal::new(egui::Id::new(("rdp-certificate", tab.id))).show(ctx, |ui| {
            ui.heading("Certificado RDP desconhecido");
            ui.label(&cert.endpoint);
            ui.label("Compare o fingerprint SHA-256 com uma fonte confiável:");
            ui.monospace(&cert.fingerprint);
            ui.horizontal(|ui| {
                if ui.button("Aceitar uma vez").clicked() {
                    Some(Some(Trust::Once))
                } else if ui.button("Aceitar sempre").clicked() {
                    Some(Some(Trust::Always))
                } else if ui.button("Cancelar").clicked() {
                    Some(None)
                } else {
                    None
                }
            })
            .inner
        });
        let dismissed = choice.should_close();
        if let Some(decision) = choice.inner.or(dismissed.then_some(None))
            && let Some(cert) = tab.certificate.take()
            && let Some(trust) = decision
        {
            let _ = cert.reply.send(trust);
        }
        true
    }
}

fn request_system_client(
    settings: &RdpSettings,
    confirmation: &mut Option<RdpSettings>,
) -> Result<(), regulus_rdp::RdpError> {
    if cfg!(windows) {
        *confirmation = Some(settings.clone());
        Ok(())
    } else {
        regulus_rdp::launch_system_client(settings, None)
    }
}

fn confirm_system_client(
    ctx: &egui::Context,
    confirmation: &mut Option<RdpSettings>,
) -> Option<RdpSettings> {
    let modal = design::modal(ctx, egui::Id::new("rdp-system-client")).show(ctx, |ui| {
        ui.set_width(ctx.content_rect().width().min(412.0) - 32.0);
        ui.heading("Abrir no cliente do sistema?");
        ui.label("O cliente do sistema (mstsc) pode conectar sem NLA/CredSSP e não segue a política de segurança do Regulus.");
        ui.separator();
        let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let open = ui.add(design::primary(ui, "Abrir mesmo assim")).clicked();
            let cancel = ui.button("Cancelar").clicked();
            (open, cancel)
        })
        .inner
    });
    if modal.inner.1 || modal.should_close() {
        *confirmation = None;
        None
    } else if modal.inner.0 {
        confirmation.take()
    } else {
        None
    }
}

fn settings(session: &Session) -> &RdpSettings {
    let SessionTarget::Rdp(settings) = &session.target else {
        unreachable!("RDP tab")
    };
    settings
}

fn effective_settings(
    session: &Session,
    entries: &[Entry],
    vault: Option<&Vault>,
) -> Result<RdpSettings, String> {
    let mut settings = settings(session).clone();
    if let Some((id, _)) = crate::credentials::reference(session, entries)? {
        let credential = crate::credentials::rdp_credential(vault, id)?;
        settings.connection.username = Some(credential.username.clone());
        if settings.domain.is_none() {
            settings.domain.clone_from(&credential.domain);
        }
    }
    Ok(settings)
}

fn system_client_settings(
    session: &Session,
    entries: &[Entry],
    vault: Option<&Vault>,
) -> Result<RdpSettings, String> {
    if (session.named_credential_id.is_some() || session.inherit_credential)
        && !vault.is_some_and(Vault::is_unlocked)
    {
        let mut settings = settings(session).clone();
        settings.connection.username = None;
        Ok(settings)
    } else {
        effective_settings(session, entries, vault)
    }
}

fn password(
    session: &Session,
    entries: &[Entry],
    vault: Option<&Vault>,
) -> Result<Zeroizing<String>, String> {
    if let Some((id, _)) = crate::credentials::reference(session, entries)? {
        return match &crate::credentials::rdp_credential(vault, id)?.secret {
            regulus_vault::CredentialSecret::Password(password) => Ok(password.clone()),
            _ => Err(crate::credentials::RDP_KEY_ERROR.into()),
        };
    }
    let id = session
        .credential_id
        .ok_or("Salve uma senha no cofre para esta sessão RDP.")?;
    let vault = vault
        .filter(|vault| vault.is_unlocked())
        .ok_or("Desbloqueie o cofre para usar a senha da sessão RDP.")?;
    let password = vault
        .get_password(id)
        .map_err(|error| error.to_string())?
        .ok_or("A senha da sessão RDP não foi encontrada no cofre.")?;
    Ok(Zeroizing::new(password.to_owned()))
}

impl Tab {
    fn spec(&self) -> design::TabSpec<'_> {
        design::TabSpec {
            id: self.id,
            icon: design::icons::MONITOR,
            name: self.alias.as_deref().unwrap_or(&self.session.name),
            status: if self.connected {
                ConnectionStatus::Connected
            } else if self.connection.is_some() {
                ConnectionStatus::Connecting
            } else {
                ConnectionStatus::Disconnected
            },
            detail: &self.status,
            flash: false,
        }
    }

    fn refresh_session(&mut self, entries: &[Entry]) -> Result<(), String> {
        match sessions::locate(entries, self.session.id, None) {
            Some((_, Entry::Session(session)))
                if matches!(session.target, SessionTarget::Rdp(_)) =>
            {
                self.session = session.clone();
                Ok(())
            }
            _ => Err("A sessão RDP não está mais disponível.".into()),
        }
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        client: &RdpClient,
        entries: &[Entry],
        vault: Option<&Vault>,
        resize_reconnect: bool,
    ) {
        if !self.session.inherit_credential
            && self.session.named_credential_id.is_none()
            && self.session.prompt_for_password
        {
            self.status = "Aguardando senha…".into();
            self.reconnect = false;
            self.requested = self.size;
            self.password_prompt = Some(PasswordPrompt {
                secret: Zeroizing::default(),
                resize: resize_reconnect,
                closed_connection: None,
            });
            return;
        }
        let previous = self.reset_for_connection();
        match effective_settings(&self.session, entries, vault)
            .and_then(|settings| Ok((settings, password(&self.session, entries, vault)?)))
        {
            Ok((settings, password)) => self.connect_with_password(
                ctx,
                client,
                settings,
                password,
                previous.as_ref().filter(|_| resize_reconnect),
            ),
            Err(error) => self.status = error,
        }
    }

    fn reset_for_connection(&mut self) -> Option<Connection> {
        let previous = self.connection.take();
        if self.input_active
            && let Some(connection) = &previous
        {
            connection.send(Command::ReleaseInput);
        }
        self.release_input();
        self.certificate = None;
        self.password_prompt = None;
        self.texture = None;
        self.frame_size = None;
        self.connected = false;
        self.reconnect = false;
        self.clipboard = None;
        self.clipboard_owner = ClipboardOwner::Local;
        self.keyboard.reset();
        self.client_keyboard = Some(ClientKeyboard::detect());
        self.input_active = false;
        self.requested = self.size;
        self.status = "Conectando…".into();
        self.error_details = None;
        previous
    }

    fn connect_with_password(
        &mut self,
        ctx: &egui::Context,
        client: &RdpClient,
        settings: RdpSettings,
        password: Zeroizing<String>,
        previous: Option<&Connection>,
    ) {
        let ctx = ctx.clone();
        self.status = "Conectando…".into();
        match client.connect(
            settings,
            password,
            self.size,
            self.client_keyboard.as_ref().unwrap().layout,
            previous,
            move || ctx.request_repaint(),
        ) {
            Ok(connection) => self.connection = Some(connection),
            Err(_) => self.status = "Não foi possível iniciar a sessão RDP.".into(),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(connection) = &mut self.connection else {
            return;
        };
        let mut closed = false;
        while let Ok(event) = connection.events.try_recv() {
            match event {
                Event::Certificate {
                    endpoint,
                    fingerprint,
                    reply,
                } => {
                    self.certificate = Some(Certificate {
                        endpoint,
                        fingerprint,
                        reply,
                    });
                    self.status = "Aguardando confirmação do certificado…".into();
                }
                Event::Connected => {
                    self.connected = true;
                    self.status = "Conectado".into();
                }
                Event::ResizeUnsupported => self.reconnect = true,
                Event::ClipboardOffered { has_formats } => {
                    self.clipboard = None;
                    self.clipboard_owner =
                        ClipboardOwner::remote_offer(has_formats, local_clipboard_text);
                }
                Event::Clipboard(text) => self.clipboard = Some(text),
                Event::ClipboardUnavailable(reason) => self.status = reason.into(),
                Event::Closed(error) => {
                    self.error_details = error
                        .as_ref()
                        .and_then(regulus_rdp::RdpError::details)
                        .map(str::to_owned);
                    self.status = error
                        .map_or_else(|| "Sessão RDP encerrada.".into(), |error| error.to_string());
                    closed = true;
                }
            }
        }
        if closed {
            let previous = self.connection.take();
            if let Some(prompt) = self.password_prompt.as_mut().filter(|prompt| prompt.resize) {
                prompt.closed_connection = previous;
            }
            self.connected = false;
            self.certificate = None;
            self.reconnect = false;
            self.texture = None;
            self.frame_size = None;
        } else if connection.frames.has_changed().unwrap_or(false)
            && let Some(frame) = connection.frames.borrow_and_update().as_ref()
        {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [usize::from(frame.width), usize::from(frame.height)],
                &frame.rgba,
            );
            self.frame_size = Some(Size {
                width: frame.width,
                height: frame.height,
            });
            if let Some(texture) = &mut self.texture {
                texture.set(image, egui::TextureOptions::LINEAR);
            } else {
                self.texture = Some(ctx.load_texture(
                    format!("rdp-{}", self.id),
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
    }

    fn send(&mut self, command: Command) {
        if let Some(connection) = &self.connection
            && !connection.send(command)
        {
            self.connection = None;
            self.connected = false;
            self.status = "A fila de entrada RDP foi interrompida. Reconecte a sessão.".into();
        }
    }

    fn release_input(&mut self) {
        #[cfg(windows)]
        {
            self.native_keyboard.disable();
            self.native_active = false;
        }
        self.release_remote_input();
    }

    fn release_remote_input(&mut self) {
        if self.input_active {
            self.send(Command::ReleaseInput);
            self.keyboard.reset();
            self.input_active = false;
        }
    }

    fn mirror_clipboard(&mut self, ctx: &egui::Context) {
        if let Some(text) = self.clipboard.take()
            && let Ok(current) = local_clipboard_text()
            && self.clipboard_owner.mirror(current.as_deref(), &text)
        {
            ctx.copy_text(text);
        }
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        client: &RdpClient,
        entries: &[Entry],
        vault: Option<&Vault>,
        TabInput {
            compact,
            allowed: allow_input,
            system_client_confirmation,
            #[cfg(windows)]
            native_window,
        }: TabInput<'_>,
    ) {
        let mut fallback = false;
        let mut restart = false;
        let mut share_clipboard = false;
        let mut toolbar_key_activation = false;
        #[cfg(any(windows, target_os = "linux"))]
        let mut focus_canvas = false;
        #[cfg(not(any(windows, target_os = "linux")))]
        let focus_canvas = false;
        if !compact || !self.connected {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                if let Some(details) = &self.error_details {
                    ui.label("Detalhes").on_hover_text(details);
                }
                if self.connection.is_none() {
                    restart = ui
                        .add_enabled(allow_input, egui::Button::new("Reconectar"))
                        .clicked();
                    crate::server_monitor::monitor_button(ui, &self.session, allow_input);
                }
                fallback = ui.button("Abrir no cliente do sistema").clicked();
                if self.connected && allow_input {
                    let share = ui.button("Enviar área de transferência");
                    share_clipboard = share.clicked();
                    toolbar_key_activation = share_clipboard && activated_without_pointer(&share);
                    #[cfg(any(windows, target_os = "linux"))]
                    {
                        let ime = ui.checkbox(&mut self.use_ime, "IME local");
                        #[cfg(windows)]
                        let ime = ime.on_hover_text(self.native_keyboard.diagnostic());
                        focus_canvas = ime.changed();
                        toolbar_key_activation |= focus_canvas && activated_without_pointer(&ime);
                    }
                }
            });
        }
        if fallback {
            let result = match sessions::locate(entries, self.session.id, None) {
                Some((_, Entry::Session(session)))
                    if matches!(session.target, SessionTarget::Rdp(_)) =>
                {
                    system_client_settings(session, entries, vault).and_then(|settings| {
                        request_system_client(&settings, system_client_confirmation)
                            .map_err(|error| error.to_string())
                    })
                }
                _ => Err("A sessão RDP não está mais disponível.".into()),
            };
            if let Err(error) = result {
                self.status = error;
            }
        }
        let allow_input = allow_input && system_client_confirmation.is_none();
        if share_clipboard {
            match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                Ok(text) => {
                    self.clipboard = None;
                    self.clipboard_owner = ClipboardOwner::Local;
                    self.send(Command::Clipboard(text));
                }
                Err(_) => {
                    self.status = "Não foi possível ler texto da área de transferência.".into()
                }
            }
        }
        let space = ui.available_size();
        if space.x < 1.0 || space.y < 1.0 {
            self.release_input();
            return;
        }
        let pixels = space * ui.ctx().pixels_per_point();
        let size = Size::new(pixels.x.round() as u16, pixels.y.round() as u16);
        if self.layout.is_none_or(|(previous, _)| previous != size) {
            self.layout = Some((size, Instant::now()));
        }
        if let Some((size, since)) = self.layout {
            let debounce = Duration::from_millis(300);
            if since.elapsed() >= debounce {
                self.size = size;
                if self.connected && self.requested != size && !self.reconnect {
                    self.send(Command::Resize(size));
                    self.requested = size;
                }
            } else if self.connected && self.requested != size {
                ui.ctx()
                    .request_repaint_after(debounce.saturating_sub(since.elapsed()));
            }
        }
        if restart || (self.reconnect && self.size == size && allow_input) {
            if let Err(error) = self.refresh_session(entries) {
                self.reconnect = false;
                self.status = error;
            } else if !self.reconnect
                || self.session.prompt_for_password
                || vault.is_some_and(Vault::is_unlocked)
            {
                self.size = size;
                self.start(ui.ctx(), client, entries, vault, self.reconnect && !restart);
            } else {
                self.status = "Desbloqueie o cofre para reconectar na nova resolução.".into();
            }
        }
        let (Some(texture), Some(remote)) = (&self.texture, self.frame_size) else {
            self.release_input();
            return;
        };
        let (_, canvas) = ui.allocate_space(space);
        let response = ui.interact(
            canvas,
            ui.make_persistent_id(("rdp-canvas", self.id)),
            egui::Sense::click_and_drag(),
        );
        let fit = (canvas.width() / f32::from(remote.width))
            .min(canvas.height() / f32::from(remote.height));
        let rect = egui::Rect::from_center_size(
            canvas.center(),
            egui::vec2(f32::from(remote.width), f32::from(remote.height)) * fit,
        );
        ui.painter().image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        let clicked = [
            egui::PointerButton::Primary,
            egui::PointerButton::Secondary,
            egui::PointerButton::Middle,
            egui::PointerButton::Extra1,
            egui::PointerButton::Extra2,
        ]
        .into_iter()
        .any(|button| response.clicked_by(button));
        if allow_input
            && (response.is_pointer_button_down_on() || clicked || focus_canvas || share_clipboard)
        {
            response.request_focus();
        }
        let focused = allow_input
            && self.connected
            && response.has_focus()
            && ui.input(|state| state.focused);
        #[cfg(windows)]
        if ui.input(|state| state.events.contains(&egui::Event::WindowFocused(false))) {
            self.release_input();
        }
        if !focused {
            self.release_input();
            return;
        }
        #[cfg(windows)]
        let (native, native_started) = {
            let native = if self.use_ime {
                self.native_keyboard.disable();
                false
            } else {
                self.native_keyboard.enable(native_window, compact)
            };
            let changed = self.native_active != native;
            if changed {
                self.release_remote_input();
                self.native_active = native;
            }
            (native, changed && native)
        };
        #[cfg(not(windows))]
        let native = false;
        if !native || !self.input_active {
            self.sync_locks();
        }
        self.input_active = true;
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
        #[cfg(target_os = "linux")]
        let use_ime = self.use_ime;
        #[cfg(not(target_os = "linux"))]
        let use_ime = !native;
        if use_ime {
            ui.ctx().output_mut(|output| {
                output.ime = Some(egui::output::IMEOutput {
                    rect,
                    cursor_rect: rect,
                });
            });
        }
        let (mut events, modifiers) = ui.input(|state| (state.events.clone(), state.modifiers));
        #[cfg(windows)]
        if native_started {
            let held = self.native_keyboard.restore_modifiers(modifiers.ctrl);
            if !held.is_empty() {
                self.send(Command::Input(held));
            }
        }
        #[cfg(windows)]
        if !self.use_ime {
            self.forward_native_keys();
        }
        if toolbar_key_activation {
            remove_toolbar_keys(&mut events);
        }
        #[cfg(target_os = "linux")]
        self.keyboard.set_abnt2(
            !self.use_ime
                && self
                    .client_keyboard
                    .as_ref()
                    .is_some_and(|keyboard| keyboard.is_abnt2()),
        );
        let read_right_alt = self.keyboard.right_alt_down()
            || events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key { pressed: true, .. }
                        | egui::Event::Copy
                        | egui::Event::Cut
                        | egui::Event::Paste(_)
                )
            });
        let right_alt = read_right_alt
            && self
                .client_keyboard
                .as_ref()
                .is_some_and(ClientKeyboard::right_alt);
        let has_paste_event = events
            .iter()
            .any(|event| matches!(event, egui::Event::Paste(_)));
        let mut operations = Vec::new();
        for (index, event) in events.iter().enumerate() {
            let following = &events[index + 1..];
            if !has_paste_event
                && matches!(self.clipboard_owner, ClipboardOwner::Remote(_))
                && let Some((physical, modifiers)) = empty_clipboard_paste(event)
                && !self.keyboard.is_pressed(physical)
                && matches!(local_clipboard_text(), Ok(None))
                && self.clipboard_owner.retains_remote(None)
            {
                if !operations.is_empty() {
                    self.send(Command::Input(std::mem::take(&mut operations)));
                }
                self.send(Command::PasteRemote(PasteModifiers {
                    shift: modifiers.shift,
                    alt: modifiers.alt,
                    right_alt: modifiers.alt && right_alt,
                }));
                continue;
            }
            match event {
                egui::Event::Paste(text) => {
                    if !operations.is_empty() {
                        self.send(Command::Input(std::mem::take(&mut operations)));
                    }
                    let modifiers = clipboard_modifiers(
                        egui::Key::V,
                        cfg!(windows).then_some(egui::Key::Insert),
                        following,
                        modifiers,
                    );
                    let command = self.clipboard_owner.paste(
                        text,
                        PasteModifiers {
                            shift: modifiers.shift,
                            alt: modifiers.alt,
                            right_alt: modifiers.alt && right_alt,
                        },
                    );
                    self.send(command);
                }
                egui::Event::Copy | egui::Event::Cut => {
                    let cut = matches!(event, egui::Event::Cut);
                    let key = if cut { egui::Key::X } else { egui::Key::C };
                    let alias = if cut {
                        egui::Key::Delete
                    } else {
                        egui::Key::Insert
                    };
                    let modifiers = clipboard_modifiers(
                        key,
                        cfg!(windows).then_some(alias),
                        following,
                        modifiers,
                    );
                    let shortcut = if cut {
                        ClipboardShortcut::Cut
                    } else {
                        ClipboardShortcut::Copy
                    };
                    let layout = self
                        .client_keyboard
                        .as_ref()
                        .map_or(0, |keyboard| keyboard.layout);
                    self.keyboard.copy_or_cut(
                        shortcut,
                        layout,
                        modifiers,
                        right_alt,
                        &mut operations,
                    );
                }
                egui::Event::PointerMoved(pos) if rect.contains(*pos) || response.dragged() => {
                    operations.push(Operation::MouseMove(pointer(rect, remote, *pos)));
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } if !pressed || rect.contains(*pos) => {
                    let button = match button {
                        egui::PointerButton::Primary => MouseButton::Left,
                        egui::PointerButton::Secondary => MouseButton::Right,
                        egui::PointerButton::Middle => MouseButton::Middle,
                        egui::PointerButton::Extra1 => MouseButton::X1,
                        egui::PointerButton::Extra2 => MouseButton::X2,
                    };
                    self.keyboard.pointer_button(
                        pointer(rect, remote, *pos),
                        button,
                        *pressed,
                        if native {
                            egui::Modifiers::NONE
                        } else {
                            *modifiers
                        },
                        &mut operations,
                    );
                }
                egui::Event::MouseWheel { unit, delta, .. } if response.hovered() => {
                    let factor = match unit {
                        egui::MouseWheelUnit::Point => 3.0,
                        _ => 120.0,
                    };
                    for (is_vertical, delta) in [(true, delta.y), (false, -delta.x)] {
                        let rotation_units = (delta * factor).round().clamp(-255.0, 255.0) as i16;
                        if rotation_units != 0 {
                            operations.push(Operation::WheelRotations(WheelRotations {
                                is_vertical,
                                rotation_units,
                            }));
                        }
                    }
                }
                event => operations.extend(self.keyboard.key(event, following.first(), right_alt)),
            }
        }
        operations.extend(self.keyboard.release_modifiers(modifiers, right_alt));
        if !operations.is_empty() {
            self.send(Command::Input(operations));
        }
    }

    fn sync_locks(&mut self) {
        if let Some(locks) = self
            .client_keyboard
            .as_ref()
            .and_then(ClientKeyboard::locks)
            && self.keyboard.changed_locks(locks)
        {
            self.send(Command::SynchronizeKeyboard(locks));
        }
    }

    #[cfg(windows)]
    fn forward_native_keys(&mut self) {
        use rdp_native_keyboard::Input;
        let mut operations = Vec::new();
        for event in self.native_keyboard.take_input() {
            match event {
                Input::Key(operation) => operations.push(operation),
                Input::Text(character) => operations.extend([
                    Operation::UnicodeKeyPressed(character),
                    Operation::UnicodeKeyReleased(character),
                ]),
                Input::Paste(modifiers) => {
                    if !operations.is_empty() {
                        self.send(Command::Input(std::mem::take(&mut operations)));
                    }
                    let command = match local_clipboard_text() {
                        Ok(Some(text)) => Some(self.clipboard_owner.paste(&text, modifiers)),
                        Ok(None) if self.clipboard_owner.retains_remote(None) => {
                            Some(Command::PasteRemote(modifiers))
                        }
                        _ => None,
                    };
                    if let Some(command) = command {
                        self.send(command);
                    }
                }
                Input::Reset => {
                    if !operations.is_empty() {
                        self.send(Command::Input(std::mem::take(&mut operations)));
                    }
                    self.send(Command::ReleaseInput);
                    self.keyboard.reset();
                    self.sync_locks();
                }
            }
        }
        if !operations.is_empty() {
            self.send(Command::Input(operations));
        }
    }
}

fn empty_clipboard_paste(event: &egui::Event) -> Option<(egui::Key, egui::Modifiers)> {
    // egui emits only the release when a paste chord has no local text.
    let egui::Event::Key {
        key,
        physical_key,
        modifiers,
        pressed: false,
        ..
    } = event
    else {
        return None;
    };
    let modifiers = match key {
        egui::Key::V if modifiers.ctrl => *modifiers,
        egui::Key::Insert if cfg!(windows) && modifiers.shift => egui::Modifiers::CTRL,
        _ => return None,
    };
    Some((physical_key.unwrap_or(*key), modifiers))
}

fn clipboard_modifiers(
    key: egui::Key,
    alias: Option<egui::Key>,
    following: &[egui::Event],
    frame: egui::Modifiers,
) -> egui::Modifiers {
    // egui drops the modifier snapshot on clipboard events, but not on the key release.
    let (letter, modifiers) = following
        .iter()
        .take_while(|event| {
            !matches!(
                event,
                egui::Event::Key { pressed: true, .. }
                    | egui::Event::Copy
                    | egui::Event::Cut
                    | egui::Event::Paste(_)
            )
        })
        .find_map(|event| match event {
            egui::Event::Key {
                key: released,
                pressed: false,
                modifiers,
                ..
            } if *released == key || Some(*released) == alias => {
                Some((*released == key, *modifiers))
            }
            _ => None,
        })
        .unwrap_or((true, frame));
    if letter && modifiers.ctrl {
        modifiers
    } else {
        egui::Modifiers::CTRL
    }
}

fn activated_without_pointer(response: &egui::Response) -> bool {
    response.has_focus() && !response.clicked_by(egui::PointerButton::Primary)
}

fn remove_toolbar_keys(events: &mut Vec<egui::Event>) {
    let mut paired_space = false;
    events.retain(|event| {
        let drop_space = std::mem::take(&mut paired_space)
            && matches!(event, egui::Event::Text(text) if text == " ");
        if let egui::Event::Key {
            key: key @ (egui::Key::Enter | egui::Key::Space),
            pressed,
            ..
        } = event
        {
            paired_space = *key == egui::Key::Space && *pressed;
            return false;
        }
        !drop_space
    });
}

fn pointer(rect: egui::Rect, size: Size, pos: egui::Pos2) -> MousePosition {
    MousePosition {
        x: (((pos.x - rect.left()) / rect.width()) * f32::from(size.width))
            .clamp(0.0, f32::from(size.width - 1)) as u16,
        y: (((pos.y - rect.top()) / rect.height()) * f32::from(size.height))
            .clamp(0.0, f32::from(size.height - 1)) as u16,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regulus_core::ConnectionSettings;

    #[test]
    fn requesting_an_unsaved_password_for_resize_does_not_reset_the_active_tab() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut tabs = RdpTabs::default();
        tabs.open(
            &ctx,
            Session {
                id: Uuid::new_v4(),
                name: "Desktop".into(),
                credential_id: None,
                named_credential_id: None,
                inherit_credential: false,
                prompt_for_password: false,
                target: SessionTarget::Rdp(RdpSettings {
                    connection: ConnectionSettings {
                        host: "localhost".into(),
                        port: 3389,
                        username: Some("test".into()),
                    },
                    domain: None,
                }),
            },
            &[],
            None,
            dir.path(),
        );
        let tab = &mut tabs.tabs[0];
        tab.connected = true;
        tab.frame_size = Some(Size::new(1024, 768));
        tab.reconnect = true;
        tab.session.prompt_for_password = true;
        tab.start(&ctx, tabs.client.as_ref().unwrap(), &[], None, true);
        assert!(tab.connected);
        assert_eq!(tab.frame_size, Some(Size::new(1024, 768)));
        assert!(!tab.reconnect);
        assert!(tab.password_prompt.as_ref().unwrap().resize);
    }

    #[test]
    fn system_client_warning_requires_explicit_confirmation() {
        for label in ["Cancelar", "Abrir mesmo assim"] {
            let ctx = egui::Context::default();
            design::install(&ctx);
            let mut pending = Some(RdpSettings {
                connection: ConnectionSettings {
                    host: "rdp.example.test".into(),
                    port: 3389,
                    username: None,
                },
                domain: None,
            });
            let mut draw = |events| {
                let mut approved = None;
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(480.0, 320.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ctx| approved = confirm_system_client(ctx, &mut pending),
                );
                (output, approved)
            };
            assert!(draw(vec![]).1.is_none());
            let (output, approved) = draw(vec![]);
            assert!(approved.is_none());
            assert!(
                ctx.read_response(egui::Id::new("rdp-system-client"))
                    .unwrap()
                    .rect
                    .height()
                    < 180.0
            );
            let pos = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap();
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            assert!(
                draw(vec![egui::Event::PointerMoved(pos), click(true)])
                    .1
                    .is_none()
            );
            let (_, approved) = draw(vec![click(false)]);
            assert_eq!(
                approved
                    .as_ref()
                    .map(|settings| settings.connection.host.as_str()),
                (label == "Abrir mesmo assim").then_some("rdp.example.test")
            );
            assert!(pending.is_none());
        }
    }

    #[test]
    fn same_frame_pointer_click_focuses_rdp_and_blocks_local_shortcuts() {
        let dir = tempfile::tempdir().unwrap();
        for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
            let ctx = egui::Context::default();
            design::install(&ctx);
            let mut tabs = RdpTabs::default();
            let session = Session {
                id: Uuid::new_v4(),
                name: "RDP".into(),
                credential_id: None,
                named_credential_id: None,
                inherit_credential: false,
                prompt_for_password: false,
                target: SessionTarget::Rdp(RdpSettings {
                    connection: ConnectionSettings {
                        host: "unused.example".into(),
                        port: 3389,
                        username: None,
                    },
                    domain: None,
                }),
            };
            tabs.open(&ctx, session, &[], None, dir.path());
            let tab = &mut tabs.tabs[0];
            tab.connected = true;
            tab.client_keyboard = None;
            tab.frame_size = Some(Size::new(2, 2));
            tab.texture = Some(ctx.load_texture(
                "test-rdp-frame",
                egui::ColorImage::filled([2, 2], egui::Color32::BLACK),
                Default::default(),
            ));
            let mut draw = |input, compact| {
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        tabs.tabs[0].show(
                            ui,
                            tabs.client.as_ref().unwrap(),
                            &[],
                            None,
                            TabInput {
                                compact,
                                allowed: true,
                                system_client_confirmation: &mut tabs.system_client_confirmation,
                                #[cfg(windows)]
                                native_window: std::ptr::null_mut(),
                            },
                        );
                    });
                });
                tabs.blocks_shortcuts()
            };

            assert!(!draw(egui::RawInput::default(), false));
            let pos = egui::pos2(100.0, 100.0);
            assert!(draw(
                egui::RawInput {
                    events: [true, false]
                        .map(|pressed| egui::Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        })
                        .into(),
                    ..Default::default()
                },
                false
            ));
            let modifiers = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
            for event in [
                egui::Event::Key {
                    key: egui::Key::Equals,
                    physical_key: Some(egui::Key::Equals),
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, 1.0),
                    modifiers,
                },
            ] {
                assert!(draw(
                    egui::RawInput {
                        modifiers,
                        events: vec![egui::Event::PointerMoved(pos), event],
                        ..Default::default()
                    },
                    false
                ));
                draw(egui::RawInput::default(), false);
                assert_eq!(ctx.zoom_factor(), 1.0);
            }
            let canvas = ctx.memory(|memory| memory.focused()).unwrap();
            for compact in [true, false] {
                assert!(draw(egui::RawInput::default(), compact));
                assert!(ctx.memory(|memory| memory.has_focus(canvas)));
            }
        }
    }

    #[test]
    fn empty_remote_format_list_leaves_paste_on_the_local_offer_path() {
        let modifiers = PasteModifiers::default();
        let mut owner =
            ClipboardOwner::remote_offer(false, || panic!("no snapshot for an empty list"));
        assert!(matches!(
            owner.paste("local text", modifiers),
            Command::Paste(text, sent) if text == "local text" && sent == modifiers
        ));
    }

    #[test]
    fn remote_text_and_images_own_paste_until_local_text_changes() {
        let modifiers = PasteModifiers {
            shift: true,
            ..PasteModifiers::default()
        };
        let mut owner = ClipboardOwner::Remote(Some("previous local text".into()));
        assert!(owner.mirror(Some("previous local text"), "remote\r\ntext"));
        assert!(
            matches!(owner.paste("remote\ntext", modifiers), Command::PasteRemote(sent) if sent == modifiers)
        );

        let mut owner = ClipboardOwner::Remote(Some("remote\ntext".into()));
        assert!(
            matches!(owner.paste("remote\ntext", modifiers), Command::PasteRemote(sent) if sent == modifiers)
        );
        assert!(
            matches!(owner.paste("new local text", modifiers), Command::Paste(text, sent) if text == "new local text" && sent == modifiers)
        );
        assert!(matches!(
            owner.paste("remote\ntext", modifiers),
            Command::Paste(..)
        ));

        let mut owner = ClipboardOwner::Remote(None);
        assert!(owner.retains_remote(None));
        assert!(!owner.mirror(Some("local copy before mirror"), "remote text"));
    }

    #[test]
    fn empty_local_clipboard_can_route_remote_paste_on_key_release() {
        let chord = egui::Event::Key {
            key: egui::Key::V,
            physical_key: Some(egui::Key::Period),
            pressed: false,
            repeat: false,
            modifiers: egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
        };
        assert_eq!(
            empty_clipboard_paste(&chord),
            Some((
                egui::Key::Period,
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT
            ))
        );
    }

    #[test]
    fn clipboard_event_can_recover_shift_from_same_frame_key_release() {
        let modifiers = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        let release = egui::Event::Key {
            key: egui::Key::C,
            physical_key: Some(egui::Key::C),
            pressed: false,
            repeat: false,
            modifiers,
        };
        assert_eq!(
            clipboard_modifiers(egui::Key::C, None, &[release], egui::Modifiers::NONE),
            modifiers
        );
        assert_eq!(
            clipboard_modifiers(egui::Key::C, None, &[], modifiers),
            modifiers
        );
    }

    #[test]
    fn letter_clipboard_chords_keep_alt_and_shift() {
        use egui::{Key, Modifiers};

        for (key, alias, held) in [
            (Key::V, Key::Insert, Modifiers::CTRL | Modifiers::ALT),
            (
                Key::C,
                Key::Insert,
                Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT,
            ),
            (
                Key::X,
                Key::Delete,
                Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT,
            ),
        ] {
            let release = egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed: false,
                repeat: false,
                modifiers: held,
            };
            assert_eq!(clipboard_modifiers(key, Some(alias), &[], held), held);
            assert_eq!(
                clipboard_modifiers(key, Some(alias), &[release], Modifiers::NONE),
                held
            );
        }
    }

    #[test]
    fn windows_clipboard_aliases_use_plain_ctrl_shortcuts() {
        use egui::{Key, Modifiers};

        for (key, alias, modifiers) in [
            (Key::V, Key::Insert, Modifiers::SHIFT),
            (Key::X, Key::Delete, Modifiers::SHIFT),
            (Key::C, Key::Insert, Modifiers::CTRL),
        ] {
            assert_eq!(
                clipboard_modifiers(key, Some(alias), &[], modifiers),
                Modifiers::CTRL
            );
            let held = Modifiers::CTRL | Modifiers::SHIFT;
            let release = egui::Event::Key {
                key: alias,
                physical_key: Some(alias),
                pressed: false,
                repeat: false,
                modifiers: held,
            };
            assert_eq!(
                clipboard_modifiers(key, Some(alias), &[release], held),
                Modifiers::CTRL
            );
            assert_eq!(clipboard_modifiers(key, Some(alias), &[], held), held);
        }
    }

    #[test]
    fn toolbar_activation_drops_enter_and_space_but_not_unpaired_input() {
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let text = egui::Event::Text(" ".into());
        let mut events = vec![
            key(egui::Key::Enter, true),
            key(egui::Key::Space, true),
            text.clone(),
            key(egui::Key::Space, false),
            key(egui::Key::A, true),
            text.clone(),
        ];
        remove_toolbar_keys(&mut events);
        assert_eq!(events, vec![key(egui::Key::A, true), text]);
    }

    #[test]
    fn reconnect_refreshes_the_saved_session_and_rejects_deleted_sessions() {
        let mut saved = Session {
            id: Uuid::new_v4(),
            name: "RDP".into(),
            credential_id: Some(Uuid::new_v4()),
            named_credential_id: None,
            inherit_credential: false,
            prompt_for_password: false,
            target: SessionTarget::Rdp(RdpSettings {
                connection: ConnectionSettings {
                    host: "old.example".into(),
                    port: 3389,
                    username: Some("old".into()),
                },
                domain: None,
            }),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = RdpTabs::default();
        tabs.open(
            &egui::Context::default(),
            saved.clone(),
            &[],
            None,
            dir.path(),
        );
        saved.credential_id = Some(Uuid::new_v4());
        let SessionTarget::Rdp(settings) = &mut saved.target else {
            unreachable!()
        };
        settings.connection.host = "new.example".into();
        settings.connection.username = Some("new".into());
        let tab = &mut tabs.tabs[0];
        tab.refresh_session(&[Entry::Session(saved.clone())])
            .unwrap();
        assert_eq!(tab.session, saved);
        assert!(tab.refresh_session(&[]).is_err());
    }

    #[test]
    fn inherited_rdp_can_open_system_client_while_the_vault_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path().join("vault.bin"));
        let session = Session {
            id: Uuid::new_v4(),
            name: "RDP herdado".into(),
            credential_id: None,
            named_credential_id: None,
            inherit_credential: true,
            prompt_for_password: false,
            target: SessionTarget::Rdp(RdpSettings {
                connection: ConnectionSettings {
                    host: "desktop.example".into(),
                    port: 3390,
                    username: Some("stale-user".into()),
                },
                domain: Some("OVERRIDE".into()),
            }),
        };
        let entries = [Entry::Folder(regulus_core::Folder {
            id: Uuid::new_v4(),
            name: "Desktop".into(),
            default_credential_id: Some(Uuid::new_v4()),
            entries: vec![Entry::Session(session.clone())],
        })];
        assert!(effective_settings(&session, &entries, Some(&vault)).is_err());
        let external = system_client_settings(&session, &entries, Some(&vault)).unwrap();
        assert_eq!(external.connection.host, "desktop.example");
        assert_eq!(external.connection.port, 3390);
        assert_eq!(external.connection.username, None);
        assert_eq!(external.domain.as_deref(), Some("OVERRIDE"));
    }

    #[test]
    fn shared_rdp_identity_uses_host_domain_override() {
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("master").unwrap();
        let id = Uuid::new_v4();
        vault
            .set_named_credential(
                id,
                regulus_vault::NamedCredential {
                    name: "Desktop".into(),
                    username: "alice".into(),
                    domain: Some("DEFAULT".into()),
                    secret: regulus_vault::CredentialSecret::Password(Zeroizing::new(
                        "test secret".into(),
                    )),
                },
            )
            .unwrap();
        let mut session = Session {
            id: Uuid::new_v4(),
            name: "RDP".into(),
            credential_id: None,
            named_credential_id: Some(id),
            inherit_credential: false,
            prompt_for_password: false,
            target: SessionTarget::Rdp(RdpSettings {
                connection: ConnectionSettings {
                    host: "test.example".into(),
                    port: 3389,
                    username: None,
                },
                domain: None,
            }),
        };
        let settings = effective_settings(&session, &[], Some(&vault)).unwrap();
        assert_eq!(settings.connection.username.as_deref(), Some("alice"));
        assert_eq!(settings.domain.as_deref(), Some("DEFAULT"));
        let SessionTarget::Rdp(settings) = &mut session.target else {
            unreachable!()
        };
        settings.domain = Some("OVERRIDE".into());
        assert_eq!(
            effective_settings(&session, &[], Some(&vault))
                .unwrap()
                .domain
                .as_deref(),
            Some("OVERRIDE")
        );
        assert_eq!(
            password(&session, &[], Some(&vault)).unwrap().as_str(),
            "test secret"
        );
        vault.lock();
        assert!(effective_settings(&session, &[], Some(&vault)).is_err());
        let external = system_client_settings(&session, &[], Some(&vault)).unwrap();
        assert_eq!(external.connection.host, "test.example");
        assert_eq!(external.connection.username, None);
        assert_eq!(external.domain.as_deref(), Some("OVERRIDE"));
        vault.unlock("master").unwrap();
        let key_id = Uuid::new_v4();
        vault
            .set_named_credential(
                key_id,
                regulus_vault::NamedCredential {
                    name: "SSH".into(),
                    username: "bob".into(),
                    domain: None,
                    secret: regulus_vault::CredentialSecret::SshKey {
                        private_key: Zeroizing::new("synthetic key".into()),
                        passphrase: None,
                    },
                },
            )
            .unwrap();
        session.named_credential_id = None;
        session.inherit_credential = true;
        let entries = [Entry::Folder(regulus_core::Folder {
            id: Uuid::new_v4(),
            name: "Production".into(),
            default_credential_id: Some(key_id),
            entries: vec![Entry::Session(session.clone())],
        })];
        assert_eq!(
            effective_settings(&session, &entries, Some(&vault)).unwrap_err(),
            crate::credentials::RDP_KEY_ERROR
        );
        assert_eq!(
            password(&session, &entries, Some(&vault)).unwrap_err(),
            crate::credentials::RDP_KEY_ERROR
        );
    }
}
