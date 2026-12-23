use std::{path::PathBuf, time::Duration};

use eframe::egui;
use regulus_ssh::files::{
    Client, Command, Directory, Error, Progress, Protocol, Request, Response, is_connection_error,
    remote_child,
};
use tokio::sync::oneshot::error::TryRecvError;

use crate::{
    design::{self, icons},
    preferences::Preferences,
};

const QUEUE_LIMIT: usize = 64;
const PATH_MIN_WIDTH: f32 = 80.0;
const TOOLBAR_ACTIONS_WIDTH: f32 = 140.0;
const SPLITTER_WIDTH: f32 = 12.0;

pub struct FilePanel {
    pub open: bool,
    directory: Option<Directory>,
    address: String,
    editing_address: bool,
    address_field: Option<egui::Id>,
    selected_file: Option<String>,
    loaded: bool,
    pending: Option<Request>,
    queue: Vec<Transfer>,
    dialog: Option<Dialog>,
    dropped: Vec<(PathBuf, String)>,
    message: Option<String>,
    confirm_overwrite: bool,
    splitter_offset: Option<f32>,
}

impl Default for FilePanel {
    fn default() -> Self {
        Self {
            open: true,
            directory: None,
            address: ".".into(),
            editing_address: false,
            address_field: None,
            selected_file: None,
            loaded: false,
            pending: None,
            queue: Vec::new(),
            dialog: None,
            dropped: Vec::new(),
            message: None,
            confirm_overwrite: true,
            splitter_offset: None,
        }
    }
}

struct Transfer {
    label: String,
    state: TransferState,
    refresh: bool,
}

enum TransferState {
    Folder(Vec<Transfer>),
    Interrupted(Command),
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
    Completed(String, Progress),
}

#[derive(Default)]
pub struct BatchProgress {
    pub finished: usize,
    pub files: usize,
    pub bytes: u64,
    pub total: u64,
    pub running: bool,
    pub interrupted: bool,
    pub conflict: Option<String>,
    pub error: Option<String>,
}

enum Dialog {
    Upload {
        local: String,
        remote: String,
        #[cfg(feature = "scp")]
        protocol: Protocol,
    },
    Download {
        folder: bool,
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
            || !self.dropped.is_empty()
            || self
                .queue
                .iter()
                .flat_map(Transfer::items)
                .any(|transfer| matches!(transfer.state, TransferState::ConfirmOverwrite { .. }))
    }

    pub fn changed_server(&mut self) {
        for transfer in self.queue.iter_mut().flat_map(Transfer::items_mut) {
            if !transfer.ended() {
                transfer.state = TransferState::Finished("O destino SSH mudou.".into());
            }
        }
        self.disconnected();
    }

    pub fn disconnected(&mut self) {
        self.editing_address = false;
        self.selected_file = None;
        self.pending = None;
        self.dialog = None;
        self.dropped.clear();
        self.directory = None;
        self.address = ".".into();
        self.loaded = false;
        self.message = None;
        for transfer in self.queue.iter_mut().flat_map(Transfer::items_mut) {
            if let TransferState::Running {
                request,
                command,
                cancelling,
            } = &mut transfer.state
            {
                if matches!(request.result.try_recv(), Ok(Ok(Response::Done))) {
                    let progress = *request.progress.borrow();
                    transfer.state = TransferState::Completed("Concluída".into(), progress);
                } else if *cancelling || !command.can_resume() {
                    transfer.state = TransferState::Finished("Conexão encerrada.".into());
                } else {
                    transfer.state = TransferState::Queued(command.clone());
                }
            } else if let TransferState::Interrupted(command) = &transfer.state {
                transfer.state = TransferState::Queued(command.clone());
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
                            if self
                                .directory
                                .as_ref()
                                .is_none_or(|old| old.path != directory.path)
                            {
                                self.selected_file = None;
                            }
                            self.address = directory.path.clone();
                            self.directory = Some(directory);
                        }
                        Ok(Response::Done) => self.reload(client),
                        Ok(Response::Folder(_)) => unreachable!(),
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
        for transfer in self.queue.iter_mut().flat_map(Transfer::items_mut) {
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
            if !*cancelling
                && command.can_resume()
                && result.as_ref().is_err_and(is_connection_error)
            {
                transfer.state = TransferState::Interrupted(command.clone());
                continue;
            }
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
                    } | Command::SftpTransfer { .. }
                )
            {
                transfer.state = TransferState::ConfirmOverwrite {
                    command: command.clone(),
                    destination: destination.clone(),
                };
                ctx.request_repaint();
                continue;
            }
            let completion = match command {
                Command::SftpTransfer { resume, .. } => resume
                    .status()
                    .map(|status| format!("{status} · Concluída")),
                _ => None,
            };
            let progress = *request.progress.borrow();
            transfer.state = match result {
                Ok(Response::Folder(items)) => {
                    refresh |= transfer.refresh;
                    transfer.state = TransferState::Folder(
                        items
                            .into_iter()
                            .map(|(label, result)| Transfer {
                                label,
                                state: match result {
                                    Ok(command) => TransferState::Queued(command),
                                    Err(error) => TransferState::Finished(error.to_string()),
                                },
                                refresh: transfer.refresh,
                            })
                            .collect(),
                    );
                    continue;
                }
                Ok(_) => {
                    refresh |= transfer.refresh;
                    TransferState::Completed(
                        completion.unwrap_or_else(|| "Concluída".into()),
                        progress,
                    )
                }
                Err(error) => TransferState::Finished(error.to_string()),
            };
        }
        if refresh && self.pending.is_none() {
            self.reload(client);
        }
        if self.pending.is_none()
            && !self.queue.iter().flat_map(Transfer::items).any(|t| {
                matches!(
                    t.state,
                    TransferState::Running { .. } | TransferState::ConfirmOverwrite { .. }
                )
            })
            && let Some(transfer) = self
                .queue
                .iter_mut()
                .flat_map(Transfer::items_mut)
                .find(|t| matches!(t.state, TransferState::Queued(_)))
            && let TransferState::Queued(command) =
                std::mem::replace(&mut transfer.state, TransferState::Finished(String::new()))
        {
            let command = command.resumable();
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
                .flat_map(Transfer::items)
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

    pub fn for_batch(commands: Vec<(String, Command)>) -> Self {
        Self {
            open: false,
            queue: commands
                .into_iter()
                .map(|(label, command)| Transfer {
                    label,
                    state: TransferState::Queued(command),
                    refresh: false,
                })
                .collect(),
            ..Self::default()
        }
    }

    pub fn batch_progress(&self) -> BatchProgress {
        let mut status = BatchProgress::default();
        for transfer in self.queue.iter().flat_map(Transfer::items) {
            let progress = match &transfer.state {
                TransferState::Completed(_, progress) => {
                    status.finished += 1;
                    *progress
                }
                TransferState::Finished(error) => {
                    status.finished += 1;
                    status
                        .error
                        .get_or_insert_with(|| format!("{}: {error}", transfer.label));
                    Progress::default()
                }
                TransferState::Running { request, .. } => {
                    status.running = true;
                    *request.progress.borrow()
                }
                TransferState::ConfirmOverwrite { destination, .. } => {
                    status.conflict = Some(destination.clone());
                    Progress::default()
                }
                TransferState::Interrupted(_) => {
                    status.interrupted = true;
                    Progress::default()
                }
                _ => Progress::default(),
            };
            status.files += 1;
            status.bytes = status.bytes.saturating_add(progress.bytes);
            status.total = status
                .total
                .saturating_add(progress.total.unwrap_or(progress.bytes));
        }
        status
    }

    pub fn poll_batch(
        &mut self,
        ctx: &egui::Context,
        client: Option<&Client>,
        confirm_overwrite: bool,
    ) {
        self.apply_batch_overwrite_policy(confirm_overwrite);
        self.poll(ctx, client);
    }

    fn apply_batch_overwrite_policy(&mut self, confirm_overwrite: bool) {
        if self.confirm_overwrite == confirm_overwrite {
            return;
        }
        self.confirm_overwrite = confirm_overwrite;
        if !confirm_overwrite {
            for transfer in self.queue.iter_mut().flat_map(Transfer::items_mut) {
                if let TransferState::ConfirmOverwrite { destination, .. } = &transfer.state {
                    transfer.state = TransferState::Finished(
                        Error::DestinationExists(destination.clone()).to_string(),
                    );
                }
            }
        }
    }

    pub fn cancel_batch(&mut self) {
        self.queue
            .iter_mut()
            .flat_map(Transfer::items_mut)
            .for_each(Transfer::cancel);
    }

    pub fn confirm_batch_overwrite(&mut self, confirm: bool) {
        if let Some(transfer) = self
            .queue
            .iter_mut()
            .flat_map(Transfer::items_mut)
            .find(|transfer| matches!(transfer.state, TransferState::ConfirmOverwrite { .. }))
        {
            transfer.resolve_overwrite(confirm);
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        client: Option<&Client>,
        enabled: bool,
        preferences: &mut Preferences,
    ) {
        self.address_field = None;
        self.confirm_overwrite = preferences.confirm_overwrite;
        let id = ui.make_persistent_id("ssh-files");
        if enabled && self.show_overwrite(ui.ctx(), id) {
            return;
        }
        if !self.open {
            return;
        }
        let Some(client) = client else { return };
        let width = self.splitter(
            ui,
            id.with("splitter"),
            enabled,
            &mut preferences.sftp_panel_width,
        );
        if enabled && !self.has_dialog() {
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
            .show_separator_line(false)
            .exact_width(width)
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().widgets.noninteractive.bg_fill)
                    .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                    .corner_radius(10)
                    .inner_margin(12)
                    .outer_margin(egui::Margin {
                        left: SPLITTER_WIDTH as i8,
                        ..egui::Margin::ZERO
                    }),
            )
            .show_inside(ui, |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    let short = ui.available_height() < 140.0;
                    if short {
                        ui.spacing_mut().scroll = egui::style::ScrollStyle {
                            dormant_handle_opacity: 0.8,
                            ..egui::style::ScrollStyle::solid()
                        };
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("panel-content")
                        .min_scrolled_height(0.0)
                        .auto_shrink([false, false])
                        .wheel_scroll_multiplier(egui::vec2(1.0, if short { 0.5 } else { 1.0 }))
                        .show(ui, |ui| self.content(ui, client));
                })
            });
        if enabled {
            if self.dropped.is_empty() {
                self.show_dialog(ui, id, client);
            } else {
                self.show_dropped(ui.ctx(), id);
            }
        }
    }

    fn splitter(
        &mut self,
        ui: &egui::Ui,
        id: egui::Id,
        enabled: bool,
        preferred: &mut Option<u16>,
    ) -> f32 {
        let area = ui.available_rect_before_wrap();
        let available = area.width();
        let min = (available * 0.60).min(184.0);
        let max = (available - (available * 0.40).min(260.0)).min(720.0);
        let auto = (available * 0.46).min(464.0);
        let mut width = preferred.map_or(auto, f32::from).clamp(min, max.max(min));
        let center = |width| area.right() - width + SPLITTER_WIDTH * 0.5;
        let hit = egui::Rect::from_center_size(
            egui::pos2(center(width), area.center().y),
            egui::vec2(SPLITTER_WIDTH, area.height()),
        );
        let draggable = enabled && max - min >= 1.0;
        let response = ui.interact(
            hit,
            id,
            if draggable {
                egui::Sense::drag()
            } else {
                egui::Sense::hover()
            },
        );
        let dragging = response.dragged_by(egui::PointerButton::Primary);
        let stopped = response.drag_stopped_by(egui::PointerButton::Primary);
        if response.drag_started_by(egui::PointerButton::Primary) {
            self.splitter_offset = ui
                .input(|input| input.pointer.press_origin())
                .map(|origin| origin.x - center(width));
        }
        if draggable
            && (dragging || stopped)
            && let Some(offset) = self.splitter_offset
            && let Some(pointer) = response.interact_pointer_pos()
        {
            width = (area.right() + SPLITTER_WIDTH * 0.5 + offset - pointer.x).clamp(min, max);
            if stopped {
                *preferred = Some(width.round() as u16);
            }
        }
        if !dragging {
            self.splitter_offset = None;
        }
        let highlighted = draggable && (response.hovered() || dragging);
        if highlighted {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let visuals = ui.visuals();
        let stroke = if highlighted {
            egui::Stroke::new(2.0_f32, visuals.hyperlink_color)
        } else {
            visuals.widgets.noninteractive.bg_stroke
        };
        ui.painter().vline(center(width), area.y_range(), stroke);
        let grip = egui::Rect::from_center_size(
            egui::pos2(center(width), area.center().y),
            egui::vec2(10.0, area.height().min(34.0)),
        );
        ui.painter().rect(
            grip,
            5,
            visuals.selection.bg_fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            grip.center(),
            egui::Align2::CENTER_CENTER,
            icons::DOTS_SIX_VERTICAL,
            egui::FontId::proportional(9.0),
            visuals.hyperlink_color,
        );
        width
    }

    fn show_overwrite(&mut self, ctx: &egui::Context, id: egui::Id) -> bool {
        let Some(transfer) = self
            .queue
            .iter_mut()
            .flat_map(Transfer::items_mut)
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
            let command = if local.is_dir() {
                Command::SftpFolder {
                    local,
                    remote: remote.clone(),
                    upload: true,
                }
            } else {
                Command::Upload {
                    protocol: Protocol::Sftp,
                    overwrite: false,
                    local,
                    remote: remote.clone(),
                }
            };
            self.queue(format!("Enviar: {remote}"), command, true);
        }
    }

    fn content(&mut self, ui: &mut egui::Ui, client: &Client) {
        let compact = ui.available_width() < PATH_MIN_WIDTH + TOOLBAR_ACTIONS_WIDTH;
        ui.horizontal(|ui| {
            if compact {
                ui.spacing_mut().interact_size.y = 26.0;
                ui.spacing_mut().button_padding = egui::vec2(4.0, 2.0);
            }
            ui.allocate_ui_with_layout(
                egui::vec2((ui.available_width() - 43.0).max(0.0), 26.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new("Arquivos remotos").strong())
                            .truncate(),
                    )
                    .on_hover_text("Arquivos remotos");
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, icons::X, "Fechar painel SFTP", true) {
                    self.open = false;
                }
            });
        });
        let available = self.pending.is_none()
            && !self
                .queue
                .iter()
                .any(|t| matches!(t.state, TransferState::Running { .. }));
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if compact {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.spacing_mut().button_padding.y = 2.0;
            }
            ui.spacing_mut().button_padding.x = 4.0;
            ui.spacing_mut().interact_size.y = 26.0;
            let width = path_width(ui.available_width());
            if self.editing_address {
                let field = ui.add_enabled(
                    available,
                    egui::TextEdit::singleline(&mut self.address)
                        .margin(egui::Margin::symmetric(4, 2))
                        .desired_width((width - 8.0).max(0.0))
                        .min_size(egui::vec2(0.0, 26.0)),
                );
                if available {
                    self.address_field = Some(field.id);
                }
                if field.lost_focus() {
                    self.editing_address = false;
                    if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                        action = Some(Command::List(self.address.clone()));
                    } else if let Some(directory) = &self.directory {
                        self.address.clone_from(&directory.path);
                    }
                } else if !field.has_focus() {
                    field.request_focus();
                }
            } else {
                let label = path_tail(ui, &self.address, (width - 14.0).max(0.0));
                if ui
                    .add_enabled(
                        available,
                        egui::Button::new(label)
                            .min_size(egui::vec2(width, 26.0))
                            .truncate(),
                    )
                    .on_hover_text(format!("{} · Editar caminho", self.address))
                    .clicked()
                {
                    self.editing_address = true;
                }
            }
            if icon_button(
                ui,
                icons::ARROW_UP,
                "Pasta superior",
                available && self.directory.is_some(),
            ) && let Some(dir) = &self.directory
            {
                action = Some(Command::List(format!(
                    "{}/..",
                    dir.path.trim_end_matches('/')
                )));
            }
            if icon_button(ui, icons::ARROW_CLOCKWISE, "Atualizar", available) {
                action = Some(Command::List(self.address.clone()));
            }
            if icon_button(
                ui,
                icons::FOLDER_PLUS,
                "Nova pasta",
                available && self.directory.is_some(),
            ) {
                self.dialog = Some(Dialog::Folder(String::new()));
            }
            let remote = self.directory.as_ref().map_or_else(String::new, |dir| {
                format!("{}/", dir.path.trim_end_matches('/'))
            });
            if icon_button(ui, icons::UPLOAD_SIMPLE, "Enviar arquivo ou pasta", true) {
                self.dialog = Some(Dialog::Upload {
                    local: String::new(),
                    remote: remote.clone(),
                    #[cfg(feature = "scp")]
                    protocol: Protocol::Sftp,
                });
            }
            if icon_button(ui, icons::DOWNLOAD_SIMPLE, "Baixar arquivo", true) {
                self.dialog = Some(Dialog::Download {
                    folder: false,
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
        let columns = FileColumns::new(ui.available_width());
        columns.header(ui);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if let Some(directory) = &self.directory {
                for entry in &directory.entries {
                    let Some(path) = remote_child(&directory.path, &entry.name) else {
                        continue;
                    };
                    let is_dir = entry.kind.is_dir();
                    ui.push_id(&entry.name, |ui| {
                        let (row, more) =
                            columns.row(ui, entry, self.selected_file.as_ref() == Some(&path));
                        if row.clicked() || row.secondary_clicked() || more.clicked() {
                            self.selected_file = Some(path.clone());
                        }
                        let mut menu = |ui: &mut egui::Ui| {
                            ui.set_width(164.0);
                            if (is_dir || entry.kind.is_file() || entry.kind.is_symlink())
                                && design::menu_item(ui, icons::DOWNLOAD_SIMPLE, "Baixar…")
                                    .clicked()
                            {
                                self.dialog = Some(Dialog::Download {
                                    folder: is_dir,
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
                            if available && design::menu_item(ui, icons::TRASH, "Apagar…").clicked()
                            {
                                self.dialog = Some(Dialog::Delete {
                                    path: path.clone(),
                                    directory: is_dir,
                                });
                                ui.close();
                            }
                        };
                        egui::Popup::menu(&more).width(164.0).show(&mut menu);
                        egui::Popup::context_menu(&row).width(164.0).show(menu);
                        if available && (is_dir || entry.kind.is_symlink()) && row.double_clicked()
                        {
                            action = Some(Command::List(path));
                        }
                    });
                }
            } else {
                #[cfg(feature = "scp")]
                ui.weak("Sem listagem SFTP. SCP está disponível nos diálogos de transferência.");
                #[cfg(not(feature = "scp"))]
                ui.weak("Sem listagem SFTP.");
            }
        });
        if let Some(action) = action {
            self.request(client, action);
        }
        let queue_height_id = ui.id().with("queue-height");
        let previous_height = ui.data(|data| data.get_temp::<f32>(queue_height_id));
        if let Some(height) = previous_height {
            ui.add_space((ui.available_height() - height).max(0.0));
        }
        let start = ui.cursor().top();
        ui.separator();
        self.show_queue(ui);
        let height = ui.cursor().top() - start;
        if previous_height != Some(height) {
            ui.data_mut(|data| data.insert_temp(queue_height_id, height));
            ui.ctx().request_repaint();
        }
    }

    pub fn path_has_focus(&self, ctx: &egui::Context) -> bool {
        self.address_field
            .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
    }

    fn show_queue(&mut self, ui: &mut egui::Ui) {
        let mut clear = |ui: &mut egui::Ui| {
            if ui.link("Limpar encerradas").clicked() {
                self.queue.retain(|t| !t.ended());
            }
        };
        let compact = ui.available_width() < 320.0;
        if compact {
            ui.vertical(|ui| {
                ui.strong("Transferências");
                clear(ui);
            });
        } else {
            ui.horizontal(|ui| {
                ui.strong("Transferências");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), clear);
            });
        }
        for transfer in &mut self.queue {
            if let TransferState::Folder(children) = &mut transfer.state {
                ui.horizontal_wrapped(|ui| {
                    let done = children.iter().filter(|child| child.ended()).count();
                    ui.strong(&transfer.label);
                    ui.weak(format!("{done}/{} arquivos", children.len()));
                    if done < children.len() && ui.small_button("Cancelar pasta").clicked() {
                        for child in children.iter_mut() {
                            child.cancel();
                        }
                    }
                });
                for child in children {
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.vertical(|ui| child.show(ui, compact));
                    });
                }
            } else {
                transfer.show(ui, compact);
            }
        }
    }
}

impl Transfer {
    fn show(&mut self, ui: &mut egui::Ui, compact: bool) {
        let transfer = self;
        let name = format!(
            "{}  {}",
            if transfer.refresh {
                icons::UPLOAD_SIMPLE
            } else {
                icons::DOWNLOAD_SIMPLE
            },
            transfer.label
        );
        if compact {
            ui.add(egui::Label::new(&name).wrap());
        }
        ui.horizontal_wrapped(|ui| {
            if !compact {
                let name_width = ui.available_width() * 0.46;
                ui.add_sized([name_width, 26.0], egui::Label::new(&name).truncate())
                    .on_hover_text(&transfer.label);
            }
            match &mut transfer.state {
                TransferState::Queued(_) => {
                    ui.label("Na fila");
                    if ui.small_button("Cancelar").clicked() {
                        transfer.state = TransferState::Finished("Transferência cancelada.".into());
                    }
                }
                TransferState::Running {
                    request,
                    command,
                    cancelling,
                } => {
                    if let Command::SftpTransfer { resume, .. } = command
                        && let Some(status) = resume.status()
                    {
                        ui.weak(status);
                    }
                    let cancel_label = if *cancelling {
                        "Cancelando…"
                    } else {
                        "Cancelar"
                    };
                    let control_width = ui.fonts_mut(|fonts| {
                        fonts
                            .layout_no_wrap(
                                cancel_label.into(),
                                egui::TextStyle::Button.resolve(ui.style()),
                                ui.visuals().text_color(),
                            )
                            .size()
                            .x
                    }) + 2.0 * ui.spacing().button_padding.x
                        + ui.spacing().item_spacing.x;
                    show_transfer_progress(ui, *request.progress.borrow(), control_width);
                    if ui
                        .add_enabled(!*cancelling, egui::Button::new(cancel_label))
                        .clicked()
                    {
                        request.cancel();
                        *cancelling = true;
                    }
                }
                TransferState::Finished(text) | TransferState::Completed(text, _) => {
                    ui.label(text.as_str());
                }
                TransferState::ConfirmOverwrite { .. } => {
                    ui.weak("Aguardando confirmação");
                }
                TransferState::Interrupted(_) => {
                    ui.weak("Aguardando reconexão");
                    if ui.small_button("Cancelar").clicked() {
                        transfer.cancel();
                    }
                }
                TransferState::Folder(_) => unreachable!(),
            }
        });
    }
}

impl FilePanel {
    fn show_dropped(&mut self, ctx: &egui::Context, id: egui::Id) {
        let (_, remote) = &self.dropped[0];
        let directory = remote
            .rsplit_once('/')
            .map_or("/", |(dir, _)| if dir.is_empty() { "/" } else { dir });
        let modal = egui::Modal::new(id.with("dropped")).show(ctx, |ui| {
            ui.set_width(ctx.content_rect().width().min(404.0) - 24.0);
            ui.heading("Enviar arquivos ou pastas?");
            ui.label(format!("{} item(ns)", self.dropped.len()));
            ui.add(egui::Label::new(directory).truncate())
                .on_hover_text(directory);
            ui.horizontal_wrapped(|ui| {
                (
                    ui.button("Descartar").clicked(),
                    ui.add(design::primary(ui, "Confirmar envio")).clicked(),
                )
            })
            .inner
        });
        if modal.inner.1 {
            self.confirm_dropped();
            ctx.request_repaint();
        } else if modal.inner.0 || modal.should_close() {
            self.dropped.clear();
        }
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
                    ui.heading("Enviar arquivo ou pasta");
                    path_field(ui, "Caminho local", local);
                    path_field(ui, "Destino remoto (inclua o nome)", remote);
                    #[cfg(feature = "scp")]
                    {
                        protocol_choice(ui, protocol);
                        if *protocol == Protocol::Scp {
                            ui.label("SCP pode sobrescrever arquivos remotos e deixar arquivos parciais se interrompido.");
                        }
                    }
                    #[cfg(not(feature = "scp"))]
                    let protocol = &Protocol::Sftp;
                    let command = (!local.is_empty() && remote_name(remote)).then(|| {
                        let local = PathBuf::from(&*local);
                        if *protocol == Protocol::Sftp && local.is_dir() {
                            return Command::SftpFolder { local, remote: remote.clone(), upload: true };
                        }
                        Command::Upload {
                            protocol: *protocol,
                            local,
                            remote: remote.clone(),
                            overwrite: false,
                        }
                    });
                    (command, "Adicionar à fila")
                }
                Dialog::Download {
                    folder,
                    remote,
                    local,
                    #[cfg(feature = "scp")]
                    protocol,
                } => {
                    let folder = *folder;
                    ui.heading(if folder { "Baixar pasta" } else { "Baixar arquivo" });
                    if folder {
                        ui.label(remote.trim_end_matches('/'));
                    } else {
                        path_field(ui, "Arquivo remoto", remote);
                    }
                    path_field(ui, "Destino local (inclua o nome)", local);
                    #[cfg(feature = "scp")]
                    if !folder {
                        protocol_choice(ui, protocol);
                    }
                    #[cfg(not(feature = "scp"))]
                    let protocol = &Protocol::Sftp;
                    let command = (!local.is_empty() && remote_name(remote)).then(|| {
                        if folder {
                            return Command::SftpFolder {
                                local: PathBuf::from(&*local),
                                remote: remote.clone(),
                                upload: false,
                            };
                        }
                        Command::Download {
                            protocol: *protocol,
                            remote: remote.clone(),
                            local: PathBuf::from(&*local),
                            overwrite: false,
                        }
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
                Command::SftpFolder {
                    local,
                    remote,
                    upload,
                } => {
                    let upload = *upload;
                    let label = if upload {
                        format!(
                            "{}  Enviar pasta: {}",
                            icons::FOLDER,
                            local
                                .file_name()
                                .unwrap_or(local.as_os_str())
                                .to_string_lossy()
                        )
                    } else {
                        format!(
                            "{}  Baixar pasta: {}",
                            icons::FOLDER,
                            remote.rsplit('/').next().unwrap_or(remote)
                        )
                    };
                    self.queue(label, command, upload);
                }
                _ => self.request(client, command),
            }
            ui.ctx().request_repaint();
        } else if !cancel && !dismiss {
            self.dialog = Some(dialog);
        }
    }
}

fn show_transfer_progress(ui: &mut egui::Ui, progress: Progress, control_width: f32) {
    match progress.total {
        Some(total) if progress.bytes >= total => {
            ui.label("Finalizando…")
                .on_hover_text(format!("{} / {total} B", progress.bytes));
        }
        Some(total) => {
            let percent = u128::from(progress.bytes) * 100 / u128::from(total);
            ui.add(
                egui::ProgressBar::new((progress.bytes as f64 / total as f64) as f32)
                    .text(format!("{percent}%"))
                    .desired_width((ui.available_width() - control_width).max(40.0)),
            )
            .on_hover_text(format!("{} / {total} B", progress.bytes));
        }
        None if progress.bytes != 0 => {
            ui.label(format!("{} B", progress.bytes));
        }
        None => {
            ui.label("Preparando…");
        }
    }
}

impl Transfer {
    fn items(&self) -> impl Iterator<Item = &Transfer> {
        match &self.state {
            TransferState::Folder(children) => children.iter(),
            _ => std::slice::from_ref(self).iter(),
        }
    }

    fn items_mut(&mut self) -> impl Iterator<Item = &mut Transfer> {
        if !matches!(self.state, TransferState::Folder(_)) {
            return std::slice::from_mut(self).iter_mut();
        }
        let TransferState::Folder(children) = &mut self.state else {
            unreachable!()
        };
        children.iter_mut()
    }

    fn ended(&self) -> bool {
        self.items().all(|item| {
            matches!(
                item.state,
                TransferState::Finished(_) | TransferState::Completed(..)
            )
        })
    }

    fn cancel(&mut self) {
        match &mut self.state {
            TransferState::Running {
                request,
                cancelling,
                ..
            } => {
                request.cancel();
                *cancelling = true;
            }
            TransferState::Queued(_)
            | TransferState::Interrupted(_)
            | TransferState::ConfirmOverwrite { .. } => {
                self.state = TransferState::Finished("Transferência cancelada.".into());
            }
            _ => {}
        }
    }

    fn resolve_overwrite(&mut self, confirm: bool) {
        let previous = std::mem::replace(
            &mut self.state,
            TransferState::Finished("Sobrescrita cancelada.".into()),
        );
        if let TransferState::ConfirmOverwrite { mut command, .. } = previous
            && confirm
        {
            match &mut command {
                Command::Upload { overwrite, .. }
                | Command::Download { overwrite, .. }
                | Command::SftpTransfer { overwrite, .. } => *overwrite = true,
                _ => unreachable!(),
            }
            self.state = TransferState::Queued(command);
        }
    }
}

fn icon_button(ui: &mut egui::Ui, icon: &str, label: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(icon).min_size(egui::vec2(25.0, 26.0)),
    )
    .on_hover_text(label)
    .clicked()
}

fn path_width(available: f32) -> f32 {
    let inline = available - TOOLBAR_ACTIONS_WIDTH;
    if inline >= PATH_MIN_WIDTH {
        inline
    } else {
        available
    }
}

fn path_tail(ui: &egui::Ui, path: &str, width: f32) -> String {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let fits = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.into(), font.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
            <= width
    };
    if fits(path) {
        return path.into();
    }
    let mut offsets: Vec<_> = path.char_indices().map(|(i, _)| i).collect();
    offsets.push(path.len());
    let index = offsets.partition_point(|&i| !fits(&format!("…{}", &path[i..])));
    offsets
        .get(index)
        .map_or_else(String::new, |&i| format!("…{}", &path[i..]))
}

struct FileColumns {
    name: f32,
    size: f32,
    date: f32,
}

impl FileColumns {
    fn new(width: f32) -> Self {
        let available = (width - 28.0).max(0.0);
        let size = (available * 0.23).min(76.0);
        let date = (available * 0.37).min(116.0);
        Self {
            name: available - size - date,
            size,
            date,
        }
    }

    fn header(&self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(self.name + self.size + self.date, 24.0),
            egui::Sense::hover(),
        );
        self.paint(
            ui,
            rect,
            [
                &format!("Nome {}", icons::CARET_UP),
                "Tamanho",
                "Modificado",
            ],
            ui.visuals().weak_text_color(),
        );
    }

    fn row(
        &self,
        ui: &mut egui::Ui,
        entry: &regulus_ssh::files::Entry,
        selected: bool,
    ) -> (egui::Response, egui::Response) {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(self.name + self.size + self.date + 28.0, 32.0),
            egui::Sense::hover(),
        );
        let split = rect.right() - 28.0;
        let row = ui.interact(
            egui::Rect::from_min_max(rect.min, egui::pos2(split, rect.bottom())),
            ui.id().with("file"),
            egui::Sense::click(),
        );
        row.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                ui.is_enabled(),
                selected,
                &entry.name,
            )
        });
        let more = ui
            .interact(
                egui::Rect::from_min_max(egui::pos2(split, rect.top()), rect.max),
                ui.id().with("more"),
                egui::Sense::click(),
            )
            .on_hover_text("Ações do arquivo");
        more.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                "Ações do arquivo",
            )
        });
        let visual = ui.style().interact_selectable(&row, selected);
        if row.hovered() || row.has_focus() || more.hovered() || more.has_focus() || selected {
            ui.painter().rect_filled(
                rect,
                5,
                if more.hovered() || more.has_focus() {
                    ui.style().interact(&more).weak_bg_fill
                } else {
                    visual.weak_bg_fill
                },
            );
        }
        let icon = if entry.kind.is_dir() {
            icons::FOLDER_SIMPLE
        } else {
            icons::FILE
        };
        let name = format!("{icon}  {}", entry.name);
        let size = if entry.kind.is_dir() {
            None
        } else {
            entry.size
        }
        .map_or_else(|| "—".into(), |v| format!("{v} B"));
        self.paint(
            ui,
            rect,
            [&name, &size, &modified_label(entry.modified)],
            visual.text_color(),
        );
        ui.painter().text(
            more.rect.center(),
            egui::Align2::CENTER_CENTER,
            icons::DOTS_THREE,
            egui::TextStyle::Body.resolve(ui.style()),
            visual.text_color(),
        );
        (row.on_hover_text(&entry.name), more)
    }

    fn paint(&self, ui: &egui::Ui, rect: egui::Rect, text: [&str; 3], color: egui::Color32) {
        let mut x = rect.left();
        for (width, text) in [self.name, self.size, self.date].into_iter().zip(text) {
            let galley = ui.painter().layout(
                text.into(),
                egui::TextStyle::Small.resolve(ui.style()),
                color,
                f32::INFINITY,
            );
            let pos = egui::pos2(x + 6.0, rect.center().y - galley.size().y / 2.0);
            let cell = egui::Rect::from_min_max(
                egui::pos2(x, rect.top()),
                egui::pos2(x + width - 2.0, rect.bottom()),
            );
            ui.painter()
                .with_clip_rect(cell.intersect(ui.clip_rect()))
                .galley(pos, galley, color);
            x += width;
        }
    }
}

fn modified_label(timestamp: Option<u32>) -> String {
    timestamp
        .and_then(|timestamp| time::OffsetDateTime::from_unix_timestamp(timestamp.into()).ok())
        .map_or_else(
            || "—".into(),
            |date| {
                format!(
                    "{:02}/{:02}/{:04} {:02}:{:02}",
                    date.day(),
                    u8::from(date.month()),
                    date.year(),
                    date.hour(),
                    date.minute()
                )
            },
        )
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
    #[test]
    fn remote_modified_dates_use_utc_and_allow_missing_metadata() {
        assert_eq!(modified_label(Some(1_767_225_600)), "01/01/2026 00:00");
        assert_eq!(modified_label(None), "—");
    }

    #[test]
    fn a_long_path_keeps_its_tail_and_unicode_boundaries() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let path = "/produção/rede/servidores/backup.txt";
                assert_eq!(path_tail(ui, path, 500.0), path);
                let shortened = path_tail(ui, path, 90.0);
                assert!(shortened.starts_with('…'));
                assert!(shortened.ends_with("/backup.txt"));
            });
        });
    }

    #[test]
    fn sftp_path_fills_the_line_when_the_actions_do_not_fit() {
        assert_eq!(path_width(112.0), 112.0);
        assert_eq!(path_width(214.0), 214.0);
        assert_eq!(path_width(440.0), 300.0);
    }

    use super::*;

    #[test]
    fn narrow_queue_wraps_labels_and_keeps_finalizing_distinct_from_complete() {
        let ctx = egui::Context::default();
        let filename = "relatorio-de-backup-com-um-nome-bem-comprido.tar.gz";
        let status = "Não foi possível salvar no diretório escolhido.";
        let mut panel = FilePanel {
            queue: vec![Transfer {
                label: filename.into(),
                state: TransferState::Finished(status.into()),
                refresh: true,
            }],
            ..Default::default()
        };
        let total = 2 * 1024 * 1024 * 1024;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(175.0, 320.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    panel.show_queue(ui);
                    show_transfer_progress(
                        ui,
                        Progress {
                            bytes: total - 1,
                            total: Some(total),
                        },
                        65.0,
                    );
                    show_transfer_progress(
                        ui,
                        Progress {
                            bytes: total,
                            total: Some(total),
                        },
                        65.0,
                    );
                });
            },
        );
        let labels = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some((text, shape.clip_rect)),
                _ => None,
            })
            .collect::<Vec<_>>();
        for label in [filename, status] {
            let (text, clip) = labels
                .iter()
                .find(|(text, _)| text.galley.text().contains(label))
                .unwrap();
            assert!(text.galley.rows.len() > 1);
            assert!(
                clip.expand(1.0)
                    .contains_rect(text.galley.rect.translate(text.pos.to_vec2()))
            );
        }
        for label in ["99%", "Finalizando…"] {
            assert!(labels.iter().any(|(text, _)| text.galley.text() == label));
        }
    }

    fn test_connection() -> (regulus_ssh::SshClient, regulus_ssh::Connection) {
        use regulus_core::{ConnectionSettings, SshAuth, SshSettings};
        use regulus_ssh::{KnownHosts, Size, SshClient};

        let client = SshClient::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let connection = client.connect(
            SshSettings {
                connection: ConnectionSettings {
                    host: "127.0.0.1".into(),
                    port: 0,
                    username: Some("tester".into()),
                },
                auth: SshAuth::Agent,
                keepalive_seconds: 30,
                compression: false,
                startup_command: None,
                remote_monitor: false,
                jump_hosts: Vec::new(),
                tunnels: Vec::new(),
            },
            None,
            KnownHosts {
                openssh: None,
                regulus: dir.path().join("known_hosts"),
            },
            Size::default(),
            || {},
        );
        (client, connection)
    }

    #[test]
    fn download_file_shows_an_editable_remote_path_with_a_directory_prefix() {
        let (_client, connection) = test_connection();
        let mut panel = FilePanel {
            dialog: Some(Dialog::Download {
                folder: false,
                remote: "/remote/".into(),
                local: String::new(),
                #[cfg(feature = "scp")]
                protocol: Protocol::Sftp,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut frame = || {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        panel.show_dialog(ui, egui::Id::new("download"), &connection.files);
                    });
                },
            )
        };
        let _ = frame();
        let output = frame();
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Arquivo remoto"
        )));
    }

    #[test]
    fn dragging_sftp_splitter_resizes_terminal_and_saves_only_on_release() {
        let (_client, connection) = test_connection();
        let mut panel = FilePanel::default();
        let mut preferences = Preferences {
            sftp_panel_width: Some(350),
            ..Preferences::default()
        };
        let mut terminal = crate::terminal::Terminal::default();
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut frame = |width, events| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        panel.show(ui, Some(&connection.files), true, &mut preferences);
                        terminal.show(ui, false, true, true, false, preferences);
                    });
                },
            );
            (
                terminal.size.cols,
                preferences.sftp_panel_width,
                output.platform_output.cursor_icon,
            )
        };
        let start = egui::pos2(548.0, 240.0);
        let end = egui::pos2(428.0, start.y);
        let mouse = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(900.0, vec![]);
        let (before, _, cursor) = frame(900.0, vec![egui::Event::PointerMoved(start)]);
        assert_eq!(cursor, egui::CursorIcon::ResizeHorizontal);
        frame(900.0, vec![mouse(start, true)]);
        let (during, preference, _) = frame(900.0, vec![egui::Event::PointerMoved(end)]);
        assert!(during < before);
        assert_eq!(preference, Some(350));
        let (after, preference, _) = frame(900.0, vec![mouse(end, false)]);
        assert_eq!(after, during);
        assert_eq!(preference, Some(470));
        let (narrow, preference, _) = frame(320.0, vec![]);
        assert!(narrow >= 8, "terminal should remain usable: {narrow} cols");
        assert_eq!(preference, Some(470));
        assert_eq!(frame(900.0, vec![]).0, after);
    }

    #[test]
    fn editing_the_sftp_path_keeps_keyboard_zoom_in_the_terminal() {
        let (_client, connection) = test_connection();
        let mut panel = FilePanel {
            editing_address: true,
            ..FilePanel::default()
        };
        let mut terminal = crate::terminal::Terminal::default();
        let ctx = egui::Context::default();
        design::install(&ctx);
        let key = |key| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
        };
        let mut draw = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        panel.show(
                            ui,
                            Some(&connection.files),
                            true,
                            &mut Preferences::default(),
                        );
                        terminal.show(
                            ui,
                            false,
                            true,
                            true,
                            panel.path_has_focus(ui.ctx()),
                            crate::preferences::Preferences::default(),
                        );
                    });
                },
            );
            terminal.size.cols
        };
        draw(vec![]);
        let before = draw(vec![]);
        let zoomed = draw(vec![key(egui::Key::Equals)]);
        draw(vec![]);
        assert_eq!(ctx.zoom_factor(), 1.0, "zoom leaked out of the SSH tab");
        assert!(zoomed < before);
        assert_eq!(draw(vec![key(egui::Key::Minus)]), before);
        draw(vec![egui::Event::Text("teste".into())]);
        assert!(panel.address.contains("teste"));
    }

    #[test]
    fn last_transfer_can_be_cancelled_in_small_windows() {
        let (_client, connection) = test_connection();
        for (width, height) in [
            (480.0, 320.0),
            (480.0, 440.0),
            (600.0, 480.0),
            (760.0, 530.0),
        ] {
            let mut panel = FilePanel::default();
            for index in 0..12 {
                panel.queue(
                    format!("Arquivo {index}"),
                    Command::Download {
                        protocol: Protocol::Sftp,
                        remote: format!("/file-{index}"),
                        local: format!("file-{index}").into(),
                        overwrite: false,
                    },
                    false,
                );
            }
            let ctx = egui::Context::default();
            design::install(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            let mut frame = |events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::TopBottomPanel::top("test-toolbar")
                            .exact_height(106.0)
                            .show(ctx, |_| {});
                        egui::TopBottomPanel::bottom("test-status")
                            .exact_height(22.0)
                            .show(ctx, |_| {});
                        egui::SidePanel::left("test-navigation")
                            .exact_width(140.0)
                            .show(ctx, |_| {});
                        egui::CentralPanel::default().show(ctx, |ui| {
                            panel.show(
                                ui,
                                Some(&connection.files),
                                true,
                                &mut Preferences::default(),
                            );
                        });
                    },
                )
            };
            let pointer = egui::pos2(width - 52.0, height - 55.0);
            let _ = frame(vec![egui::Event::PointerMoved(pointer)]);
            let mut output = frame(vec![]);
            for _ in 0..5 {
                output = frame(vec![egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -750.0),
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            let cancel = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text)
                        if text.galley.text() == "Cancelar"
                            && shape
                                .clip_rect
                                .contains_rect(text.galley.rect.translate(text.pos.to_vec2())) =>
                    {
                        Some(text.galley.rect.center() + text.pos.to_vec2())
                    }
                    _ => None,
                })
                .max_by(|a, b| a.y.total_cmp(&b.y))
                .unwrap_or_else(|| panic!("no visible Cancelar at {width}×{height}"));
            let event = |pressed| egui::Event::PointerButton {
                pos: cancel,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = frame(vec![
                egui::Event::PointerMoved(cancel),
                event(true),
                event(false),
            ]);
            assert!(
                matches!(
                    panel.queue.last().unwrap().state,
                    TransferState::Finished(_)
                ),
                "last transfer was not reachable at {width}×{height}"
            );
        }
    }

    #[test]
    fn dropping_files_while_scrolled_allows_confirmation_without_scrolling_back() {
        let (_client, connection) = test_connection();
        let mut panel = FilePanel {
            directory: Some(Directory {
                path: "/remote".into(),
                entries: (0..50)
                    .map(|index| regulus_ssh::files::Entry {
                        name: format!("remote-{index}.txt"),
                        kind: 0o100644_u32.into(),
                        size: Some(50),
                        modified: None,
                    })
                    .collect(),
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        design::install(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 320.0));
        let mut frame = |events, dropped_files| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    dropped_files,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        panel.show(
                            ui,
                            Some(&connection.files),
                            true,
                            &mut Preferences::default(),
                        );
                    });
                },
            )
        };
        let _ = frame(
            vec![egui::Event::PointerMoved(egui::pos2(420.0, 215.0))],
            vec![],
        );
        let _ = frame(vec![], vec![]);
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -1500.0),
            modifiers: egui::Modifiers::NONE,
        };
        for _ in 0..4 {
            let _ = frame(vec![wheel.clone()], vec![]);
        }
        let _ = frame(
            vec![],
            vec![egui::DroppedFile {
                path: Some("local/file.txt".into()),
                ..Default::default()
            }],
        );
        let output = frame(vec![], vec![]);
        let confirm = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if text.galley.text() == "Confirmar envio"
                        && shape
                            .clip_rect
                            .contains_rect(text.galley.rect.translate(text.pos.to_vec2())) =>
                {
                    Some(text.galley.rect.center() + text.pos.to_vec2())
                }
                _ => None,
            })
            .expect("upload confirmation should be visible while scrolled down");
        assert!(screen.contains(confirm));
        let event = |pressed| egui::Event::PointerButton {
            pos: confirm,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = frame(
            vec![
                egui::Event::PointerMoved(confirm),
                event(true),
                event(false),
            ],
            vec![],
        );
        assert!(matches!(
            &panel.queue[0].state,
            TransferState::Queued(Command::Upload { remote, overwrite: false, .. })
                if remote == "/remote/file.txt"
        ));
        assert!(!panel.has_dialog());
    }

    #[test]
    fn batch_refuses_existing_destination_when_overwrite_is_disabled() {
        let mut batch = FilePanel::with_pending_overwrite();
        let ctx = egui::Context::default();
        batch.poll_batch(&ctx, None, true);
        assert_eq!(
            batch.batch_progress().conflict.as_deref(),
            Some("/old-server/sample")
        );

        batch.poll_batch(&ctx, None, false);
        batch.confirm_batch_overwrite(true);
        let status = batch.batch_progress();
        assert!(!batch.confirm_overwrite);
        assert_eq!(status.finished, 1);
        assert!(status.conflict.is_none());
        assert_eq!(
            status.error.as_deref(),
            Some("old upload: O destino já existe: /old-server/sample")
        );
    }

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
