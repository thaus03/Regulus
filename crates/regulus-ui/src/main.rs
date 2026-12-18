#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod editor;
mod secret_input;
mod sessions;
mod vault_dialog;

use eframe::egui;

use app::RegulusApp;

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
        Box::new(|_creation_context| Ok(Box::new(RegulusApp::load()))),
    )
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
