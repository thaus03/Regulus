use std::{path::PathBuf, time::Duration};

use eframe::egui;
use regulus_ssh::files::{
    Client, Command, Directory, Error, Protocol, Request, Response, remote_child,
};
use tokio::sync::oneshot::error::TryRecvError;

use crate::design::{self, icons};

const QUEUE_LIMIT: usize = 64;

pub struct FilePanel {
    pub open: bool,
    directory: Option<Directory>,
    address: String,
    loaded: bool,
    pending: Option<Request>,
    queue: Vec<Transfer>,
    dialog: Option<Dialog>,
    dropped: Vec<(PathBuf, String)>,
    message: Option<String>,
    confirm_overwrite: bool,
}

impl Default for FilePanel {
    fn default() -> Self {
        Self {
            open: true,
            directory: None,
            address: ".".into(),
            loaded: false,
            pending: None,
            queue: Vec::new(),
            dialog: None,
            dropped: Vec::new(),
            message: None,
            confirm_overwrite: true,
        }
    }
}

struct Transfer {
    label: String,
    state: TransferState,
    refresh: bool,
}

enum TransferState {
    Queued(Command),
    Running {
        request: Request,
        command: Command,
        cancelling: bool,
    },
    ConfirmOverwrite {
        command: Command,
        destination: String,
    },
    Finished(String),
}

enum Dialog {
    Upload {
        local: String,
        remote: String,
        #[cfg(feature = "scp")]
        protocol: Protocol,
    },
    Download {
        remote: String,
        local: String,
        #[cfg(feature = "scp")]
        protocol: Protocol,
    },
    Folder(String),
    Rename {
        path: String,
        name: String,
    },
    Delete {
        path: String,
        directory: bool,
    },
}

impl FilePanel {
    #[cfg(test)]
    pub fn with_pending_overwrite() -> Self {
        let mut panel = Self::default();
        panel.queue.push(Transfer {
            label: "old upload".into(),
            state: TransferState::ConfirmOverwrite {
                command: Command::Upload {
                    protocol: Protocol::Sftp,
                    local: "sample".into(),
                    remote: "/old-server/sample".into(),
                    overwrite: false,
                },
                destination: "/old-server/sample".into(),
            },
            refresh: true,
        });
        panel
    }

    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
            || self
                .queue
                .iter()
                .any(|transfer| matches!(transfer.state, TransferState::ConfirmOverwrite { .. }))
    }

    pub fn disconnected(&mut self) {
        self.pending = None;
        self.dialog = None;
        self.dropped.clear();
        self.directory = None;
        self.address = ".".into();
        self.loaded = false;
        self.message = None;
        for transfer in &mut self.queue {
            if !matches!(transfer.state, TransferState::Finished(_)) {
                transfer.state = TransferState::Finished("Conexão encerrada.".into());
            }
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context, client: Option<&Client>) {
        let Some(client) = client else { return };
        if !self.loaded && self.open {
            self.loaded = true;
            self.request(client, Command::List(self.address.clone()));
        }
        if let Some(request) = &mut self.pending {
            match request.result.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    match result {
                        Ok(Response::Directory(directory)) => {
                            self.address = directory.path.clone();
                            self.directory = Some(directory);
                        }
                        Ok(Response::Done) => self.reload(client),
                        Err(error) => self.message = Some(error.to_string()),
                    }
                }
                Err(TryRecvError::Closed) => {
                    self.pending = None;
                    self.message = Some(Error::Unavailable.to_string());
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut refresh = false;
        for transfer in &mut self.queue {
            let TransferState::Running {
                request,
                command,
                cancelling,
            } = &mut transfer.state
            else {
                continue;
            };
            let result = match request.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Closed) => Err(Error::Unavailable),
                Err(TryRecvError::Empty) => continue,
            };
            if let Err(Error::DestinationExists(destination)) = &result
                && self.confirm_overwrite
                && !*cancelling
                && matches!(
                    command,
                    Command::Upload {
                        protocol: Protocol::Sftp,
                        overwrite: false,
                        ..
                    } | Command::Download {
                        protocol: Protocol::Sftp,
                        overwrite: false,
                        ..
                    }
                )
            {
                transfer.state = TransferState::ConfirmOverwrite {
                    command: command.clone(),
                    destination: destination.clone(),
                };
                ctx.request_repaint();
                continue;
            }
            transfer.state = TransferState::Finished(match result {
                Ok(_) => {
                    refresh |= transfer.refresh;
                    "Concluída".into()
                }
                Err(error) => error.to_string(),
            });
        }
        if refresh && self.pending.is_none() {
            self.reload(client);
        }
        if self.pending.is_none()
            && !self.queue.iter().any(|t| {
                matches!(
                    t.state,
                    TransferState::Running { .. } | TransferState::ConfirmOverwrite { .. }
                )
            })
            && let Some(transfer) = self
                .queue
                .iter_mut()
                .find(|t| matches!(t.state, TransferState::Queued(_)))
            && let TransferState::Queued(command) =
                std::mem::replace(&mut transfer.state, TransferState::Finished(String::new()))
        {
            transfer.state = match client.request(command.clone()) {
                Ok(request) => TransferState::Running {
                    request,
                    command,
                    cancelling: false,
                },
                Err(error) => TransferState::Finished(error.to_string()),
            };
            ctx.request_repaint();
        }
        if self.pending.is_some()
            || self
                .queue
                .iter()
                .any(|t| matches!(t.state, TransferState::Running { .. }))
        {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }

    fn request(&mut self, client: &Client, command: Command) {
        self.message = None;
        match client.request(command) {
            Ok(request) => self.pending = Some(request),
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    fn reload(&mut self, client: &Client) {
        if let Some(directory) = &self.directory {
            self.request(client, Command::List(directory.path.clone()));
        }
    }

    fn queue(&mut self, label: String, command: Command, refresh: bool) {
        if self.queue.len() < QUEUE_LIMIT {
            self.queue.push(Transfer {
                label,
                state: TransferState::Queued(command),
                refresh,
            });
        } else {
            self.message = Some("Fila cheia. Limpe as transferências encerradas.".into());
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        client: Option<&Client>,
        enabled: bool,
        confirm_overwrite: bool,
    ) {
        self.confirm_overwrite = confirm_overwrite;
        let id = ui.make_persistent_id("ssh-files");
        if enabled && self.show_overwrite(ui.ctx(), id) {
            return;
        }
        if !self.open {
            return;
        }
        let Some(client) = client else { return };
        let width = (ui.available_width() * 0.43).min(330.0);
        if enabled && !self.has_dialog() && self.dropped.is_empty() {
            let dropped = ui.input(|input| {
                input
                    .raw
                    .dropped_files
                    .iter()
                    .filter_map(|file| file.path.clone())
                    .take(QUEUE_LIMIT + 1)
                    .collect::<Vec<_>>()
            });
            self.stage_dropped(dropped);
        }
        egui::SidePanel::right(id)
            .resizable(false)
            .exact_width(width)
            .show_inside(ui, |ui| {
                ui.add_enabled_ui(enabled, |ui| self.content(ui, client))
            });
        if enabled {
            self.show_dialog(ui, id, client);
        }
    }

    fn show_overwrite(&mut self, ctx: &egui::Context, id: egui::Id) -> bool {
        let Some(transfer) = self
            .queue
            .iter_mut()
            .find(|transfer| matches!(transfer.state, TransferState::ConfirmOverwrite { .. }))
        else {
            return false;
        };
        let TransferState::ConfirmOverwrite { destination, .. } = &transfer.state else {
            unreachable!()
        };
        let modal = egui::Modal::new(id.with("overwrite")).show(ctx, |ui| {
            ui.heading("Sobrescrever arquivo?");
            ui.label(destination);
            ui.weak("A transferência substituirá o arquivo no destino.");
            ui.horizontal(|ui| {
                (
                    ui.button("Cancelar").clicked(),
                    ui.button("Sobrescrever").clicked(),
                )
            })
            .inner
        });
        if modal.inner.1 || modal.inner.0 || modal.should_close() {
            transfer.resolve_overwrite(modal.inner.1);
            ctx.request_repaint();
        }
        true
    }

    fn stage_dropped(&mut self, dropped: Vec<PathBuf>) {
        if dropped.is_empty() {
            return;
        }
        let Some(dir) = &self.directory else {
            self.message = Some("Abra uma pasta SFTP antes de soltar arquivos.".into());
            return;
        };
        if self.queue.len() + dropped.len() > QUEUE_LIMIT {
            self.message = Some("A seleção não cabe na fila de transferências.".into());
            return;
        }
        for local in dropped {
            if let Some(remote) = local
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| remote_child(&dir.path, name))
            {
                self.dropped.push((local, remote));
            } else {
                self.message =
                    Some("Não foi possível ler o nome de um dos arquivos soltos.".into());
            }
        }
    }

    fn confirm_dropped(&mut self) {
        for (local, remote) in std::mem::take(&mut self.dropped) {
            self.queue(
                format!("Enviar: {remote}"),
                Command::Upload {
                    protocol: Protocol::Sftp,
                    overwrite: false,
                    local,
                    remote,
                },
                true,
            );
        }
    }

    fn content(&mut self, ui: &mut egui::Ui, client: &Client) {
        ui.strong("Arquivos remotos");
        if let Some((_, remote)) = self.dropped.first() {
            let directory = remote
                .rsplit_once('/')
                .map_or("/", |(dir, _)| if dir.is_empty() { "/" } else { dir });
            ui.label(format!(
                "Enviar {} arquivo(s) para {directory}?",
                self.dropped.len()
            ));
            ui.horizontal_wrapped(|ui| {
                if ui.button("Confirmar envio").clicked() {
                    self.confirm_dropped();
                    ui.ctx().request_repaint();
                }
                if ui.button("Descartar").clicked() {
                    self.dropped.clear();
                }
            });
        }
        let available = self.pending.is_none()
            && !self
                .queue
                .iter()
                .any(|t| matches!(t.state, TransferState::Running { .. }));
        let mut action = None;
        ui.add_enabled_ui(available, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .small_button(icons::ARROW_UP)
                    .on_hover_text("Pasta superior")
                    .clicked()
                    && let Some(dir) = &self.directory
                {
                    action = Some(Command::List(format!(
                        "{}/..",
                        dir.path.trim_end_matches('/')
                    )));
                }
                if ui
                    .small_button(icons::ARROW_CLOCKWISE)
                    .on_hover_text("Atualizar")
                    .clicked()
                {
                    action = Some(Command::List(self.address.clone()));
                }
                if ui
                    .add_enabled(
                        self.directory.is_some(),
                        egui::Button::new(icons::FOLDER_PLUS).small(),
                    )
                    .on_hover_text("Nova pasta")
                    .clicked()
                {
                    self.dialog = Some(Dialog::Folder(String::new()));
                }
            });
            let field = ui.add(design::input(egui::TextEdit::singleline(&mut self.address)));
            if field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                action = Some(Command::List(self.address.clone()));
            }
        });
        ui.horizontal_wrapped(|ui| {
            let remote = self.directory.as_ref().map_or_else(String::new, |dir| {
                format!("{}/", dir.path.trim_end_matches('/'))
            });
            if ui
                .small_button(icons::UPLOAD_SIMPLE)
                .on_hover_text("Enviar arquivo")
                .clicked()
            {
                self.dialog = Some(Dialog::Upload {
                    local: String::new(),
                    remote: remote.clone(),
                    #[cfg(feature = "scp")]
                    protocol: Protocol::Sftp,
                });
            }
            if ui
                .small_button(icons::DOWNLOAD_SIMPLE)
                .on_hover_text("Baixar arquivo")
                .clicked()
            {
                self.dialog = Some(Dialog::Download {
                    remote,
                    local: String::new(),
                    #[cfg(feature = "scp")]
                    protocol: Protocol::Sftp,
                });
            }
        });
        if let Some(message) = &self.message {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        let reserve = if self.queue.is_empty() {
            30.0
        } else {
            (ui.available_height() * 0.4).max(50.0)
        };
        let height = (ui.available_height() - reserve).max(25.0);
        egui::ScrollArea::vertical()
            .id_salt("directory")
            .max_height(height)
            .show(ui, |ui| {
                if let Some(directory) = &self.directory {
                    for entry in &directory.entries {
                        let Some(path) = remote_child(&directory.path, &entry.name) else {
                            continue;
                        };
                        let is_dir = entry.kind.is_dir();
                        ui.push_id(&entry.name, |ui| {
                            ui.horizontal(|ui| {
                                let icon = if is_dir {
                                    icons::FOLDER_SIMPLE
                                } else {
                                    icons::FILE
                                };
                                let size = entry
                                    .size
                                    .map(|size| format!("{size} B"))
                                    .unwrap_or_default();
                                let room =
                                    ui.available_width() - if size.is_empty() { 0.0 } else { 68.0 };
                                let row = ui
                                    .add_sized(
                                        [room.max(20.0), 25.0],
                                        egui::Button::new(format!("{icon}  {}", entry.name))
                                            .frame(false)
                                            .truncate(),
                                    )
                                    .on_hover_text(&entry.name);
                                ui.weak(size);
                                row.context_menu(|ui| {
                                    ui.set_min_width(154.0);
                                    if (entry.kind.is_file() || entry.kind.is_symlink())
                                        && design::menu_item(ui, icons::DOWNLOAD_SIMPLE, "Baixar…")
                                            .clicked()
                                    {
                                        self.dialog = Some(Dialog::Download {
                                            remote: path.clone(),
                                            local: String::new(),
                                            #[cfg(feature = "scp")]
                                            protocol: Protocol::Sftp,
                                        });
                                        ui.close();
                                    }
                                    if available
                                        && design::menu_item(ui, icons::PENCIL_SIMPLE, "Renomear…")
                                            .clicked()
                                    {
                                        self.dialog = Some(Dialog::Rename {
                                            path: path.clone(),
                                            name: entry.name.clone(),
                                        });
                                        ui.close();
                                    }
                                    if available
                                        && design::menu_item(ui, icons::TRASH, "Apagar…").clicked()
                                    {
                                        self.dialog = Some(Dialog::Delete {
                                            path: path.clone(),
                                            directory: is_dir,
                                        });
                                        ui.close();
                                    }
                                });
                                if available
                                    && (is_dir || entry.kind.is_symlink())
                                    && row.double_clicked()
                                {
                                    action = Some(Command::List(path));
                                }
                            })
                        });
                    }
                } else {
                    #[cfg(feature = "scp")]
                    ui.weak(
                        "Sem listagem SFTP. SCP está disponível nos diálogos de transferência.",
                    );
                    #[cfg(not(feature = "scp"))]
                    ui.weak("Sem listagem SFTP.");
                }
            });
        if let Some(action) = action {
            self.request(client, action);
        }
        ui.separator();
        self.show_queue(ui);
    }

    fn show_queue(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Transferências");
            if ui.small_button("Limpar encerradas").clicked() {
                self.queue
                    .retain(|t| !matches!(t.state, TransferState::Finished(_)));
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("queue")
            .show(ui, |ui| {
                for transfer in &mut self.queue {
                    ui.label(egui::RichText::new(&transfer.label).strong());
                    match &mut transfer.state {
                        TransferState::Queued(_) => {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Na fila");
                                if ui.small_button("Cancelar").clicked() {
                                    transfer.state =
                                        TransferState::Finished("Transferência cancelada.".into());
                                }
                            });
                        }
                        TransferState::Running {
                            request,
                            cancelling,
                            ..
                        } => {
                            let progress = *request.progress.borrow();
                            if let Some(total) = progress.total {
                                let fraction = if total == 0 {
                                    1.0
                                } else {
                                    (progress.bytes as f64 / total as f64) as f32
                                };
                                ui.add(
                                    egui::ProgressBar::new(fraction)
                                        .text(format!("{} / {total} B", progress.bytes)),
                                );
                            } else if progress.bytes != 0 {
                                ui.label(format!("{} B", progress.bytes));
                            } else {
                                ui.label("Preparando…");
                            }
                            if ui
                                .add_enabled(
                                    !*cancelling,
                                    egui::Button::new(if *cancelling {
                                        "Cancelando…"
                                    } else {
                                        "Cancelar"
                                    }),
                                )
                                .clicked()
                            {
                                request.cancel();
                                *cancelling = true;
                            }
                        }
                        TransferState::Finished(text) => {
                            ui.label(text.as_str());
                        }
                        TransferState::ConfirmOverwrite { .. } => {
                            ui.weak("Aguardando confirmação");
                        }
                    }
                }
            });
    }

    fn show_dialog(&mut self, ui: &egui::Ui, id: egui::Id, client: &Client) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let modal = egui::Modal::new(id.with("dialog")).show(ui.ctx(), |ui| {
            ui.set_width(380.0);
            let (command, label) = match &mut dialog {
                Dialog::Upload {
                    local,
                    remote,
                    #[cfg(feature = "scp")]
                    protocol,
                } => {
                    ui.heading("Enviar arquivo");
                    path_field(ui, "Arquivo local", local);
                    path_field(ui, "Destino remoto (inclua o nome do arquivo)", remote);
                    #[cfg(feature = "scp")]
                    {
                        protocol_choice(ui, protocol);
                        if *protocol == Protocol::Scp {
                            ui.label("SCP pode sobrescrever arquivos remotos e deixar arquivos parciais se interrompido.");
                        }
                    }
                    #[cfg(not(feature = "scp"))]
                    let protocol = &Protocol::Sftp;
                    let command =
                        (!local.is_empty() && remote_name(remote)).then(|| Command::Upload {
                            protocol: *protocol,
                            local: PathBuf::from(&*local),
                            remote: remote.clone(),
                            overwrite: false,
                        });
                    (command, "Adicionar à fila")
                }
                Dialog::Download {
                    remote,
                    local,
                    #[cfg(feature = "scp")]
                    protocol,
                } => {
                    ui.heading("Baixar arquivo");
                    path_field(ui, "Arquivo remoto", remote);
                    path_field(ui, "Destino local (inclua o nome do arquivo)", local);
                    #[cfg(feature = "scp")]
                    protocol_choice(ui, protocol);
                    #[cfg(not(feature = "scp"))]
                    let protocol = &Protocol::Sftp;
                    let command =
                        (!local.is_empty() && remote_name(remote)).then(|| Command::Download {
                            protocol: *protocol,
                            remote: remote.clone(),
                            local: PathBuf::from(&*local),
                            overwrite: false,
                        });
                    (command, "Adicionar à fila")
                }
                Dialog::Folder(name) => {
                    ui.heading("Nova pasta remota");
                    path_field(ui, "Nome", name);
                    let command = self
                        .directory
                        .as_ref()
                        .and_then(|dir| remote_child(&dir.path, name))
                        .map(Command::MakeDir);
                    (command, "Criar pasta")
                }
                Dialog::Rename { path, name } => {
                    ui.heading("Renomear");
                    ui.label(path.as_str());
                    path_field(ui, "Novo nome", name);
                    let command = path
                        .rsplit_once('/')
                        .and_then(|(dir, _)| remote_child(dir, name))
                        .map(|to| Command::Rename {
                            from: path.clone(),
                            to,
                        });
                    (command, "Renomear")
                }
                Dialog::Delete { path, directory } => {
                    ui.heading("Apagar no servidor?");
                    ui.label(path.as_str());
                    if *directory {
                        ui.label("Somente pastas vazias podem ser apagadas.");
                    }
                    (
                        Some(Command::Remove {
                            path: path.clone(),
                            directory: *directory,
                        }),
                        "Apagar",
                    )
                }
            };
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancelar").clicked();
                let submit = ui
                    .add_enabled(command.is_some(), design::primary(ui, label))
                    .clicked();
                (cancel, command.filter(|_| submit))
            })
            .inner
        });
        let dismiss = modal.should_close();
        let (cancel, command) = modal.inner;
        if let Some(command) = command {
            match &command {
                Command::Upload {
                    protocol, remote, ..
                } => {
                    let refresh = *protocol == Protocol::Sftp;
                    self.queue(format!("Enviar: {remote}"), command, refresh);
                }
                Command::Download { remote, .. } => {
                    self.queue(format!("Baixar: {remote}"), command, false)
                }
                _ => self.request(client, command),
            }
            ui.ctx().request_repaint();
        } else if !cancel && !dismiss {
            self.dialog = Some(dialog);
        }
    }
}

impl Transfer {
    fn resolve_overwrite(&mut self, confirm: bool) {
        let previous = std::mem::replace(
            &mut self.state,
            TransferState::Finished("Sobrescrita cancelada.".into()),
        );
        if let TransferState::ConfirmOverwrite { mut command, .. } = previous
            && confirm
        {
            match &mut command {
                Command::Upload { overwrite, .. } | Command::Download { overwrite, .. } => {
                    *overwrite = true
                }
                _ => unreachable!(),
            }
            self.state = TransferState::Queued(command);
        }
    }
}

fn path_field(ui: &mut egui::Ui, label: &str, value: &mut String) {
    let label = ui.label(label);
    ui.add(design::input(
        egui::TextEdit::singleline(value).desired_width(f32::INFINITY),
    ))
    .labelled_by(label.id);
}

#[cfg(feature = "scp")]
fn protocol_choice(ui: &mut egui::Ui, protocol: &mut Protocol) {
    ui.horizontal_wrapped(|ui| {
        ui.radio_value(protocol, Protocol::Sftp, "SFTP");
        ui.radio_value(protocol, Protocol::Scp, "SCP (compatibilidade)");
    });
}

fn remote_name(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(regulus_ssh::files::valid_name)
        && !path.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_overwrite_confirmation_requeues_with_permission() {
        let pending = || Transfer {
            label: "Baixar".into(),
            state: TransferState::ConfirmOverwrite {
                command: Command::Download {
                    protocol: Protocol::Sftp,
                    remote: "/file".into(),
                    local: "file".into(),
                    overwrite: false,
                },
                destination: "file".into(),
            },
            refresh: false,
        };
        let mut cancelled = pending();
        cancelled.resolve_overwrite(false);
        assert!(matches!(cancelled.state, TransferState::Finished(_)));
        let mut confirmed = pending();
        confirmed.resolve_overwrite(true);
        assert!(matches!(
            confirmed.state,
            TransferState::Queued(Command::Download {
                overwrite: true,
                ..
            })
        ));
    }

    #[test]
    fn dropped_files_are_not_queued_until_confirmed_and_keep_their_destination() {
        let mut panel = FilePanel {
            directory: Some(Directory {
                path: "/first".into(),
                entries: vec![],
            }),
            ..Default::default()
        };
        panel.stage_dropped(vec![PathBuf::from("local/file.txt")]);
        assert!(panel.queue.is_empty());
        panel.directory.as_mut().unwrap().path = "/second".into();
        panel.confirm_dropped();
        assert!(matches!(
            &panel.queue[0].state,
            TransferState::Queued(Command::Upload { remote, protocol: Protocol::Sftp, .. })
                if remote == "/first/file.txt"
        ));
        assert!(panel.dropped.is_empty());
    }
}
