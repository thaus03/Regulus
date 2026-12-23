use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

use eframe::egui;

use crate::{
    design::{self, icons},
    terminal::{ExportScope, Terminal},
};

pub struct TerminalExport {
    name: String,
    filename: String,
    scope: ExportScope,
    state: State,
}

enum State {
    Options,
    Picking(mpsc::Receiver<Option<PathBuf>>, String),
    Overwrite(PathBuf, String),
    Error(String),
}

impl TerminalExport {
    pub fn new(name: String) -> Self {
        let filename = suggested_filename(&name, time::OffsetDateTime::now_utc().date());
        Self {
            name,
            filename,
            scope: ExportScope::Screen,
            state: State::Options,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, terminal: &Terminal) -> bool {
        let id = egui::Id::new("terminal-export");
        match &mut self.state {
            State::Options => {
                let has_selection = terminal.export_text(ExportScope::Selection).is_some();
                if self.scope == ExportScope::Selection && !has_selection {
                    self.scope = ExportScope::Screen;
                }
                let modal = design::modal(ctx, id).show(ctx, |ui| {
                    ui.set_width((ctx.content_rect().width() - 32.0).clamp(1.0, 448.0));
                    let close = design::dialog_heading(ui, icons::FLOPPY_DISK, "Salvar saída como .txt", "TERMINAL SSH");
                    let footer_height = ui.spacing().interact_size.y + 24.0;
                    let body_height = (ctx.content_rect().height() - ui.min_rect().height() - footer_height - 32.0).max(1.0);
                    egui::ScrollArea::vertical().max_height(body_height).auto_shrink([false, true]).show(ui, |ui| {
                        ui.label(format!("Escolha o que salvar da sessão {}.", self.name));
                        ui.add_space(8.0);
                        ui.strong("Conteúdo");
                        for (scope, label, detail) in [
                            (ExportScope::Screen, "Tela visível", "Somente o conteúdo visível no terminal."),
                            (ExportScope::History, "Histórico completo", "Todo o histórico disponível, incluindo a tela atual."),
                            (ExportScope::Selection, "Seleção", "Somente o trecho já selecionado no terminal da aba."),
                        ] {
                            let selected = self.scope == scope;
                            let visual = if selected { ui.visuals().selection } else {
                                egui::style::Selection { bg_fill: ui.visuals().extreme_bg_color, stroke: ui.visuals().widgets.inactive.bg_stroke }
                            };
                            egui::Frame::new()
                                .fill(visual.bg_fill)
                                .stroke(visual.stroke)
                                .corner_radius(5)
                                .inner_margin(egui::Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.add_enabled_ui(scope != ExportScope::Selection || has_selection, |ui| {
                                        let text = egui::RichText::new(format!("{label}\n{detail}"));
                                        if ui.radio(selected, text).clicked() {
                                            self.scope = scope;
                                        }
                                    });
                                });
                        }
                        ui.add_space(8.0);
                        ui.strong("Nome sugerido");
                        ui.add(design::input(egui::TextEdit::singleline(&mut self.filename)
                            .font(egui::TextStyle::Monospace)
                            .interactive(false)
                            .desired_width(f32::INFINITY)));
                        ui.add_space(4.0);
                        ui.weak("Texto puro em UTF-8, sem cores nem sequências de controle. Na próxima etapa, escolha onde salvar; um arquivo existente só será substituído após confirmação.");
                    });
                    ui.separator();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let choose = ui.add(design::primary(ui, "Escolher destino…")).clicked();
                        let cancel = ui.button("Cancelar").clicked();
                        (close || cancel, choose)
                    }).inner
                });
                if modal.inner.0 || modal.should_close() {
                    return true;
                }
                if modal.inner.1
                    && let Some(text) = terminal.export_text(self.scope)
                {
                    self.state = match pick_destination(ctx.clone(), self.filename.clone()) {
                        Ok(receiver) => State::Picking(receiver, text),
                        Err(error) => State::Error(error.to_string()),
                    };
                }
            }
            State::Picking(receiver, text) => {
                match receiver.try_recv() {
                    Ok(Some(path)) => match write_text(&path, text, false) {
                        Ok(()) => return true,
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            self.state = State::Overwrite(path, std::mem::take(text));
                        }
                        Err(error) => self.state = State::Error(error.to_string()),
                    },
                    Ok(None) => self.state = State::Options,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.state = State::Error("O seletor de arquivos foi encerrado.".into());
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        design::modal(ctx, id.with("picking")).show(ctx, |ui| {
                            ui.label("Escolha onde salvar o arquivo…");
                        });
                        return false;
                    }
                }
                ctx.request_repaint();
            }
            State::Overwrite(path, text) => {
                let modal = design::modal(ctx, id.with("overwrite")).show(ctx, |ui| {
                    ui.heading("Sobrescrever arquivo?");
                    ui.label(path.display().to_string());
                    ui.weak("O conteúdo do arquivo existente será substituído.");
                    ui.horizontal(|ui| {
                        let cancel = ui.button("Cancelar").clicked();
                        let replace = ui.add(design::primary(ui, "Sobrescrever")).clicked();
                        (cancel, replace)
                    })
                    .inner
                });
                if modal.inner.0 || modal.should_close() {
                    return true;
                }
                if modal.inner.1 {
                    match write_text(path, text, true) {
                        Ok(()) => return true,
                        Err(error) => self.state = State::Error(error.to_string()),
                    }
                }
            }
            State::Error(error) => {
                let modal = design::modal(ctx, id.with("error")).show(ctx, |ui| {
                    ui.heading("Não foi possível salvar a saída");
                    ui.label(error.as_str());
                    ui.button("Voltar").clicked()
                });
                if modal.inner || modal.should_close() {
                    self.state = State::Options;
                }
            }
        }
        false
    }
}

fn suggested_filename(name: &str, date: time::Date) -> String {
    let name: String = name
        .split(|c: char| c.is_whitespace() || c.is_control() || "<>:\"/\\|?*".contains(c))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    let name = name.trim_matches(['.', '-']);
    let name = if name.is_empty() { "terminal" } else { name };
    format!("{name}-{date}.txt")
}

fn pick_destination(
    ctx: egui::Context,
    filename: String,
) -> io::Result<mpsc::Receiver<Option<PathBuf>>> {
    let (send, receive) = mpsc::channel();
    thread::Builder::new()
        .name("terminal-export-picker".into())
        .spawn(move || {
            let path = rfd::FileDialog::new()
                .set_title("Salvar saída como .txt")
                .set_file_name(filename)
                .add_filter("Arquivo de texto", &["txt"])
                .save_file();
            let _ = send.send(path);
            ctx.request_repaint();
        })?;
    Ok(receive)
}

fn write_text(path: &Path, text: &str, overwrite: bool) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(text.as_bytes())?;
    if overwrite {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_button_is_visible_in_a_short_window() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let terminal = Terminal::default();
        let mut dialog = TerminalExport::new("Gateway".into());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 320.0));
        let mut draw = || {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    assert!(!dialog.show(ctx, &terminal));
                },
            )
        };
        draw();
        let output = draw();
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.text() == "Escolher destino…"
                && screen.intersect(shape.clip_rect).contains_rect(text.visual_bounding_rect()))
        }));
    }

    #[test]
    fn export_never_overwrites_without_confirmation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("terminal.txt");
        write_text(&path, "saída\n界", false).unwrap();
        assert_eq!(
            write_text(&path, "nova", false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "saída\n界");
        write_text(&path, "nova", true).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "nova");
    }

    #[test]
    fn suggested_filename_uses_the_tab_name_and_date() {
        let date = time::Date::from_calendar_date(2026, time::Month::December, 23).unwrap();
        assert_eq!(suggested_filename("Web 01", date), "web-01-2026-12-23.txt");
        assert_eq!(suggested_filename("../A:B", date), "a-b-2026-12-23.txt");
    }
}
