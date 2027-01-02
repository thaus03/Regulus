use std::{fs, io, path::Path};

use eframe::egui::{self, ThemePreference};
use regulus_ssh::SshOptions;
use serde::{Deserialize, Serialize};

use crate::design::{self, icons};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RightClick {
    #[default]
    Paste,
    Menu,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalColors {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub terminal_size: u8,
    pub terminal_colors: TerminalColors,
    pub terminal_custom_font: bool,
    pub right_click: RightClick,
    pub copy_selection: bool,
    pub confirm_overwrite: bool,
    pub sftp_panel_width: Option<u16>,
    pub vault_timeout_minutes: u8,
    pub allow_delete_used_credentials: bool,
    pub sidebar_collapsed: bool,
    pub ssh_compression: bool,
    pub ssh_remote_monitor: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            terminal_size: 14,
            terminal_colors: TerminalColors::Dark,
            terminal_custom_font: true,
            right_click: RightClick::Paste,
            copy_selection: true,
            confirm_overwrite: true,
            sftp_panel_width: None,
            vault_timeout_minutes: 0,
            allow_delete_used_credentials: false,
            sidebar_collapsed: false,
            ssh_compression: false,
            ssh_remote_monitor: false,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum SettingsSection {
    #[default]
    Appearance,
    Terminal,
    Ssh,
    Sftp,
    Security,
}

impl SettingsSection {
    pub const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Terminal,
        Self::Ssh,
        Self::Sftp,
        Self::Security,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Aparência",
            Self::Terminal => "Terminal",
            Self::Ssh => "SSH",
            Self::Sftp => "SFTP",
            Self::Security => "Cofre e segurança",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Appearance => icons::PALETTE,
            Self::Terminal => icons::TERMINAL_WINDOW,
            Self::Ssh => icons::PLUGS_CONNECTED,
            Self::Sftp => icons::SWAP,
            Self::Security => icons::SHIELD_CHECK,
        }
    }

    pub fn icon_label(self) -> String {
        format!("{}  {}", self.icon(), self.title())
    }
}

const CONTROL_WIDTH: f32 = 144.0;

fn settings_row(
    ui: &mut egui::Ui,
    label: &str,
    help: &str,
    control: impl FnOnce(&mut egui::Ui) -> egui::Response,
) {
    ui.push_id(label, |ui| {
        let row = ui.horizontal_top(|ui| {
            let label_width = ui.available_width() - CONTROL_WIDTH - ui.spacing().item_spacing.x;
            let label_id = ui
                .allocate_ui_with_layout(
                    egui::vec2(label_width.max(1.0), 32.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(label_width.max(1.0));
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let response = ui.label(design::title(label, 14.0));
                        ui.weak(help);
                        response.id
                    },
                )
                .inner;
            ui.allocate_ui_with_layout(
                egui::vec2(CONTROL_WIDTH, 32.0),
                egui::Layout::top_down(egui::Align::Max),
                |ui| control(ui).labelled_by(label_id),
            )
            .inner
        });
        if row.inner.gained_focus() {
            row.response
                .scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
        }
    });
}

fn settings_divider(ui: &mut egui::Ui) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 12.0), egui::Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.center().y, ui.visuals().window_stroke);
}

fn settings_choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    value: &mut T,
    choices: &[(T, &str)],
) -> egui::Response {
    let label = choices.iter().find(|(item, _)| item == value).unwrap().1;
    settings_combo(ui, value, choices, label)
}

fn settings_combo<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    value: &mut T,
    choices: &[(T, &str)],
    label: impl Into<egui::WidgetText>,
) -> egui::Response {
    egui::ComboBox::from_id_salt("value")
        .width(CONTROL_WIDTH)
        .wrap_mode(egui::TextWrapMode::Truncate)
        .selected_text(label)
        .show_ui(ui, |ui| {
            for (item, label) in choices {
                ui.selectable_value(value, *item, *label);
            }
        })
        .response
}

fn settings_toggle(ui: &mut egui::Ui, value: &mut bool) -> egui::Response {
    ui.scope(|ui| {
        let outline = ui.visuals().weak_text_color().gamma_multiply(0.7);
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.bg_stroke.color = outline;
        for style in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            style.corner_radius = 3.into();
        }
        ui.checkbox(value, "")
    })
    .inner
}

fn settings_theme_preview(ui: &mut egui::Ui, theme: ThemePreference) {
    let theme = match theme {
        ThemePreference::Light => egui::Theme::Light,
        ThemePreference::Dark => egui::Theme::Dark,
        ThemePreference::System => ui.ctx().system_theme().unwrap_or(ui.ctx().theme()),
    };
    let style = ui.ctx().style_of(theme);
    let visuals = &style.visuals;
    ui.add_space(16.0);
    ui.spacing_mut().item_spacing.y = 4.0;
    ui.weak("Prévia da paleta");
    ui.horizontal(|ui| {
        for (label, color) in [
            ("Fundo", visuals.panel_fill),
            ("Superfície", visuals.window_fill),
            ("Seleção", visuals.selection.bg_fill),
            ("Destaque", visuals.hyperlink_color),
        ] {
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(32.0, 24.0), egui::Sense::hover());
            ui.painter().rect(
                rect,
                4,
                color,
                visuals.window_stroke,
                egui::StrokeKind::Inside,
            );
            response.on_hover_text(label);
        }
    });
}

impl Preferences {
    pub fn ssh_options(self) -> SshOptions {
        SshOptions {
            compression: self.ssh_compression,
            remote_monitor: self.ssh_remote_monitor,
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        theme: &mut ThemePreference,
        section: SettingsSection,
    ) {
        match section {
            SettingsSection::Appearance => {
                settings_row(ui, "Tema", "Aparência das janelas e dos painéis.", |ui| {
                    settings_choice(ui, theme, &THEMES)
                });
                settings_theme_preview(ui, *theme);
            }
            SettingsSection::Terminal => {
                settings_row(ui, "Fonte", "Tipografia usada no terminal.", |ui| {
                    settings_choice(
                        ui,
                        &mut self.terminal_custom_font,
                        &[(true, "JetBrains Mono"), (false, "Padrão do egui")],
                    )
                });
                settings_divider(ui);
                settings_row(
                    ui,
                    "Tamanho da fonte",
                    "Tamanho do texto no terminal.",
                    |ui| ui.add(egui::DragValue::new(&mut self.terminal_size).range(8..=32)),
                );
                settings_divider(ui);
                settings_row(
                    ui,
                    "Esquema de cores",
                    "Paleta do terminal, independente do tema do app.",
                    |ui| {
                        settings_choice(
                            ui,
                            &mut self.terminal_colors,
                            &[
                                (TerminalColors::Dark, "Escuro"),
                                (TerminalColors::Light, "Claro"),
                            ],
                        )
                    },
                );
                settings_divider(ui);
                settings_row(
                    ui,
                    "Botão direito",
                    "Cola o texto ou abre o menu do terminal.",
                    |ui| {
                        settings_choice(
                            ui,
                            &mut self.right_click,
                            &[
                                (RightClick::Paste, "Colar"),
                                (RightClick::Menu, "Menu de contexto"),
                            ],
                        )
                    },
                );
                settings_divider(ui);
                settings_row(
                    ui,
                    "Copiar texto ao selecionar",
                    "Copia a seleção para a área de transferência.",
                    |ui| settings_toggle(ui, &mut self.copy_selection),
                );
            }
            SettingsSection::Ssh => {
                settings_row(
                    ui,
                    "Compressão SSH",
                    "Comprime o tráfego nas próximas conexões e reconexões.",
                    |ui| settings_toggle(ui, &mut self.ssh_compression),
                );
                settings_divider(ui);
                settings_row(
                    ui,
                    "Monitorar servidor Linux",
                    "Coleta e exibe métricas do host nas próximas conexões e reconexões.",
                    |ui| settings_toggle(ui, &mut self.ssh_remote_monitor),
                );
            }
            SettingsSection::Sftp => {
                settings_row(
                    ui,
                    "Confirmar sobrescrita",
                    "Se desativado, o Regulus recusa sobrescritas.",
                    |ui| settings_toggle(ui, &mut self.confirm_overwrite),
                );
            }
            SettingsSection::Security => {
                settings_row(
                    ui,
                    "Bloqueio automático do cofre",
                    "Bloqueia o cofre após um período de inatividade.",
                    |ui| {
                        let choices = [0, 5, 15, 30].map(|mins| (mins, timeout_label(mins)));
                        let label = match self.vault_timeout_minutes {
                            0 => "Desativado".to_owned(),
                            mins => format!("Após {mins} min"),
                        };
                        settings_combo(
                            ui,
                            &mut self.vault_timeout_minutes,
                            &choices
                                .each_ref()
                                .map(|(mins, label)| (*mins, label.as_str())),
                            label,
                        )
                    },
                );
                settings_divider(ui);
                settings_row(
                    ui,
                    "Permitir excluir credenciais em uso",
                    "Hosts vinculados passam a pedir a senha ao conectar.",
                    |ui| settings_toggle(ui, &mut self.allow_delete_used_credentials),
                );
            }
        }
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(value) => {
                let mut prefs: Self = toml::from_str(&value).map_err(io::Error::other)?;
                prefs.terminal_size = prefs.terminal_size.clamp(8, 32);
                Ok(prefs)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let value = toml::to_string(self).map_err(io::Error::other)?;
        regulus_core::write_atomic(path, value.as_bytes(), true)
    }
}

fn timeout_label(mins: u8) -> String {
    if mins == 0 {
        "Desativado".into()
    } else {
        format!("Após {mins} min de inatividade")
    }
}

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

    #[test]
    fn editor_preferences_defaults_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.toml");
        let baseline = Preferences::load(&path).unwrap();
        assert!(baseline.copy_selection);
        assert!(!baseline.allow_delete_used_credentials);
        assert!(!baseline.sidebar_collapsed);
        assert_eq!(baseline.sftp_panel_width, None);
        assert_eq!(baseline.right_click, RightClick::Paste);
        assert_eq!(baseline.ssh_options(), SshOptions::default());
        let customized = Preferences {
            terminal_size: 19,
            terminal_colors: TerminalColors::Light,
            terminal_custom_font: false,
            right_click: RightClick::Menu,
            copy_selection: false,
            confirm_overwrite: false,
            sftp_panel_width: Some(385),
            vault_timeout_minutes: 15,
            allow_delete_used_credentials: true,
            sidebar_collapsed: true,
            ssh_compression: true,
            ssh_remote_monitor: false,
        };
        customized.save(&path).unwrap();
        assert_eq!(Preferences::load(&path).unwrap(), customized);
        let legacy = toml::from_str::<Preferences>("terminal_size = 19").unwrap();
        assert!(!legacy.sidebar_collapsed);
        assert_eq!(legacy.terminal_size, 19);
        assert_eq!(legacy.ssh_options(), SshOptions::default());
        let customized = Preferences {
            ssh_compression: false,
            ssh_remote_monitor: true,
            ..customized
        };
        customized.save(&path).unwrap();
        assert_eq!(Preferences::load(&path).unwrap(), customized);
    }

    #[test]
    fn settings_sections_expose_existing_options_without_changing_saved_values() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let saved = Preferences {
            terminal_size: 19,
            terminal_colors: TerminalColors::Light,
            terminal_custom_font: false,
            right_click: RightClick::Menu,
            copy_selection: false,
            confirm_overwrite: false,
            sftp_panel_width: Some(385),
            vault_timeout_minutes: 20,
            allow_delete_used_credentials: true,
            sidebar_collapsed: true,
            ssh_compression: true,
            ssh_remote_monitor: false,
        };
        let mut prefs = saved;
        let mut theme = ThemePreference::Dark;
        let labels: [&[&str]; 5] = [
            &["Tema", "Escuro", "Prévia da paleta"],
            &[
                "Fonte",
                "Padrão do egui",
                "Tamanho da fonte",
                "19",
                "Esquema de cores",
                "Claro",
                "Botão direito",
                "Menu de contexto",
                "Copiar texto ao selecionar",
            ],
            &["Compressão SSH", "Monitorar servidor Linux"],
            &["Confirmar sobrescrita"],
            &[
                "Bloqueio automático do cofre",
                "Após 20 min",
                "Permitir excluir credenciais em uso",
            ],
        ];
        for (section, labels) in SettingsSection::ALL.into_iter().zip(labels) {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    prefs.show(ui, &mut theme, section);
                });
            });
            for label in labels {
                assert!(output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == *label)
                }), "missing setting or value: {label}");
            }
            assert_eq!(prefs, saved);
            assert_eq!(theme, ThemePreference::Dark);
        }
    }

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
