#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod design;
mod editor;
mod instance;
mod preferences;
mod rdp_input;
mod rdp_layout;
#[cfg(windows)]
mod rdp_native_keyboard;
mod rdp_tabs;
mod secret_input;
mod sessions;
mod ssh_files;
mod ssh_monitor;
mod ssh_tabs;
mod terminal;
mod vault_dialog;

use eframe::egui;

use app::RegulusApp;
use instance::InstanceLock;

fn branded_viewport() -> egui::ViewportBuilder {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/regulus-128.png"))
        .expect("bundled Regulus icon must be a valid PNG");
    egui::ViewportBuilder::default().with_icon(icon)
}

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
        viewport: branded_viewport()
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };

    run_native("Regulus", options, |ctx| {
        design::install(&ctx.egui_ctx);
        Box::new(RegulusApp::load(&config_dir, &ctx.egui_ctx))
    })
}

fn run_native(
    title: &str,
    options: eframe::NativeOptions,
    create: impl Fn(&eframe::CreationContext<'_>) -> Box<dyn eframe::App>,
) -> eframe::Result {
    let configure = |options| {
        #[cfg(windows)]
        let options = rdp_native_keyboard::native_options(options);
        options
    };
    let mut started = false;
    let result = eframe::run_native(
        title,
        configure(eframe::NativeOptions {
            renderer: eframe::Renderer::Wgpu,
            ..options.clone()
        }),
        Box::new(|ctx| {
            started = true;
            Ok(create(ctx))
        }),
    );
    if !started && let Err(eframe::Error::Wgpu(error)) = &result {
        eprintln!("Não foi possível iniciar o wgpu: {error}. Tentando OpenGL.");
        return eframe::run_native(
            title,
            configure(eframe::NativeOptions {
                renderer: eframe::Renderer::Glow,
                ..options
            }),
            Box::new(|ctx| Ok(create(ctx))),
        );
    }
    result
}

fn show_message(message: String) -> eframe::Result {
    eprintln!("{message}");
    let options = eframe::NativeOptions {
        viewport: branded_viewport()
            .with_inner_size([400.0, 100.0])
            .with_resizable(false),
        ..Default::default()
    };
    run_native("Regulus — Aviso", options, |_| {
        Box::new(StartupWarning(message.clone()))
    })
}

struct StartupWarning(String);

impl eframe::App for StartupWarning {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.label(&self.0);
            if ui.button("Fechar").clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_uses_the_transparent_regulus_icon() {
        let icon = branded_viewport().icon.unwrap();
        assert_eq!((icon.width, icon.height), (128, 128));
        assert_eq!(icon.rgba.len(), 128 * 128 * 4);
        assert_eq!(icon.rgba[3], 0);
        let center = (64 * 128 + 64) * 4;
        assert_eq!(&icon.rgba[center..center + 4], &[160, 189, 255, 255]);
    }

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
