#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod credentials;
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
mod server_monitor;
mod sessions;
mod ssh_files;
mod ssh_monitor;
mod ssh_multi_transfer;
mod ssh_tabs;
mod terminal;
mod terminal_export;
mod vault_dialog;
#[cfg(any(windows, test))]
mod wsl;

use eframe::egui;

use app::RegulusApp;
use instance::InstanceLock;

fn branded_viewport() -> egui::ViewportBuilder {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/regulus-128.png"))
        .expect("bundled Regulus icon must be a valid PNG");
    egui::ViewportBuilder::default().with_icon(icon)
}

fn main() -> eframe::Result {
    let portable_dir = match detect_portable_dir() {
        Ok(directory) => directory,
        Err(error) => {
            return show_message(format!(
                "Não foi possível verificar o modo portátil: {error}"
            ));
        }
    };
    let config_dir = match &portable_dir {
        Some(directory) => directory.clone(),
        None => match regulus_core::config_dir() {
            Ok(directory) => directory,
            Err(error) => {
                return show_message(format!("Não foi possível iniciar o Regulus: {error}"));
            }
        },
    };
    let lock_error = |error| {
        if portable_dir.is_some() {
            return portable_write_error(&config_dir, error);
        }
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

    if portable_dir.is_some()
        && let Err(error) = check_portable_write_access(&config_dir)
    {
        return portable_write_error(&config_dir, error);
    }

    let options = eframe::NativeOptions {
        viewport: branded_viewport()
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };

    run_native("Regulus", options, |ctx| {
        design::install(&ctx.egui_ctx);
        Box::new(RegulusApp::load(
            &config_dir,
            portable_dir.is_some(),
            &ctx.egui_ctx,
        ))
    })
}

fn detect_portable_dir() -> std::io::Result<Option<std::path::PathBuf>> {
    #[cfg(windows)]
    return portable_dir_for_exe(&std::env::current_exe()?);
    #[cfg(not(windows))]
    Ok(None)
}

#[cfg(any(windows, test))]
fn portable_dir_for_exe(exe: &std::path::Path) -> std::io::Result<Option<std::path::PathBuf>> {
    use std::{fs, io};

    let directory = exe
        .parent()
        .ok_or_else(|| io::Error::other("Executável sem diretório."))?;
    match fs::symlink_metadata(directory.join("portable")) {
        Ok(marker) if marker.is_file() => Ok(Some(directory.join("data"))),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn check_portable_write_access(directory: &std::path::Path) -> std::io::Result<()> {
    tempfile::NamedTempFile::new_in(directory)?.close()
}

fn portable_write_error(directory: &std::path::Path, error: std::io::Error) -> eframe::Result {
    show_message(format!(
        "Não foi possível gravar ou bloquear os dados do modo portátil em {}: {error}",
        directory.display()
    ))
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
    fn portable_data_and_instance_lock_follow_the_executable() {
        use std::fs;

        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("original");
        let moved = root.path().join("moved");
        fs::create_dir(&original).unwrap();
        let exe = original.join("regulus.exe");
        fs::write(&exe, []).unwrap();
        assert_eq!(portable_dir_for_exe(&exe).unwrap(), None);

        fs::write(original.join("portable"), []).unwrap();
        let data = portable_dir_for_exe(&exe).unwrap().unwrap();
        assert_eq!(data, original.join("data"));
        fs::write(&data, []).unwrap();
        assert!(InstanceLock::acquire(&data).is_err());
        fs::remove_file(&data).unwrap();
        {
            let _lock = InstanceLock::acquire(&data).unwrap().unwrap();
            assert!(InstanceLock::acquire(&data).unwrap().is_none());
            check_portable_write_access(&data).unwrap();
            let config = regulus_core::Config::default();
            config.save(&data.join("sessions.toml")).unwrap();
            let mut vault = regulus_vault::Vault::new(data.join("vault.bin"));
            vault.create("senha mestra de teste").unwrap();
        }

        fs::rename(original, &moved).unwrap();
        let data = portable_dir_for_exe(&moved.join("regulus.exe"))
            .unwrap()
            .unwrap();
        assert_eq!(data, moved.join("data"));
        let _lock = InstanceLock::acquire(&data).unwrap().unwrap();
        assert!(data.join("instance.lock").is_file());
        assert!(data.join("sessions.toml").is_file());
        let mut vault = regulus_vault::Vault::new(data.join("vault.bin"));
        vault.unlock("senha mestra de teste").unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn portable_detection_is_disabled_outside_windows() {
        assert_eq!(detect_portable_dir().unwrap(), None);
    }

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
