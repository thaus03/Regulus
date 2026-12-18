#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod editor;
mod instance;
mod secret_input;
mod sessions;
mod ssh_files;
mod ssh_tabs;
mod terminal;
mod vault_dialog;

use eframe::egui;

use app::RegulusApp;
use instance::InstanceLock;

fn main() -> eframe::Result {
    let config_dir = match regulus_core::config_dir() {
        Ok(directory) => directory,
        Err(error) => return show_message(format!("Não foi possível iniciar o Regulus: {error}")),
    };
    let lock_error = |error| {
        show_message(format!(
            "Não foi possível bloquear a configuração do Regulus: {error}"
        ))
    };
    let _lock = match InstanceLock::acquire(&config_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            if instance::request_activation(&config_dir).unwrap_or(false) {
                return Ok(());
            }
            match InstanceLock::acquire(&config_dir) {
                Ok(Some(lock)) => lock,
                Ok(None) => return show_message(
                    "O Regulus já está aberto e não foi possível trazer sua janela para a frente."
                        .into(),
                ),
                Err(error) => return lock_error(error),
            }
        }
        Err(error) => return lock_error(error),
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Regulus",
        options,
        Box::new(move |creation_context| {
            Ok(Box::new(RegulusApp::load(
                &config_dir,
                &creation_context.egui_ctx,
            )))
        }),
    )
}

fn show_message(message: String) -> eframe::Result {
    eprintln!("{message}");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([400.0, 100.0])
            .with_resizable(false),
        ..Default::default()
    };
    eframe::run_simple_native("Regulus — Aviso", options, move |ctx, _frame| {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.label(&message);
            if ui.button("Fechar").clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_panel_leaves_room_for_the_center_when_window_shrinks() {
        let ctx = egui::Context::default();
        let mut app = RegulusApp::default();

        for size in [[960.0, 600.0], [480.0, 320.0], [241.0, 203.0]] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                app.show_sessions(ctx);
                assert!(ctx.available_rect().width() >= size[0] * 0.6 - 1.0);
            });
        }
    }
}
