use std::{fs, io, path::Path};

use eframe::egui::ThemePreference;

pub const THEMES: [(ThemePreference, &str); 3] = [
    (ThemePreference::System, "Sistema"),
    (ThemePreference::Light, "Claro"),
    (ThemePreference::Dark, "Escuro"),
];

pub fn load_theme(path: &Path) -> io::Result<ThemePreference> {
    match fs::read_to_string(path) {
        Ok(contents) => match contents.trim() {
            "system" => Ok(ThemePreference::System),
            "light" => Ok(ThemePreference::Light),
            "dark" => Ok(ThemePreference::Dark),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tema desconhecido",
            )),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ThemePreference::System),
        Err(error) => Err(error),
    }
}

pub fn save_theme(path: &Path, theme: ThemePreference) -> io::Result<()> {
    let value = match theme {
        ThemePreference::System => "system\n",
        ThemePreference::Light => "light\n",
        ThemePreference::Dark => "dark\n",
    };
    regulus_core::write_atomic(path, value.as_bytes(), true)
}

#[cfg(target_os = "linux")]
pub fn detect_system_theme(ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let portal = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .ok()
            .and_then(|runtime| {
                runtime.block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(1), portal_color_scheme())
                        .await
                        .ok()
                        .flatten()
                })
            });
        let theme = linux_theme(portal, |key| {
            let output = std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", key])
                .output()
                .ok()?;
            output.status.success().then(|| {
                String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .trim_matches('\'')
                    .to_owned()
            })
        });
        ctx.options_mut(|options| options.fallback_theme = theme);
        ctx.request_repaint();
    });
}

#[cfg(target_os = "linux")]
async fn portal_color_scheme() -> Option<u32> {
    let connection = zbus::Connection::session().await.ok()?;
    let message = connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .await
        .ok()?;
    let value: zbus::zvariant::OwnedValue = message.body().deserialize().ok()?;
    value.downcast_ref::<u32>().ok()
}

#[cfg(target_os = "linux")]
fn linux_theme(
    portal: Option<u32>,
    gsettings: impl Fn(&str) -> Option<String>,
) -> eframe::egui::Theme {
    use eframe::egui::Theme;

    match portal {
        Some(1) => return Theme::Dark,
        Some(2) => return Theme::Light,
        _ => {}
    }
    match gsettings("color-scheme").as_deref() {
        Some("prefer-dark") => return Theme::Dark,
        Some("prefer-light") => return Theme::Light,
        _ => {}
    }
    match gsettings("gtk-theme") {
        Some(name) if !name.is_empty() && !name.to_ascii_lowercase().contains("dark") => {
            Theme::Light
        }
        _ => Theme::Dark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_system_theme_prefers_portal_and_falls_back_to_desktop_settings() {
        use eframe::egui::Theme;

        let dark_setting = |_: &str| Some("prefer-dark".into());
        assert_eq!(linux_theme(Some(2), dark_setting), Theme::Light);
        assert_eq!(linux_theme(Some(1), |_| panic!()), Theme::Dark);
        assert_eq!(linux_theme(Some(0), dark_setting), Theme::Dark);
        assert_eq!(
            linux_theme(None, |key| (key == "gtk-theme").then(|| "Adwaita".into())),
            Theme::Light
        );
        assert_eq!(
            linux_theme(None, |key| (key == "gtk-theme")
                .then(|| "Adwaita-dark".into())),
            Theme::Dark
        );
        assert_eq!(linux_theme(None, |_| None), Theme::Dark);
    }

    #[test]
    fn theme_defaults_to_system_and_round_trips_each_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("theme");
        assert_eq!(load_theme(&path).unwrap(), ThemePreference::System);
        for (theme, _) in THEMES {
            save_theme(&path, theme).unwrap();
            assert_eq!(load_theme(&path).unwrap(), theme);
        }
    }
}
