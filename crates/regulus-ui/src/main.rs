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

impl RegulusApp {
    fn show_sessions(&self, ctx: &egui::Context) {
        egui::SidePanel::left("sessions")
            .default_width(220.0)
            .max_width(ctx.available_rect().width() * 0.4)
            .show(ctx, |ui| {
                ui.heading("Sessões");
                ui.separator();

                if self.config.sessions.is_empty() {
                    ui.label("Nenhuma sessão salva.");
                } else {
                    for session in &self.config.sessions {
                        ui.label(&session.name);
                    }
                }
            });
    }
}

impl eframe::App for RegulusApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.show_sessions(ctx);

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
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Regulus",
        options,
        Box::new(|_creation_context| Ok(Box::new(RegulusApp::default()))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_panel_leaves_room_for_the_center_when_window_shrinks() {
        let ctx = egui::Context::default();
        let app = RegulusApp::default();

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
