#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use eframe::egui;
use regulus_core::Config;

#[derive(Default)]
struct RegulusApp {
    config: Config,
}

impl eframe::App for RegulusApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::SidePanel::left("sessions")
            .default_width(220.0)
            .show(ctx, |ui| {
                ui.heading("Sessões");
                ui.separator();

                if self.config.sessions.is_empty() {
                    ui.weak("Nenhuma sessão salva.");
                } else {
                    for session in &self.config.sessions {
                        ui.label(&session.name);
                    }
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Início");
            });
            ui.separator();

            ui.centered_and_justified(|ui| {
                ui.label("Nenhuma sessão aberta.");
            });
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Regulus",
        options,
        Box::new(|_creation_context| Ok(Box::new(RegulusApp::default()))),
    )
}
