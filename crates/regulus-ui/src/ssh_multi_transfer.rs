use std::{collections::HashSet, path::PathBuf};

use eframe::egui;
use regulus_core::{ConnectionSettings, Uuid};
use regulus_ssh::files::{Client, Command, Protocol, remote_child};

use crate::{design, ssh_files::FilePanel};

pub fn host_label(name: &str, connection: &ConnectionSettings) -> String {
    let host = &connection.host;
    let port = connection.port;
    let address = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    match &connection.username {
        Some(username) => format!("{name} · {username}@{address}"),
        None => format!("{name} · {address}"),
    }
}

#[derive(Default)]
pub struct MultiTransfer {
    pub open: bool,
    pub hosts: Vec<Host>,
    pub sources: Vec<PathBuf>,
    pub destination: String,
    selected: HashSet<Uuid>,
    error: Option<String>,
}

pub struct Batch {
    pub sources: Vec<PathBuf>,
    pub destination: String,
    pub selected: HashSet<Uuid>,
    pub commands: Vec<(String, Command)>,
}

pub struct Host {
    pub id: Uuid,
    name: String,
    queue: FilePanel,
    connected: bool,
    invalidated: bool,
}

impl Host {
    pub fn new(id: Uuid, name: String, commands: Vec<(String, Command)>) -> Self {
        Self {
            id,
            name,
            queue: FilePanel::for_batch(commands),
            connected: true,
            invalidated: false,
        }
    }

    pub fn disconnect(&mut self) {
        if self.connected {
            self.queue.disconnected();
            self.connected = false;
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context, client: Option<&Client>, confirm_overwrite: bool) {
        if client.is_some() {
            self.connected = true;
        } else {
            self.disconnect();
        }
        self.queue.poll_batch(ctx, client, confirm_overwrite);
    }

    pub fn invalidate(&mut self) {
        if !self.invalidated {
            self.invalidated = true;
            self.queue.changed_server();
        }
    }

    fn active(&self) -> bool {
        let status = self.queue.batch_progress();
        status.finished < status.files
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        let status = self.queue.batch_progress();
        let count = format!("{}/{} arquivos", status.finished, status.files);
        let label = if status.finished == status.files {
            if status.error.is_some() {
                "Falhou"
            } else {
                "Concluído"
            }
        } else if !self.connected || status.interrupted {
            "Aguardando reconexão"
        } else if status.conflict.is_some() {
            "Aguardando confirmação"
        } else if status.running {
            "Enviando"
        } else {
            "Na fila"
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(&self.name);
            ui.weak(format!("{label} · {count}"));
        });
        if let Some(error) = status.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if status.total > 0 {
            ui.add(
                egui::ProgressBar::new(status.bytes as f32 / status.total as f32)
                    .text(format!("{} de {} bytes", status.bytes, status.total)),
            );
        }
        if let Some(path) = status.conflict {
            ui.label(format!("Sobrescrever {path}?"));
            ui.horizontal_wrapped(|ui| {
                if ui.button("Não sobrescrever").clicked() {
                    self.queue.confirm_batch_overwrite(false);
                }
                if ui.add(design::primary(ui, "Sobrescrever")).clicked() {
                    self.queue.confirm_batch_overwrite(true);
                }
            });
        }
    }
}

impl MultiTransfer {
    pub fn show(&mut self, ctx: &egui::Context, connected: &[(Uuid, String)]) -> Option<Batch> {
        if !self.open {
            return None;
        }
        self.selected
            .retain(|id| connected.iter().any(|(host, _)| host == id));
        let modal = design::modal(ctx, egui::Id::new("ssh-multi-transfer")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width().min(590.0) - 32.0).max(1.0));
            if design::dialog_heading(
                ui,
                design::icons::FOLDER_SIMPLE,
                "Multi-transferência SFTP",
                "TRANSFERÊNCIAS",
            ) {
                self.open = false;
            }
            ui.separator();
            let selecting = self.hosts.is_empty();
            let footer = ui.spacing().interact_size.y + 24.0;
            egui::ScrollArea::vertical()
                .id_salt(selecting)
                .max_height(
                    (ctx.content_rect().height() - ui.min_rect().height() - footer - 32.0).max(1.0),
                )
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if selecting {
                        self.select(ui, connected)
                    } else {
                        self.progress(ui)
                    }
                });
            ui.separator();
            if selecting {
                self.selection_controls(ui)
            } else {
                self.progress_controls(ui);
                None
            }
        });
        if modal.should_close() {
            self.open = false;
        }
        modal.inner
    }

    fn select(&mut self, ui: &mut egui::Ui, connected: &[(Uuid, String)]) {
        ui.label("Selecione os hosts SSH conectados que devem receber os arquivos.");
        ui.add_space(6.0);
        ui.columns(2, |cols| {
            cols[0].weak("Origem local");
            let mut source = match self.sources.as_slice() {
                [path] => path.to_str().unwrap_or_default().to_owned(),
                _ => String::new(),
            };
            let hint = if self.sources.len() > 1 {
                format!("{} arquivos selecionados", self.sources.len())
            } else {
                "Arquivo ou pasta local".into()
            };
            if cols[0]
                .add(design::input(
                    egui::TextEdit::singleline(&mut source)
                        .hint_text(hint)
                        .desired_width(cols[0].available_width()),
                ))
                .changed()
            {
                self.sources = if source.is_empty() {
                    Vec::new()
                } else {
                    vec![source.into()]
                };
                self.error = None;
            }
            cols[0].horizontal_wrapped(|ui| {
                if ui.button("Arquivos…").clicked()
                    && let Some(paths) = rfd::FileDialog::new().pick_files()
                {
                    self.sources = paths;
                    self.error = None;
                }
                if ui.button("Pasta…").clicked()
                    && let Some(path) = rfd::FileDialog::new().pick_folder()
                {
                    self.sources = vec![path];
                    self.error = None;
                }
            });
            cols[1].weak("Destino em cada host");
            cols[1].add(design::input(
                egui::TextEdit::singleline(&mut self.destination)
                    .hint_text("/caminho/remoto")
                    .desired_width(cols[1].available_width()),
            ));
        });
        ui.add_space(8.0);
        ui.strong("Hosts conectados");
        if connected.is_empty() {
            ui.weak("Nenhum host SSH conectado.");
        }
        for (id, name) in connected {
            ui.separator();
            ui.push_id(id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut selected = self.selected.contains(id);
                    if ui.checkbox(&mut selected, name).changed() {
                        if selected {
                            self.selected.insert(*id);
                        } else {
                            self.selected.remove(id);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak("Conectado")
                    });
                })
            });
        }
        ui.weak("Arquivos existentes só serão substituídos após confirmação.");
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn selection_controls(&mut self, ui: &mut egui::Ui) -> Option<Batch> {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let count = self.selected.len();
            let send = !self.sources.is_empty() && !self.destination.trim().is_empty() && count > 0;
            let clicked = ui
                .add_enabled(
                    send,
                    design::primary(
                        ui,
                        format!(
                            "Enviar para {count} {}",
                            if count == 1 { "host" } else { "hosts" }
                        ),
                    ),
                )
                .clicked();
            if ui.button("Cancelar").clicked() {
                self.open = false;
            }
            if clicked {
                let destination = self.destination.trim();
                match commands(&self.sources, destination) {
                    Ok(commands) => {
                        return Some(Batch {
                            sources: self.sources.clone(),
                            destination: destination.to_owned(),
                            selected: self.selected.clone(),
                            commands,
                        });
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            None
        })
        .inner
    }

    fn source_summary(ui: &mut egui::Ui, sources: &[PathBuf]) {
        ui.weak("Origem local");
        match sources {
            [] => {
                ui.label("Nenhuma origem selecionada");
            }
            [path] => {
                ui.label(path.display().to_string());
            }
            _ => {
                ui.label(format!("{} arquivos selecionados", sources.len()))
                    .on_hover_text(
                        sources
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    );
            }
        }
    }

    fn progress(&mut self, ui: &mut egui::Ui) {
        ui.label("Falhas não interrompem os outros destinos.");
        ui.columns(2, |cols| {
            Self::source_summary(&mut cols[0], &self.sources);
            cols[1].weak("Destino em cada host");
            cols[1]
                .add(
                    egui::Label::new(&self.destination)
                        .truncate()
                        .show_tooltip_when_elided(false),
                )
                .on_hover_text(&self.destination);
        });
        ui.add_space(8.0);
        ui.strong("Progresso por host");
        for host in &mut self.hosts {
            ui.separator();
            ui.push_id(host.id, |ui| host.show(ui));
        }
    }

    fn progress_controls(&mut self, ui: &mut egui::Ui) {
        let active = self.hosts.iter().any(Host::active);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if active {
                if ui.button("Cancelar envios ativos").clicked() {
                    for host in &mut self.hosts {
                        host.queue.cancel_batch();
                    }
                }
                if ui.button("Ocultar").clicked() {
                    self.open = false;
                }
            } else if ui.button("Nova transferência").clicked() {
                self.hosts.clear();
                self.error = None;
            }
        });
    }
}

fn commands(sources: &[PathBuf], destination: &str) -> Result<Vec<(String, Command)>, String> {
    let mut names = HashSet::new();
    sources
        .iter()
        .map(|local| {
            let name = local
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("Origem inválida: {}", local.display()))?;
            if !names.insert(name) {
                return Err(format!("Mais de uma origem tem o nome «{name}»."));
            }
            let remote =
                remote_child(destination, name).ok_or_else(|| format!("Nome inválido: {name}"))?;
            let kind = std::fs::symlink_metadata(local)
                .map_err(|error| format!("{name}: {error}"))?
                .file_type();
            let command = if kind.is_dir() {
                Command::SftpFolder {
                    local: local.clone(),
                    remote,
                    upload: true,
                }
            } else if kind.is_file() {
                Command::Upload {
                    protocol: Protocol::Sftp,
                    local: local.clone(),
                    remote,
                    overwrite: false,
                }
            } else {
                return Err(format!("A origem não é um arquivo ou pasta: {name}"));
            };
            Ok((name.to_owned(), command))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_names_are_distinguishable_in_the_selector() {
        let ctx = egui::Context::default();
        let mut transfer = MultiTransfer::default();
        let hosts = [
            ConnectionSettings {
                username: Some("deploy".into()),
                host: "release-a".into(),
                port: 22,
            },
            ConnectionSettings {
                username: Some("ops".into()),
                host: "release-b".into(),
                port: 2222,
            },
        ]
        .map(|connection| (Uuid::new_v4(), host_label("Publicação", &connection)));
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| transfer.select(ui, &hosts));
        });
        for expected in [
            "Publicação · deploy@release-a:22",
            "Publicação · ops@release-b:2222",
        ] {
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == expected)
            }));
        }
    }

    #[test]
    fn progress_destination_stays_on_one_line() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        for (destination, elided) in [
            ("/srv/release".to_owned(), false),
            (format!("/srv/{}/release", "publication/".repeat(8)), true),
        ] {
            let mut transfer = MultiTransfer {
                destination,
                ..Default::default()
            };
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| transfer.progress(ui));
                },
            );
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.text() == transfer.destination
                    && text.galley.rows.len() == 1
                    && text.galley.elided == elided)
            }));
        }
    }

    #[test]
    fn selecting_files_or_a_folder_builds_only_unconfirmed_sftp_uploads() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.txt");
        let second = dir.path().join("second.txt");
        std::fs::write(&first, []).unwrap();
        std::fs::write(&second, []).unwrap();
        let files = commands(&[first, second], "/destination/").unwrap();
        assert_eq!(files.len(), 2);
        for (label, command) in files {
            assert!(matches!(command, Command::Upload {
                protocol: Protocol::Sftp, remote, overwrite: false, ..
            } if remote == format!("/destination/{label}")));
        }
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let folder = commands(&[folder], "/destination").unwrap();
        assert!(
            matches!(&folder[0].1, Command::SftpFolder { remote, upload: true, .. } if remote == "/destination/folder")
        );
    }
}
