use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use regulus_core::{
    Config, Entry, Folder, Session, SessionTarget, Uuid, mobaxterm, resolve_jump_hosts,
};
use regulus_vault::Vault;

use crate::{
    design::{self, icons},
    editor::SessionEditor,
    instance::Activation,
    preferences::{Preferences, SettingsSection, load_theme, save_theme},
    rdp_tabs::RdpTabs,
    server_monitor::{self, ServerMonitor},
    sessions::{self, ProtocolFilter, TreeAction},
    ssh_tabs::SshTabs,
    vault_dialog::VaultDialog,
};

#[derive(Default)]
pub struct RegulusApp {
    portable: bool,
    config: Config,
    config_path: Option<PathBuf>,
    vault: Option<Vault>,
    vault_dialog: Option<VaultDialog>,
    credential_catalog: Option<crate::credentials::Catalog>,
    ssh_after_unlock: Option<Uuid>,
    dialog: Option<Dialog>,
    dialog_error: Option<String>,
    import_picker: Option<mpsc::Receiver<Option<PathBuf>>>,
    error: Option<String>,
    selected: Option<Uuid>,
    search: String,
    folder: Option<Uuid>,
    protocol_filter: ProtocolFilter,
    list_hosts: bool,
    help: Option<Help>,
    theme: egui::ThemePreference,
    theme_path: Option<PathBuf>,
    preferences: Preferences,
    preferences_load_failed: bool,
    settings: Option<(egui::ThemePreference, Preferences)>,
    vault_deadline: Option<Instant>,
    vault_repaint: Option<mpsc::Sender<Instant>>,
    activation: Option<Activation>,
    ssh: SshTabs,
    rdp: RdpTabs,
    tabs_overflow_open: bool,
    server_monitor: Option<ServerMonitor>,
    focus_mode: bool,
}

const ENTER_FOCUS: &str = "Modo foco";
const EXIT_FOCUS: &str = "Sair do modo foco";

fn focus_shortcut(events: &mut Vec<egui::Event>, focused: bool) -> (bool, Option<bool>) {
    let mut toggle = false;
    let mut previous = None;
    events.retain(|event| {
        let egui::Event::Key {
            key,
            modifiers,
            pressed: true,
            repeat,
            ..
        } = event
        else {
            return true;
        };
        if *key == egui::Key::F11
            && modifiers.matches_exact(egui::Modifiers::CTRL | egui::Modifiers::SHIFT)
        {
            toggle |= !*repeat;
            return false;
        }
        if focused
            && ((modifiers.matches_exact(egui::Modifiers::CTRL)
                && matches!(
                    key,
                    egui::Key::Tab | egui::Key::PageUp | egui::Key::PageDown
                ))
                || (*key == egui::Key::ArrowRight
                    && modifiers.matches_exact(egui::Modifiers::CTRL | egui::Modifiers::SHIFT)))
        {
            if !*repeat {
                previous = Some(*key == egui::Key::PageUp);
            }
            return false;
        }
        true
    });
    (toggle, previous)
}

#[derive(Clone, Copy)]
enum Help {
    About,
    Shortcuts,
    KnownHosts,
    Logs,
}

enum Dialog {
    Session(Box<SessionEditor>),
    Import(ImportStep),
    Folder {
        parent: Option<Uuid>,
        existing: Option<Uuid>,
        name: String,
        default_credential_id: Option<Uuid>,
    },
    Delete {
        id: Uuid,
        name: String,
    },
}

enum ImportStep {
    File(String),
    Preview(mobaxterm::Import),
    Done(String, mobaxterm::Import),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortcut {
    FindSession,
    NewSession,
    NextTab,
}

const SHORTCUTS: [(Shortcut, egui::Key, &str, &str); 3] = [
    (
        Shortcut::FindSession,
        egui::Key::F,
        "Ctrl+Shift+F",
        "Buscar sessões",
    ),
    (
        Shortcut::NewSession,
        egui::Key::N,
        "Ctrl+Shift+N",
        "Nova sessão",
    ),
    (
        Shortcut::NextTab,
        egui::Key::ArrowRight,
        "Ctrl+Shift+Seta direita",
        "Próxima aba",
    ),
];

fn take_shortcut(events: &mut Vec<egui::Event>, blocked: bool) -> Option<Shortcut> {
    if blocked {
        return None;
    }
    let modifiers = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
    let (index, action) = events.iter().enumerate().find_map(|(index, event)| {
        let egui::Event::Key {
            key,
            modifiers: held,
            pressed: true,
            repeat: false,
            ..
        } = event
        else {
            return None;
        };
        SHORTCUTS.iter().find_map(|&(action, binding, _, _)| {
            (*key == binding && held.matches_exact(modifiers)).then_some((index, action))
        })
    })?;
    events.remove(index);
    Some(action)
}

fn search_id() -> egui::Id {
    egui::Id::new("session-search")
}

impl RegulusApp {
    pub fn load(dir: &Path, portable: bool, ctx: &egui::Context) -> Self {
        let mut app = Self {
            portable,
            rdp: RdpTabs::new(portable.then_some(dir)),
            ..Self::default()
        };
        let path = dir.join("sessions.toml");
        match Config::load(&path) {
            Ok(config) => {
                app.config = config;
                app.config_path = Some(path);
            }
            Err(error) => app.error = Some(error.to_string()),
        }
        let theme_path = dir.join("theme");
        match load_theme(&theme_path) {
            Ok(theme) => app.theme = theme,
            Err(error) => eprintln!("Não foi possível ler o tema: {error}"),
        }
        app.theme_path = Some(theme_path);
        match Preferences::load(&dir.join("preferences.toml")) {
            Ok(preferences) => app.preferences = preferences,
            Err(error) => {
                app.preferences_load_failed = true;
                app.error = Some(format!("Não foi possível ler as preferências: {error}"))
            }
        }
        app.ssh.set_options(app.preferences.ssh_options());
        ctx.set_theme(app.theme);
        #[cfg(target_os = "linux")]
        crate::preferences::detect_system_theme(ctx.clone());
        app.vault = Some(Vault::new(dir.join("vault.bin")));
        app.vault_dialog = Some(VaultDialog::default());
        match Activation::watch(dir, ctx.clone()) {
            Ok(activation) => app.activation = Some(activation),
            Err(error) => eprintln!("Não foi possível monitorar pedidos de ativação: {error}"),
        }
        app
    }

    pub(crate) fn show_sessions(&mut self, ctx: &egui::Context) {
        let narrow = ctx.available_rect().width() < 600.0;
        let collapsed = narrow || self.preferences.sidebar_collapsed;
        let width = if collapsed {
            58.0
        } else {
            (ctx.available_rect().width() * 0.30).min(230.0) * 0.82
        };
        let margin = if collapsed {
            8
        } else if width >= 176.0 {
            16
        } else if width >= 160.0 {
            8
        } else {
            4
        };
        egui::SidePanel::left("navigation")
            .exact_width(width)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .inner_margin(egui::Margin::same(margin))
                    .fill(ctx.style().visuals.extreme_bg_color),
            )
            .show(ctx, |ui| {
                let show_profile = !collapsed && width > 140.0 && ui.available_height() >= 330.0;
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let label = if collapsed {
                        "Expandir barra lateral"
                    } else {
                        ui.label(egui::RichText::new("NAVEGAÇÃO").size(10.0).strong().weak());
                        "Recolher barra lateral"
                    };
                    let layout = if collapsed {
                        egui::Layout::centered_and_justified(egui::Direction::LeftToRight)
                    } else {
                        egui::Layout::right_to_left(egui::Align::Center)
                    };
                    let rect = egui::Rect::from_min_size(
                        ui.available_rect_before_wrap().min,
                        egui::vec2(ui.available_width(), 32.0),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .id("sidebar-toggle")
                            .max_rect(rect)
                            .layout(layout),
                        |ui| {
                            let toggle = ui.add_enabled(
                                !narrow,
                                egui::Button::new(icons::SIDEBAR_SIMPLE)
                                    .min_size(egui::vec2(32.0, 32.0)),
                            );
                            toggle.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    !narrow && ui.is_enabled(),
                                    label,
                                )
                            });
                            if toggle
                                .on_hover_text(label)
                                .on_disabled_hover_text(
                                    "Alargue a janela para expandir a navegação",
                                )
                                .clicked()
                            {
                                self.toggle_sidebar(ctx);
                            }
                        },
                    );
                });
                let popup = |response: &egui::Response| {
                    let popup = egui::Popup::menu(response);
                    if collapsed {
                        popup.align(egui::RectAlign::RIGHT_START)
                    } else {
                        popup
                    }
                };
                let navigation_height =
                    (ui.available_height() - if show_profile { 70.0 } else { 0.0 }).max(0.0);
                egui::ScrollArea::vertical()
                    .id_salt("navigation-items")
                    .max_height(navigation_height)
                    .min_scrolled_height(0.0)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        let hosts = self.ssh.active().is_none()
                            && self.rdp.active().is_none()
                            && self.help.is_none();
                        if design::sidebar_item(ui, icons::CIRCLES_FOUR, "Hosts", hosts, collapsed)
                            .clicked()
                        {
                            self.ssh.hide();
                            self.rdp.hide();
                        }
                        let vault =
                            design::sidebar_item(ui, icons::VAULT, "Cofre", false, collapsed);
                        popup(&vault)
                            .layout(egui::Layout::top_down(egui::Align::Min))
                            .show(|ui| self.vault_menu(ui));
                        if design::sidebar_item(
                            ui,
                            icons::SHIELD_CHECK,
                            "Known hosts",
                            false,
                            collapsed,
                        )
                        .clicked()
                        {
                            self.help = Some(Help::KnownHosts);
                        }
                        if design::sidebar_item(ui, icons::LIST_BULLETS, "Logs", false, collapsed)
                            .clicked()
                        {
                            self.help = Some(Help::Logs);
                        }
                        if design::sidebar_item(ui, icons::GEAR, "Configurações", false, collapsed)
                            .clicked()
                        {
                            self.settings = Some((self.theme, self.preferences));
                        }
                        let help =
                            design::sidebar_item(ui, icons::QUESTION, "Ajuda", false, collapsed);
                        popup(&help).show(|ui| self.help_menu(ui));
                    });
                if show_profile {
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                        egui::Frame::new()
                            .stroke(ui.visuals().window_stroke)
                            .corner_radius(10)
                            .inner_margin(12)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.colored_label(
                                        ui.visuals().hyperlink_color,
                                        icons::USER_CIRCLE,
                                    );
                                    ui.vertical(|ui| {
                                        ui.strong("Perfil local");
                                        ui.label(
                                            egui::RichText::new("Neste dispositivo")
                                                .size(11.0)
                                                .weak(),
                                        );
                                    });
                                });
                            });
                    });
                }
            });
    }

    fn toggle_sidebar(&mut self, ctx: &egui::Context) {
        self.preferences.sidebar_collapsed = !self.preferences.sidebar_collapsed;
        self.autosave_preferences();
        ctx.request_repaint();
    }

    fn autosave_preferences(&mut self) {
        if !self.preferences_load_failed
            && let Some(path) = &self.theme_path
            && let Err(error) = self
                .preferences
                .save(&path.with_file_name("preferences.toml"))
        {
            self.error = Some(format!("Não foi possível salvar as preferências: {error}"));
        }
    }

    fn hosts(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        if self.folder.is_some_and(|id| {
            !matches!(
                sessions::locate(&self.config.entries, id, None),
                Some((_, Entry::Folder(_)))
            )
        }) {
            self.folder = None;
        }
        let folder_id = self.folder;
        let current_folder =
            folder_id.and_then(|id| sessions::locate(&self.config.entries, id, None));
        let entries = match current_folder {
            Some((_, Entry::Folder(folder))) => folder.entries.as_slice(),
            _ => &self.config.entries,
        };
        let short = ui.available_height() < 250.0;
        let compact = ui.available_width() < 460.0 || short;
        let inset = if ui.available_width() > 600.0 { 24 } else { 6 };
        let breadcrumb = |ui: &mut egui::Ui| {
            if let Some((parent, Entry::Folder(folder))) = current_folder {
                let back = egui::Button::new(format!("{}  Voltar", icons::CARET_LEFT));
                let back = ui.add(if short { back.small() } else { back }).clicked();
                ui.add(egui::Label::new(egui::RichText::new(&folder.name).weak()).truncate())
                    .on_hover_text(&folder.name);
                back.then_some(parent)
            } else {
                None
            }
        };
        ui.scope(|ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(inset, if compact { 2 } else { 12 }))
                .show(ui, |ui| {
                    let vertical_gap = if short {
                        2.0
                    } else if compact {
                        4.0
                    } else {
                        8.0
                    };
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, vertical_gap);
                    ui.spacing_mut().interact_size.y = if compact { 30.0 } else { 36.0 };
                    if !compact {
                        ui.horizontal(|ui| {
                            ui.label(design::title("Hosts", 28.0));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let height = ui.spacing().interact_size.y;
                                    if ui
                                        .add_enabled(
                                            self.config_path.is_some(),
                                            design::primary(
                                                ui,
                                                format!("{}  Novo host", icons::PLUS),
                                            )
                                            .min_size(egui::vec2(110.0, height)),
                                        )
                                        .clicked()
                                    {
                                        action = Some(TreeAction::AddSession(self.folder));
                                    }
                                    for (list, icon, label) in [
                                        (false, icons::SQUARES_FOUR, "Grade"),
                                        (true, icons::LIST_BULLETS, "Lista"),
                                    ] {
                                        let button = ui.add(
                                            egui::Button::new(icon)
                                                .selected(self.list_hosts == list)
                                                .min_size(egui::Vec2::splat(height)),
                                        );
                                        button.widget_info(|| {
                                            egui::WidgetInfo::selected(
                                                egui::WidgetType::Button,
                                                ui.is_enabled(),
                                                self.list_hosts == list,
                                                label,
                                            )
                                        });
                                        if button.on_hover_text(label).clicked() {
                                            self.list_hosts = list;
                                        }
                                    }
                                },
                            );
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        let height = ui.spacing().interact_size.y;
                        let search = ui
                            .add(
                                design::input(egui::TextEdit::singleline(&mut self.search))
                                    .id(search_id())
                                    .margin(egui::Margin {
                                        left: 30,
                                        ..egui::Margin::symmetric(8, 4)
                                    })
                                    .desired_width(if compact { 120.0 } else { 180.0 })
                                    .min_size(egui::vec2(0.0, height))
                                    .vertical_align(egui::Align::Center)
                                    .hint_text("Buscar hosts"),
                            )
                            .on_hover_text("Buscar por nome ou endereço");
                        ui.painter().text(
                            search.rect.left_center() + egui::vec2(9.0, 0.0),
                            egui::Align2::LEFT_CENTER,
                            icons::MAGNIFYING_GLASS,
                            egui::FontId::proportional(16.0),
                            ui.visuals().weak_text_color(),
                        );
                        egui::ComboBox::from_id_salt("filter-host-protocol")
                            .selected_text(
                                ProtocolFilter::CHOICES
                                    .iter()
                                    .find(|(filter, _)| *filter == self.protocol_filter)
                                    .unwrap()
                                    .1,
                            )
                            .show_ui(ui, |ui| {
                                for &(filter, label) in ProtocolFilter::CHOICES {
                                    ui.selectable_value(&mut self.protocol_filter, filter, label);
                                }
                            });
                        let enabled = self.config_path.is_some();
                        let mut actions = |ui: &mut egui::Ui| {
                            if compact
                                && ui
                                    .add_enabled(
                                        enabled,
                                        egui::Button::new(format!("{}  Novo host", icons::PLUS)),
                                    )
                                    .clicked()
                            {
                                action = Some(TreeAction::AddSession(self.folder));
                                ui.close();
                            }
                            let folder = egui::Button::new(format!(
                                "{}  Nova pasta",
                                icons::FOLDER_SIMPLE_PLUS
                            ));
                            if ui.add_enabled(enabled, folder).clicked() {
                                action = Some(TreeAction::AddFolder(self.folder));
                                if compact {
                                    ui.close();
                                }
                            }
                            let label = if compact {
                                "Importar do MobaXterm…"
                            } else {
                                "Importar…"
                            };
                            if ui
                                .add_enabled(enabled, egui::Button::new(label))
                                .on_hover_text("Importar do MobaXterm…")
                                .clicked()
                            {
                                self.dialog_error = None;
                                self.dialog = Some(Dialog::Import(ImportStep::File(String::new())));
                                if compact {
                                    ui.close();
                                }
                            }
                            if compact {
                                ui.separator();
                                for (list, label) in [(false, "Grade"), (true, "Lista")] {
                                    if ui
                                        .selectable_label(self.list_hosts == list, label)
                                        .clicked()
                                    {
                                        self.list_hosts = list;
                                        ui.close();
                                    }
                                }
                            }
                        };
                        if compact {
                            let more = ui.button(icons::DOTS_THREE_VERTICAL);
                            more.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    ui.is_enabled(),
                                    "Mais ações de Hosts",
                                )
                            });
                            egui::Popup::menu(&more.on_hover_text("Mais ações de Hosts"))
                                .layout(egui::Layout::top_down(egui::Align::Min))
                                .show(actions);
                        } else {
                            actions(ui);
                        }
                    });
                    if !short
                        && current_folder.is_some()
                        && let Some(parent) = ui.horizontal(breadcrumb).inner
                    {
                        self.folder = parent;
                    }
                    if compact {
                        ui.spacing_mut().interact_size.y = 22.0;
                    }
                    let query = self.search.trim().to_lowercase();
                    let query = match current_folder {
                        Some((_, Entry::Folder(folder))) => {
                            sessions::folder_query(&folder.name, &query)
                        }
                        _ => &query,
                    };
                    let groups: Vec<_> = entries
                        .iter()
                        .filter_map(|entry| match entry {
                            Entry::Folder(folder) if sessions::matches_tree(entry, query) => {
                                Some(folder)
                            }
                            _ => None,
                        })
                        .collect();
                    if !groups.is_empty() {
                        ui.add_space(if compact { 0.0 } else { 8.0 });
                        if let Some(folder) =
                            Self::host_groups(ui, &groups, folder_id, compact, &mut action)
                        {
                            self.folder = Some(folder);
                        }
                    }
                    ui.add_space(if compact { 0.0 } else { 8.0 });
                    let mut hosts = Vec::new();
                    sessions::collect(entries, query, self.protocol_filter, &mut hosts);
                    ui.horizontal(|ui| {
                        ui.label(design::title(
                            if folder_id.is_none() {
                                "Todos os hosts"
                            } else {
                                "Hosts na pasta"
                            },
                            17.0,
                        ));
                        ui.weak(count_label(hosts.len(), "host", "hosts"));
                        if short && let Some(parent) = breadcrumb(ui) {
                            self.folder = parent;
                        }
                    });
                    egui::ScrollArea::vertical()
                        .id_salt(("host-list", folder_id))
                        .min_scrolled_height(0.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let gap = ui.spacing().item_spacing.x;
                            let available = ui.available_width();
                            let columns = if self.list_hosts {
                                1
                            } else {
                                (((available + gap) / (240.0 + gap)).floor() as usize).clamp(1, 3)
                            };
                            let width = (available - gap * (columns - 1) as f32) / columns as f32;
                            if hosts.is_empty() {
                                ui.weak(if self.config.entries.is_empty() {
                                    "Nenhuma sessão salva."
                                } else {
                                    "Nenhum resultado."
                                });
                            }
                            for row in hosts.chunks(columns) {
                                ui.horizontal(|ui| {
                                    for session in row {
                                        let (pill, icon) = sessions::protocol(session);
                                        let address = if let Some(connection) =
                                            session.target.connection()
                                        {
                                            match &connection.username {
                                                Some(username) => {
                                                    format!("{username}@{}", connection.host)
                                                }
                                                None => connection.host.clone(),
                                            }
                                        } else if let SessionTarget::Wsl(settings) = &session.target
                                        {
                                            settings.distro.clone()
                                        } else {
                                            String::new()
                                        };
                                        let card = sessions::card(
                                            ui,
                                            egui::vec2(width, if compact { 44.0 } else { 66.0 }),
                                            icon,
                                            &session.name,
                                            &address,
                                            Some(pill),
                                            self.selected == Some(session.id),
                                        )
                                        .with_menu(ui, |ui| {
                                            sessions::entry_menu(
                                                ui,
                                                session.id,
                                                false,
                                                session.target.connection().is_some(),
                                                &mut action,
                                            )
                                        });
                                        if card.double_clicked() {
                                            action = Some(TreeAction::Connect(session.id));
                                        } else if card.clicked() {
                                            action = Some(TreeAction::Select(session.id));
                                        }
                                    }
                                });
                            }
                            if let Some(session) = hosts
                                .iter()
                                .find(|session| Some(session.id) == self.selected)
                            {
                                ui.horizontal(|ui| {
                                    ui.label(&session.name);
                                    if ui.button("Conectar").clicked() {
                                        action = Some(TreeAction::Connect(session.id));
                                    }
                                    if matches!(session.target, SessionTarget::Rdp(_))
                                        && ui.button("Abrir no cliente do sistema").clicked()
                                    {
                                        self.rdp.open_system_client(
                                            session,
                                            &self.config.entries,
                                            self.vault.as_ref(),
                                            &mut self.error,
                                        );
                                    }
                                });
                            }
                        });
                })
        });
        if let Some(action) = action {
            self.tree_action(ui.ctx(), action);
        }
    }

    fn host_groups(
        ui: &mut egui::Ui,
        groups: &[&Folder],
        current_folder: Option<Uuid>,
        narrow: bool,
        action: &mut Option<TreeAction>,
    ) -> Option<Uuid> {
        let gap = ui.spacing().item_spacing.x;
        let available = ui.available_width();
        let min_width = if narrow { 120.0 } else { 220.0 };
        let columns = (((available + gap) / (min_width + gap)).floor() as usize)
            .clamp(1, 3)
            .min(groups.len());
        let width = (available - gap * (columns - 1) as f32) / columns as f32;
        let pages = groups.len().div_ceil(columns);
        let id = ui.make_persistent_id(("host-groups-page", current_folder));
        let mut page = ui
            .data(|data| data.get_temp::<usize>(id).unwrap_or_default())
            .min(pages - 1);
        ui.horizontal(|ui| {
            ui.label(design::title("Grupos", 17.0));
            ui.weak(count_label(groups.len(), "grupo", "grupos"));
            if pages > 1 {
                if ui
                    .add_enabled(page > 0, egui::Button::new(icons::CARET_LEFT).small())
                    .on_hover_text("Grupos anteriores")
                    .clicked()
                {
                    page -= 1;
                }
                ui.label(format!("{}/{}", page + 1, pages));
                if ui
                    .add_enabled(
                        page + 1 < pages,
                        egui::Button::new(icons::CARET_RIGHT).small(),
                    )
                    .on_hover_text("Próximos grupos")
                    .clicked()
                {
                    page += 1;
                }
            }
        });
        ui.data_mut(|data| data.insert_temp(id, page));
        let mut opened = None;
        ui.horizontal(|ui| {
            for folder in groups.iter().skip(page * columns).take(columns) {
                let mut hosts = Vec::new();
                sessions::collect(&folder.entries, "", ProtocolFilter::All, &mut hosts);
                let card = sessions::card(
                    ui,
                    egui::vec2(width, if narrow { 32.0 } else { 44.0 }),
                    icons::FOLDER_SIMPLE,
                    &folder.name,
                    &count_label(hosts.len(), "host", "hosts"),
                    None,
                    false,
                )
                .with_menu(ui, |ui| {
                    sessions::entry_menu(ui, folder.id, true, false, action)
                });
                if card.clicked() {
                    opened = Some(folder.id);
                }
            }
        });
        opened
    }

    fn tree_action(&mut self, ctx: &egui::Context, action: TreeAction) {
        match action {
            TreeAction::AddSession(parent) => {
                self.dialog = Some(Dialog::Session(Box::new(SessionEditor::new(parent, None))));
            }
            TreeAction::AddFolder(parent) => {
                self.dialog = Some(Dialog::Folder {
                    parent,
                    existing: None,
                    name: String::new(),
                    default_credential_id: None,
                });
            }
            TreeAction::Select(id) => self.selected = Some(id),
            TreeAction::Connect(id) => {
                self.selected = Some(id);
                self.connect(ctx, id);
            }
            TreeAction::Monitor(id) => {
                self.monitor_server(ctx, id);
            }
            TreeAction::Edit(id) => {
                let Some((parent, entry)) = sessions::locate(&self.config.entries, id, None) else {
                    return;
                };
                self.dialog = Some(match entry {
                    Entry::Session(session) => {
                        Dialog::Session(Box::new(SessionEditor::new(parent, Some(session))))
                    }
                    Entry::Folder(folder) => Dialog::Folder {
                        parent,
                        existing: Some(id),
                        name: folder.name.clone(),
                        default_credential_id: folder.default_credential_id,
                    },
                });
            }
            TreeAction::Duplicate(id) => {
                let Some((parent, entry)) = sessions::locate(&self.config.entries, id, None) else {
                    return;
                };
                let mut entry = entry.clone();
                sessions::duplicate(&mut entry);
                match &mut entry {
                    Entry::Folder(folder) => folder.name.push_str(" (cópia)"),
                    Entry::Session(session) => session.name.push_str(" (cópia)"),
                }
                let mut config = self.config.clone();
                if let Some(siblings) = sessions::children_mut(&mut config.entries, parent) {
                    siblings.push(entry);
                    if let Err(error) = self.store(config) {
                        self.error = Some(error);
                    }
                }
            }
            TreeAction::Delete(id) => {
                if let Some((_, entry)) = sessions::locate(&self.config.entries, id, None) {
                    let name = match entry {
                        Entry::Folder(folder) => &folder.name,
                        Entry::Session(session) => &session.name,
                    };
                    self.dialog = Some(Dialog::Delete {
                        id,
                        name: name.clone(),
                    });
                }
            }
        }
    }

    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let needs_vault = self
            .vault
            .as_ref()
            .is_some_and(|vault| !vault.is_unlocked())
            && !matches!(dialog, Dialog::Folder { .. } | Dialog::Import(_));
        let id = egui::Id::new("session_action");
        let importing = matches!(dialog, Dialog::Import(_));
        let deleting = matches!(dialog, Dialog::Delete { .. });
        let editing_folder = matches!(dialog, Dialog::Folder { .. });
        let editing_host = matches!(dialog, Dialog::Session(_));
        let modal = if editing_folder {
            design::modal_with_popups(ctx, id).frame(
                egui::Frame::popup(&ctx.style()).inner_margin(egui::Margin::symmetric(16, 10)),
            )
        } else if editing_host {
            design::modal_with_popups(ctx, id)
        } else if importing {
            design::modal(ctx, id)
                .frame(egui::Frame::popup(&ctx.style()).inner_margin(egui::Margin::same(12)))
        } else {
            design::modal(ctx, id)
        };
        let frame_margin = modal
            .frame
            .as_ref()
            .map_or(egui::Vec2::ZERO, |frame| frame.total_margin().sum());
        let host_content_size = ctx.content_rect().size() - frame_margin - egui::Vec2::splat(16.0);
        let host_footer_height = 40.0;
        let modal = modal.show(ctx, |ui| {
            if importing {
                ui.set_width(ctx.content_rect().width().min(540.0) - 24.0);
                ui.spacing_mut().item_spacing.y = 6.0;
            } else if editing_folder {
                ui.set_width(ctx.content_rect().width().min(412.0) - 34.0);
                ui.spacing_mut().item_spacing.y = 3.0;
            } else if deleting {
                ui.set_width(ctx.content_rect().width().min(412.0) - 32.0);
            } else {
                ui.set_width(host_content_size.x.clamp(1.0, 558.0));
                ui.spacing_mut().item_spacing.y = 4.0;
            }
            let mut dismissed = false;
            let mut can_submit = true;
            let mut show_cancel = true;
            let button = match &mut dialog {
                Dialog::Session(editor) => {
                    let folder = editor
                        .parent
                        .and_then(|id| sessions::locate(&self.config.entries, id, None))
                        .and_then(|(_, entry)| match entry {
                            Entry::Folder(folder) => Some(folder.name.as_str()),
                            _ => None,
                        })
                        .unwrap_or("Raiz");
                    dismissed = design::dialog_heading(
                        ui,
                        icons::DESKTOP_TOWER,
                        editor.title(),
                        &format!("Pasta: {folder}"),
                    );
                    ui.separator();
                    if let Some(error) = &self.dialog_error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    let header = ui.cursor().top() - ui.min_rect().top();
                    let footer = 6.0 + host_footer_height + 2.0 * ui.spacing().item_spacing.y;
                    let height = (host_content_size.y - header - footer).max(1.0);
                    editor.show(ui, &self.config.entries, height, self.vault.as_ref());
                    "Salvar host"
                }
                Dialog::Import(step) => {
                    dismissed = design::dialog_heading(
                        ui,
                        icons::FOLDER_SIMPLE,
                        "Importar do MobaXterm",
                        "SESSÕES SSH E RDP",
                    );
                    ui.separator();
                    match step {
                        ImportStep::File(path) => {
                            if let Some(picker) = &self.import_picker {
                                match picker.try_recv() {
                                    Ok(file) => {
                                        self.import_picker = None;
                                        if let Some(file) = file {
                                            *path = file.to_string_lossy().into_owned();
                                            self.dialog_error = None;
                                        }
                                    }
                                    Err(mpsc::TryRecvError::Disconnected) => {
                                        self.import_picker = None;
                                        self.dialog_error = Some("Não foi possível abrir o seletor de arquivos.".into());
                                    }
                                    Err(mpsc::TryRecvError::Empty) => {}
                                }
                            }
                            if let Some(file) = ui.input(|input| {
                                input
                                    .raw
                                    .dropped_files
                                    .first()
                                    .and_then(|file| file.path.clone())
                            }) {
                                *path = file.to_string_lossy().into_owned();
                                self.dialog_error = None;
                            }
                            ui.label("Selecione ou arraste um arquivo .mxtsessions, ou informe o caminho:");
                            let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                            ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add_enabled(self.import_picker.is_none(), egui::Button::new("Procurar…")).clicked() {
                                    match pick_mobaxterm_file(ctx.clone()) {
                                        Ok(picker) => self.import_picker = Some(picker),
                                        Err(_) => self.dialog_error = Some("Não foi possível abrir o seletor de arquivos.".into()),
                                    }
                                }
                                if ui.add(design::input(
                                    egui::TextEdit::singleline(path).desired_width(f32::INFINITY),
                                )).changed() {
                                    self.dialog_error = None;
                                }
                            });
                            ui.weak(
                                "As sessões vão para uma nova pasta. Senhas não são importadas.",
                            );
                            can_submit = self.import_picker.is_none() && !path.trim().is_empty();
                            "Prévia"
                        }
                        ImportStep::Preview(report) => {
                            can_submit = report.sessions > 0;
                            show_import_report(ui, report, None);
                            "Importar"
                        }
                        ImportStep::Done(folder, report) => {
                            show_import_report(ui, report, Some(folder));
                            show_cancel = false;
                            "Fechar"
                        }
                    }
                }
                Dialog::Folder { name, existing, default_credential_id, .. } => {
                    ui.heading(if existing.is_some() {
                        "Editar pasta"
                    } else {
                        "Nova pasta"
                    });
                    ui.label("Nome");
                    let width = ui.available_width();
                    ui.add(design::input(egui::TextEdit::singleline(name).desired_width(width)));
                    ui.label("Credencial padrão");
                    let vault = self.vault.as_ref();
                    let selected = default_credential_id.and_then(|id| crate::credentials::lookup(vault, id).ok());
                    let menu_height = (ctx.content_rect().height() - 264.0).clamp(48.0, 144.0);
                    let credentials = egui::ComboBox::from_id_salt("folder-credential")
                        .width(width)
                        .height(menu_height)
                        .truncate()
                        .popup_style(egui::style::StyleModifier::new(|style| {
                            egui::containers::menu::menu_style(style);
                            style.spacing.interact_size.y = 24.0;
                            style.spacing.item_spacing.y = 4.0;
                        }))
                        .selected_text(selected.map_or(if default_credential_id.is_some() { "Credencial do cofre" } else { "Sem padrão" }, |credential| credential.name.as_str()))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(default_credential_id, None, "Sem padrão");
                            if let Some(credentials) = vault.and_then(|vault| vault.named_credentials().ok()) {
                                for (&id, credential) in credentials {
                                    ui.selectable_value(default_credential_id, Some(id), &credential.name);
                                }
                            } else {
                                ui.weak("Abra o cofre para escolher outra credencial.");
                            }
                            ui.min_size().y.min(menu_height)
                        });
                    if let Some(height) = credentials.inner {
                        let frame_height = egui::Frame::popup(ui.style()).total_margin().sum().y;
                        ui.add_space(height + frame_height + ui.spacing().item_spacing.y);
                    }
                    "Salvar"
                }
                Dialog::Delete { name, .. } => {
                    ui.heading("Confirmar exclusão");
                    ui.label(format!("Excluir «{name}» e todo o seu conteúdo?"));
                    "Excluir"
                }
            };
            if !editing_host && let Some(error) = &self.dialog_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.separator();
            let actions = |ui: &mut egui::Ui| {
                let save = ui
                    .add_enabled(can_submit, design::primary(ui, button))
                    .clicked();
                let cancel = (show_cancel && ui.button("Cancelar").clicked()) || dismissed;
                let vault = needs_vault && ui.button("Abrir cofre").clicked();
                (save, cancel, vault)
            };
            let layout = egui::Layout::right_to_left(egui::Align::Center);
            if importing || deleting || editing_host || editing_folder {
                let height = if editing_host {
                    host_footer_height
                } else if importing {
                    40.0
                } else {
                    ui.spacing().interact_size.y
                };
                let row = egui::vec2(ui.available_width(), height);
                ui.allocate_ui_with_layout(row, layout, actions).inner
            } else {
                ui.with_layout(layout, actions).inner
            }
        });
        if modal.inner.1 || modal.should_close() {
            self.dialog_error = None;
            self.import_picker = None;
            return;
        }
        if modal.inner.2 {
            self.vault_dialog = Some(VaultDialog::default());
        }
        if modal.inner.0 {
            self.dialog_error = None;
            match self.submit_dialog(&mut dialog) {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => self.dialog_error = Some(error),
            }
        }
        self.dialog = Some(dialog);
    }

    fn submit_dialog(&mut self, dialog: &mut Dialog) -> Result<bool, String> {
        if let Dialog::Import(step) = dialog {
            return self.submit_import(step);
        }
        let mut config = self.config.clone();
        let mut new_credential = None;
        let mut selected = self.selected;
        match dialog {
            Dialog::Import(_) => unreachable!(),
            Dialog::Session(editor) => {
                let mut session = editor.session().map_err(|error| {
                    editor.show_session_error(&error);
                    error.message
                })?;
                if let Some(id) = session.named_credential_id
                    && !matches!(
                        sessions::locate(&self.config.entries, session.id, None),
                        Some((_, Entry::Session(previous))) if previous.named_credential_id == Some(id) && std::mem::discriminant(&previous.target) == std::mem::discriminant(&session.target)
                    )
                {
                    crate::credentials::lookup_for(
                        self.vault.as_ref(),
                        id,
                        matches!(session.target, SessionTarget::Rdp(_)),
                    )?;
                }
                if session.inherit_credential
                    && !matches!(sessions::locate(&self.config.entries, session.id, None), Some((_, Entry::Session(previous))) if previous.inherit_credential && std::mem::discriminant(&previous.target) == std::mem::discriminant(&session.target))
                {
                    let (id, _) =
                        crate::credentials::inherited(&self.config.entries, editor.parent)?;
                    crate::credentials::lookup_for(
                        self.vault.as_ref(),
                        id,
                        matches!(session.target, SessionTarget::Rdp(_)),
                    )?;
                }
                let credential = editor.password().map(|password| (Uuid::new_v4(), password));
                if let Some((id, _)) = credential {
                    session.credential_id = Some(id);
                }
                selected = Some(session.id);
                let siblings = session_children(&mut config, editor.parent)?;
                update_entry(siblings, editor.existing, Entry::Session(session));
                for session in saved_sessions(&config.entries) {
                    let Err(error) = resolve_jump_hosts(&config.entries, session) else {
                        continue;
                    };
                    let previous = sessions::locate(&self.config.entries, session.id, None)
                        .and_then(|(_, entry)| match entry {
                            Entry::Session(previous) => {
                                resolve_jump_hosts(&self.config.entries, previous).err()
                            }
                            Entry::Folder(_) => None,
                        });
                    if !previous.is_some_and(|previous| error.same_issue(&previous)) {
                        editor.show_jump_error();
                        return Err(format!("Rota SSH de «{}» inválida: {error}", session.name));
                    }
                }
                if let Some((id, password)) = credential {
                    self.unlocked_vault()?
                        .set_password(id, password.clone())
                        .map_err(|error| error.to_string())?;
                    new_credential = Some(id);
                }
            }
            Dialog::Folder {
                parent,
                existing,
                name,
                default_credential_id,
            } => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("Informe o nome da pasta.".into());
                }
                let clears_last_default = default_credential_id.is_none()
                    && crate::credentials::inherited(&config.entries, *parent).is_err();
                let siblings = session_children(&mut config, *parent)?;
                if let Some(id) = existing {
                    if let Some(Entry::Folder(folder)) =
                        siblings.iter_mut().find(|entry| entry.id() == *id)
                    {
                        if clears_last_default && folder.default_credential_id.is_some() {
                            let mut affected = Vec::new();
                            collect_folder_inheritors(&folder.entries, "", &mut affected);
                            if !affected.is_empty() {
                                return Err(format!(
                                    "Não é possível remover o padrão sem deixar estes hosts sem credencial: {}.",
                                    affected.join(", ")
                                ));
                            }
                        }
                        folder.name = name.into();
                        folder.default_credential_id = *default_credential_id;
                    }
                } else {
                    siblings.push(Entry::Folder(Folder {
                        default_credential_id: *default_credential_id,
                        id: Uuid::new_v4(),
                        name: name.into(),
                        entries: Vec::new(),
                    }));
                }
            }
            Dialog::Delete { id, .. } => {
                if let Some((parent, entry)) = sessions::locate(&config.entries, *id, None) {
                    let dependents = jump_dependents(&config.entries, entry);
                    if !dependents.is_empty() {
                        return Err(format!(
                            "Não é possível excluir: estes hosts dependem dos saltos selecionados: {}.",
                            dependents.join(", ")
                        ));
                    }
                    session_children(&mut config, parent)?.retain(|entry| entry.id() != *id);
                    selected = selected
                        .filter(|id| sessions::locate(&config.entries, *id, None).is_some());
                }
            }
        }

        if let Err(mut error) = self.store(config) {
            if let Some(id) = new_credential
                && let Some(vault) = &mut self.vault
                && let Err(cleanup) = vault.remove_password(id)
            {
                error.push_str(&format!(
                    " Não foi possível limpar a nova credencial: {cleanup}"
                ));
            }
            return Err(error);
        }
        self.selected = selected;
        Ok(true)
    }

    fn submit_import(&mut self, step: &mut ImportStep) -> Result<bool, String> {
        match step {
            ImportStep::File(path) => {
                let path = Path::new(path.trim());
                if !path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("mxtsessions"))
                {
                    return Err("Selecione um arquivo .mxtsessions.".into());
                }
                *step = ImportStep::Preview(
                    mobaxterm::Import::load(path).map_err(|error| error.to_string())?,
                );
            }
            ImportStep::Preview(report) => {
                if report.sessions == 0 {
                    return Err("Não há sessões SSH ou RDP para importar.".into());
                }
                let mut config = self.config.clone();
                let base = "Importado do MobaXterm";
                let names = config
                    .entries
                    .iter()
                    .map(|entry| match entry {
                        Entry::Folder(folder) => folder.name.as_str(),
                        Entry::Session(session) => session.name.as_str(),
                    })
                    .collect::<BTreeSet<_>>();
                let mut name = base.to_owned();
                let mut suffix = 2;
                while names.contains(name.as_str()) {
                    name = format!("{base} ({suffix})");
                    suffix += 1;
                }
                let id = Uuid::new_v4();
                config.entries.push(Entry::Folder(Folder {
                    default_credential_id: None,
                    id,
                    name: name.clone(),
                    entries: report.entries.clone(),
                }));
                self.store(config)?;
                self.folder = Some(id);
                self.selected = None;
                self.search.clear();
                self.protocol_filter = ProtocolFilter::default();
                *step = ImportStep::Done(name, std::mem::take(report));
            }
            ImportStep::Done(..) => return Ok(true),
        }
        Ok(false)
    }

    fn unlocked_vault(&mut self) -> Result<&mut Vault, String> {
        self.vault
            .as_mut()
            .filter(|vault| vault.is_unlocked())
            .ok_or_else(|| "Abra o cofre para alterar credenciais.".into())
    }

    fn store(&mut self, config: Config) -> Result<(), String> {
        let mut old_ids = BTreeSet::new();
        let mut new_ids = BTreeSet::new();
        sessions::private_credentials(&self.config.entries, &mut old_ids);
        sessions::private_credentials(&config.entries, &mut new_ids);
        let mut unreferenced = old_ids.difference(&new_ids).peekable();
        if unreferenced.peek().is_some() {
            self.unlocked_vault()?;
        }

        config
            .save(
                self.config_path
                    .as_deref()
                    .ok_or("Configuração indisponível.")?,
            )
            .map_err(|error| error.to_string())?;
        self.config = config;
        for &id in unreferenced {
            if let Some(vault) = &mut self.vault
                && let Err(error) = vault.remove_password(id)
            {
                self.error = Some(format!(
                    "Sessões salvas, mas não foi possível limpar uma credencial: {error}"
                ));
            }
        }
        Ok(())
    }

    fn monitor_server(&mut self, ctx: &egui::Context, id: Uuid) {
        let Some(target) = server_monitor::Target::from_saved(&self.config.entries, id) else {
            self.error =
                Some("O cadastro deste host não está mais disponível para monitoramento.".into());
            return;
        };
        match ServerMonitor::open(ctx, target) {
            Ok(monitor) => self.server_monitor = Some(monitor),
            Err(error) => self.error = Some(error),
        }
    }

    fn connect(&mut self, ctx: &egui::Context, id: Uuid) {
        if let Some((_, Entry::Session(session))) = sessions::locate(&self.config.entries, id, None)
            && let Some(dir) = self.config_path.as_deref().and_then(Path::parent)
        {
            match session.target {
                SessionTarget::Ssh(_) => {
                    self.rdp.hide();
                    self.ssh.open(
                        ctx,
                        session.clone(),
                        &self.config.entries,
                        self.vault.as_ref(),
                        dir,
                    );
                }
                SessionTarget::Rdp(_) => {
                    self.ssh.hide();
                    self.rdp.open(
                        ctx,
                        session.clone(),
                        &self.config.entries,
                        self.vault.as_ref(),
                        dir,
                    );
                }
                SessionTarget::Wsl(_) => {
                    #[cfg(windows)]
                    {
                        self.rdp.hide();
                        self.ssh
                            .open(ctx, session.clone(), &self.config.entries, None, dir);
                    }
                    #[cfg(not(windows))]
                    {
                        self.error =
                            Some("Sessões WSL locais estão disponíveis apenas no Windows.".into());
                    }
                }
            }
        }
    }

    fn vault_menu(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().interact_size.y = 28.0;
        ui.spacing_mut().button_padding.x = 10.0;
        ui.spacing_mut().item_spacing.y = 2.0;
        if let Some(vault) = &mut self.vault {
            if vault_menu_item(ui, icons::VAULT, "Credenciais…").clicked() {
                self.credential_catalog = Some(crate::credentials::Catalog::default());
                if !vault.is_unlocked() {
                    self.vault_dialog = Some(VaultDialog::default());
                }
                ui.close();
            }
            if vault.is_unlocked() {
                if vault_menu_item(ui, icons::LOCK_KEY, "Bloquear cofre").clicked() {
                    vault.lock();
                    self.credential_catalog = None;
                    ui.close();
                }
                if vault_menu_item(ui, icons::KEY, "Trocar senha mestra…").clicked() {
                    self.vault_dialog = Some(VaultDialog::change_password());
                    ui.close();
                }
            } else if vault_menu_item(ui, icons::LOCK_KEY_OPEN, "Abrir cofre…").clicked() {
                self.vault_dialog = Some(VaultDialog::default());
                ui.close();
            }
            #[cfg(all(feature = "keyring", any(target_os = "linux", target_os = "windows")))]
            if !self.portable
                && vault_menu_item(ui, icons::KEY, "Esquecer senha lembrada").clicked()
            {
                if let Err(error) = vault.forget_master_password() {
                    self.error = Some(error.to_string());
                }
                ui.close();
            }
        }
    }

    fn show_credential_catalog(&mut self, ctx: &egui::Context) {
        use crate::credentials::Action;
        let Some(mut catalog) = self.credential_catalog.take() else {
            return;
        };
        let Some(vault) = self.vault.as_ref().filter(|vault| vault.is_unlocked()) else {
            return;
        };
        let result = match catalog.show(
            ctx,
            vault,
            &self.config.entries,
            self.preferences.allow_delete_used_credentials,
        ) {
            Some(Action::Close) => return,
            Some(Action::Save(id, credential)) => Some(self.unlocked_vault().and_then(|vault| {
                vault
                    .set_named_credential(id, credential)
                    .map_err(|error| error.to_string())
            })),
            Some(Action::Delete(id)) => Some(self.delete_named_credential(id)),
            None => None,
        };
        if let Some(result) = result {
            catalog.finish(result);
        }
        self.credential_catalog = Some(catalog);
    }

    fn delete_named_credential(&mut self, id: Uuid) -> Result<(), String> {
        let hosts = crate::credentials::used_by(&self.config.entries, id);
        if !hosts.is_empty() {
            if !self.preferences.allow_delete_used_credentials {
                return Err("Não é possível excluir uma credencial em uso.".into());
            }
            let credential = crate::credentials::lookup(self.vault.as_ref(), id)?;
            let mut config = self.config.clone();
            crate::credentials::detach(&mut config.entries, id, credential);
            let previous = self.config.clone();
            self.store(config)?;
            if let Err(error) = self.unlocked_vault()?.remove_named_credential(id) {
                return match self.store(previous) {
                    Ok(()) => Err(error.to_string()),
                    Err(restore) => Err(format!(
                        "A credencial não foi excluída: {error}. Não foi possível restaurar os vínculos: {restore}"
                    )),
                };
            }
            Ok(())
        } else {
            self.unlocked_vault()?
                .remove_named_credential(id)
                .map_err(|error| error.to_string())
        }
    }

    fn help_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_width(210.0);
        for (item, icon, label) in [
            (Help::About, icons::INFO, "Sobre"),
            (Help::Shortcuts, icons::KEYBOARD, "Atalhos"),
        ] {
            if design::menu_item(ui, icon, label).clicked() {
                self.help = Some(item);
                ui.close();
            }
        }
    }

    fn top_bar(ctx: &egui::Context) {
        let frame = egui::Frame::side_top_panel(&ctx.style())
            .fill(ctx.style().visuals.extreme_bg_color)
            .inner_margin(if ctx.available_rect().width() < 560.0 {
                egui::Margin::symmetric(8, 6)
            } else {
                egui::Margin::symmetric(24, 11)
            });
        egui::TopBottomPanel::top("toolbar")
            .frame(frame)
            .show(ctx, |ui| {
                ui.label(design::title(format!("{}  Regulus", icons::ASTERISK), 16.0));
            });
    }

    fn status_bar(&self, ctx: &egui::Context) {
        if self.preferences.sidebar_collapsed {
            return;
        }
        let active = self.ssh.active().is_some() || self.rdp.active().is_some();
        let frame = egui::Frame::side_top_panel(&ctx.style())
            .fill(ctx.style().visuals.extreme_bg_color)
            .inner_margin(egui::Margin::symmetric(24, 7));
        egui::TopBottomPanel::bottom("app-status")
            .frame(frame)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let status = if active {
                        "Sessão aberta"
                    } else {
                        "Nenhuma sessão ativa"
                    };
                    ui.label(
                        egui::RichText::new(format!("{}  {status}", icons::CIRCLE))
                            .size(11.0)
                            .weak(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("Regulus {}", env!("CARGO_PKG_VERSION")))
                                .size(11.0)
                                .weak(),
                        );
                        if let Some(vault) = &self.vault {
                            let unlocked = vault.is_unlocked();
                            let (icon, label) = if unlocked {
                                (icons::LOCK_KEY_OPEN, "Cofre desbloqueado")
                            } else {
                                (icons::LOCK_KEY, "Cofre bloqueado")
                            };
                            let text = egui::RichText::new(format!("{icon}  {label}")).size(11.0);
                            ui.label(if unlocked {
                                text.color(ui.visuals().hyperlink_color)
                            } else {
                                text.weak()
                            });
                        }
                    });
                });
            });
    }

    fn show_help(&mut self, ctx: &egui::Context) {
        let Some(help) = self.help else { return };
        let modal = design::modal(ctx, egui::Id::new("workspace-info")).show(ctx, |ui| {
            ui.set_width(ctx.content_rect().width().min(480.0) - 32.0);
            let title = match help {
                Help::About => "Sobre o Regulus",
                Help::Shortcuts => "Atalhos de teclado",
                Help::KnownHosts => "Known hosts",
                Help::Logs => "Logs",
            };
            let icon = match help { Help::About => icons::INFO, Help::Shortcuts => icons::KEYBOARD, Help::KnownHosts => icons::SHIELD_CHECK, Help::Logs => icons::LIST_BULLETS };
            let close = design::dialog_heading(ui, icon, title, "");
            ui.separator();
            match help {
                Help::About => {
                    ui.label(format!("Regulus {} · Windows e Linux", env!("CARGO_PKG_VERSION")));
                    ui.label("Conexões SSH e RDP e transferências de arquivos por SFTP.");
                    ui.label("Inter e JetBrains Mono: SIL OFL 1.1. Ícones Phosphor: MIT.");
                    ui.hyperlink_to("Código e licenças no GitHub", "https://github.com/thaus03/Regulus");
                }
                Help::Shortcuts => {
                    egui::Grid::new("shortcut-rows").striped(true).show(ui, |ui| {
                        for (_, _, binding, label) in SHORTCUTS {
                            ui.label(label);
                            ui.monospace(binding);
                            ui.end_row();
                        }
                        for (label, binding) in [
                            ("Entrar/sair do modo foco", "Ctrl+Shift+F11"),
                            ("Trocar aba no modo foco", "Ctrl+Tab / Ctrl+PgUp / Ctrl+PgDn"),
                            ("Zoom do terminal SSH", "Ctrl+roda / Ctrl+= / Ctrl+-"),
                            ("Restaurar zoom do terminal SSH", "Ctrl+0"),
                        ] {
                            ui.label(label);
                            ui.monospace(binding);
                            ui.end_row();
                        }
                    });
                ui.weak("Os atalhos de modo foco funcionam na sessão ativa. Os demais atalhos de navegação não são interceptados enquanto um terminal, uma sessão RDP ou um campo de texto estiver com foco.");
                }
                Help::KnownHosts => {
                    ui.weak("Chaves SSH salvas pelo Regulus neste dispositivo.");
                    let result = self.config_path.as_deref().and_then(Path::parent).map(|dir| std::fs::read_to_string(dir.join("known_hosts")));
                    match result {
                        Some(Ok(entries)) => {
                            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                                for host in entries.lines().filter_map(|line| {
                                    let mut fields = line.split_whitespace();
                                    let first = fields.next()?;
                                    if first.starts_with('#') { None }
                                    else if first.starts_with('@') { fields.next() }
                                    else { Some(first) }
                                }) {
                                    ui.monospace(host);
                                }
                            });
                        }
                        Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => { ui.label(error.to_string()); }
                        _ => { ui.weak("Nenhuma chave salva."); }
                    }
                }
                Help::Logs => {
                    ui.weak("Diagnóstico local desta execução.");
                    ui.label(self.error.as_deref().unwrap_or("Nenhum erro do aplicativo registrado."));
                }
            }
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(design::primary(ui, "Fechar")).clicked() || close
            }).inner
        });
        if modal.inner || modal.should_close() {
            self.help = None;
        }
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        let Some((theme, prefs)) = &mut self.settings else {
            return;
        };
        let saved = (self.theme, self.preferences);
        let modal = design::modal_with_popups(ctx, egui::Id::new("local-preferences"));
        let frame_margin = modal.frame.as_ref().unwrap().total_margin().sum();
        let content_size = ctx.content_rect().size() - frame_margin - egui::Vec2::splat(16.0);
        let section_id = egui::Id::new("preferences-section");
        let mut section: SettingsSection = ctx
            .data_mut(|data| data.get_temp(section_id))
            .unwrap_or_default();
        let modal = modal.show(ctx, |ui| {
            let width = content_size.x.clamp(1.0, 680.0);
            let compact = width < 560.0;
            ui.set_width(width);
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            ui.spacing_mut().interact_size.y = 28.0;
            let close = ui
                .horizontal(|ui| {
                    ui.label(design::title("Configurações", 21.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.button(icons::X).on_hover_text("Fechar").clicked()
                    })
                    .inner
                })
                .inner;
            ui.add(egui::Separator::default().spacing(4.0));
            if compact {
                egui::ComboBox::from_id_salt("section-selector")
                    .width(width - 24.0)
                    .selected_text(section.icon_label())
                    .show_ui(ui, |ui| {
                        for candidate in SettingsSection::ALL {
                            ui.selectable_value(&mut section, candidate, candidate.icon_label());
                        }
                    });
            }
            let header_height = ui.cursor().top() - ui.min_rect().top();
            let separator_height = 4.0;
            let button_height = 36.0;
            let footer_height =
                separator_height + button_height + 2.0 * ui.spacing().item_spacing.y;
            let body_height = (content_size.y - header_height - footer_height).clamp(1.0, 192.0);
            let mut show_section = |ui: &mut egui::Ui, section: SettingsSection| {
                let mut y = body_height;
                if !compact {
                    ui.label(design::title(section.title(), 17.0));
                    ui.add_space(4.0);
                    y -= 36.0;
                }
                egui::ScrollArea::vertical()
                    .id_salt(section.title())
                    .max_height(y.max(1.0))
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        prefs.show(ui, theme, section);
                    });
            };
            if compact {
                show_section(ui, section);
            } else {
                let navigation_width = 160.0;
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(navigation_width, body_height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            for candidate in SettingsSection::ALL {
                                let active = section == candidate;
                                let response = ui.add_sized(
                                    [navigation_width, 28.0],
                                    egui::Button::selectable(
                                        active,
                                        (
                                            egui::RichText::new(candidate.icon_label()).size(13.0),
                                            egui::Atom::grow(),
                                        ),
                                    )
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                );
                                if active {
                                    let rect = egui::Rect::from_min_size(
                                        response.rect.left_top() + egui::vec2(2.0, 4.0),
                                        egui::vec2(3.0, response.rect.height() - 8.0),
                                    );
                                    ui.painter()
                                        .rect_filled(rect, 2, ui.visuals().hyperlink_color);
                                }
                                if response.clicked() {
                                    section = candidate;
                                }
                            }
                        },
                    );
                    ui.add_space(16.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), body_height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| show_section(ui, section),
                    );
                });
            }
            ui.add(egui::Separator::default().spacing(separator_height));
            ui.allocate_ui_with_layout(
                egui::vec2(width, button_height),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    let changed = (*theme, *prefs) != saved;
                    let save = ui
                        .add_enabled(
                            changed,
                            design::primary(ui, "Salvar").min_size(egui::vec2(96.0, button_height)),
                        )
                        .clicked();
                    let cancel = ui
                        .add(
                            egui::Button::new("Cancelar").min_size(egui::vec2(96.0, button_height)),
                        )
                        .clicked();
                    (cancel || close, save)
                },
            )
            .inner
        });
        ctx.data_mut(|data| data.insert_temp(section_id, section));
        if modal.inner.0 || modal.should_close() {
            self.settings = None;
        } else if modal.inner.1 {
            if let Some(path) = &self.theme_path {
                let saved = prefs
                    .save(&path.with_file_name("preferences.toml"))
                    .and_then(|()| {
                        self.preferences_load_failed = false;
                        save_theme(path, *theme)
                    });
                if let Err(error) = saved {
                    self.error = Some(format!("Não foi possível salvar as preferências: {error}"));
                    self.settings = None;
                    return;
                }
            }
            self.preferences = *prefs;
            self.ssh.set_options(prefs.ssh_options());
            self.theme = *theme;
            ctx.set_theme(*theme);
            self.vault_deadline = None;
            self.settings = None;
        }
    }

    fn auto_lock_vault(&mut self, ctx: &egui::Context) {
        let Some(vault) = self.vault.as_mut().filter(|vault| vault.is_unlocked()) else {
            self.vault_deadline = None;
            self.vault_repaint = None;
            return;
        };
        if self.preferences.vault_timeout_minutes == 0 {
            self.vault_deadline = None;
            self.vault_repaint = None;
            return;
        }
        let now = Instant::now();
        if self.vault_deadline.is_some_and(|deadline| now >= deadline) {
            vault.lock();
            self.vault_dialog = None;
            self.credential_catalog = None;
            self.vault_deadline = None;
            self.vault_repaint = None;
            return;
        }
        if self.vault_deadline.is_none()
            || ctx.input(|input| {
                input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::PointerMoved(_)
                            | egui::Event::PointerButton { .. }
                            | egui::Event::MouseWheel { .. }
                            | egui::Event::Key { .. }
                            | egui::Event::Text(_)
                            | egui::Event::Touch { .. }
                            | egui::Event::Ime(_)
                    )
                })
            })
        {
            let deadline =
                now + Duration::from_secs(u64::from(self.preferences.vault_timeout_minutes) * 60);
            self.vault_deadline = Some(deadline);
            let repaint = self
                .vault_repaint
                .get_or_insert_with(|| vault_repaint_timer(ctx.clone()));
            let _ = repaint.send(deadline);
        }
    }

    fn workspace_tabs(&mut self, ui: &mut egui::Ui, multi: bool, focus_label: &str) -> bool {
        let dir = self.config_path.as_deref().and_then(Path::parent);
        let tabs = self
            .ssh
            .tab_specs()
            .map(|tab| (tab, false))
            .chain(
                self.rdp
                    .tab_specs()
                    .filter(|_| !multi)
                    .map(|tab| (tab, true)),
            )
            .collect::<Vec<_>>();
        if tabs.is_empty() {
            self.tabs_overflow_open = false;
            return false;
        }
        let active = self.ssh.active().or_else(|| self.rdp.active());
        let active = tabs.iter().position(|(tab, _)| Some(tab.id) == active);
        let gap = 4.0;
        let overflow_label = |count| format!("{} {count} abas", icons::CARET_DOWN);
        let overflow_width = ui
            .painter()
            .layout_no_wrap(
                overflow_label(tabs.len()),
                egui::TextStyle::Button.resolve(ui.style()),
                egui::Color32::PLACEHOLDER,
            )
            .size()
            .x
            + 2.0 * ui.spacing().button_padding.x;
        let widths = design::fit_tabs(
            &tabs
                .iter()
                .map(|(tab, _)| tab.width(ui))
                .collect::<Vec<_>>(),
            active,
            ui.available_width(),
            gap,
            overflow_width,
        );
        let hidden: HashSet<_> = tabs
            .iter()
            .zip(&widths)
            .filter_map(|((tab, _), width)| width.is_none().then_some(tab.id))
            .collect();
        let hidden_count = hidden.len();
        let ssh_count = tabs.iter().take_while(|(_, rdp)| !rdp).count();
        let action = (!multi).then_some(focus_label);
        let mut overflow_action = None;
        let mut toggle_focus = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.spacing_mut().interact_size.y = design::TAB_HEIGHT;
                let (selected, focus) = self.ssh.tabs(
                    ui,
                    &widths[..ssh_count],
                    &self.config.entries,
                    self.vault.as_ref(),
                    dir,
                    action,
                );
                if selected {
                    self.rdp.hide();
                }
                let mut toggle = focus;
                if !multi {
                    let (selected, focus) = self.rdp.tabs(
                        ui,
                        &widths[ssh_count..],
                        &self.config.entries,
                        self.vault.as_ref(),
                        dir,
                        action,
                    );
                    if selected {
                        self.ssh.hide();
                    }
                    toggle |= focus;
                }
                if hidden_count != 0 {
                    let button = ui.add_sized(
                        [overflow_width, design::TAB_HEIGHT],
                        egui::Button::new(overflow_label(hidden_count)),
                    );
                    let height = (ui.ctx().content_rect().height() * 0.55).min(280.0);
                    if button.clicked() {
                        self.tabs_overflow_open = !self.tabs_overflow_open;
                    }
                    design::tab_overflow_popup(&button)
                        .open_bool(&mut self.tabs_overflow_open)
                        .width(224.0)
                        .show(|ui| {
                            ui.set_width(224.0);
                            ui.spacing_mut().interact_size.y = 24.0;
                            ui.spacing_mut().item_spacing.y = 4.0;
                            egui::ScrollArea::vertical()
                                .max_height(height)
                                .show(ui, |ui| {
                                    let tabs = self.ssh.tab_specs().map(|tab| (tab, false)).chain(
                                        self.rdp
                                            .tab_specs()
                                            .filter(|_| !multi)
                                            .map(|tab| (tab, true)),
                                    );
                                    for (tab, rdp) in tabs {
                                        if hidden.contains(&tab.id) {
                                            let (clicked, item) = tab.overflow_item(
                                                ui,
                                                design::TabMenu {
                                                    focus: action,
                                                    terminal_export: !rdp,
                                                },
                                            );
                                            if clicked || item.is_some() {
                                                overflow_action = Some((tab.id, rdp, item));
                                                ui.close();
                                            }
                                        }
                                    }
                                });
                        });
                } else {
                    self.tabs_overflow_open = false;
                }
                toggle
            })
            .inner;
        if let Some((id, rdp, item)) = overflow_action {
            if rdp {
                let (selected, focus) = self.rdp.tab_action(
                    ui.ctx(),
                    id,
                    item,
                    &self.config.entries,
                    self.vault.as_ref(),
                    dir,
                );
                if selected {
                    self.ssh.hide();
                }
                toggle_focus |= focus;
            } else {
                let (selected, focus) = self.ssh.tab_action(
                    ui.ctx(),
                    id,
                    item,
                    &self.config.entries,
                    self.vault.as_ref(),
                    dir,
                );
                if selected {
                    self.rdp.hide();
                }
                toggle_focus |= focus;
            }
            ui.ctx().request_repaint();
        }
        toggle_focus
    }

    fn show_workspace(&mut self, ui: &mut egui::Ui) {
        let multi = self.ssh.in_multi_exec();
        let compact = self.focus_mode || multi;
        let focus_label = if self.focus_mode {
            EXIT_FOCUS
        } else {
            ENTER_FOCUS
        };
        let mut toggle_focus = self.workspace_tabs(ui, multi, focus_label);
        let dir = self.config_path.as_deref().and_then(Path::parent);
        let has_session = self.ssh.active().is_some() || self.rdp.active().is_some();
        let new_host = ui
            .horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 24.0;
                ui.spacing_mut().button_padding = egui::vec2(4.0, 4.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.visuals_mut().button_frame = false;
                if !compact {
                    let home = ui
                        .add(egui::Button::new(icons::HOUSE_SIMPLE).selected(!has_session))
                        .on_hover_text("Início");
                    home.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::Button,
                            ui.is_enabled(),
                            !has_session,
                            "Início",
                        )
                    });
                    if home.clicked() {
                        self.ssh.hide();
                        self.rdp.hide();
                    }
                }
                let new_host = !compact
                    && ui
                        .add_enabled(dir.is_some(), egui::Button::new(icons::PLUS))
                        .on_hover_text("Novo host")
                        .clicked();
                if !compact
                    && (has_session
                        || self.ssh.has_multi_exec_toggle()
                        || self.ssh.has_multi_transfer_toggle())
                {
                    ui.separator();
                }
                if !compact && self.ssh.has_multi_exec_toggle() && self.ssh.multi_exec_toggle(ui) {
                    self.rdp.hide();
                }
                if !compact && self.ssh.has_sftp_toggle() {
                    self.ssh.sftp_toggle(ui);
                }
                if !compact && self.ssh.has_multi_transfer_toggle() {
                    self.ssh.multi_transfer_toggle(ui);
                }
                if multi {
                    let count = format!("{} terminais recebendo", self.ssh.multi_exec_recipients());
                    let notice = self.ssh.multi_exec_limit_notice();
                    self.ssh.multi_exec_controls(ui, &count, notice.as_deref());
                } else if has_session
                    && ui
                        .button(focus_label)
                        .on_hover_text("Ctrl+Shift+F11")
                        .clicked()
                {
                    toggle_focus = true;
                }
                new_host
            })
            .inner;
        if toggle_focus {
            self.toggle_focus(ui.ctx());
        }
        if new_host {
            self.tree_action(ui.ctx(), TreeAction::AddSession(self.folder));
        }
        if self.focus_mode && self.ssh.active().is_none() && self.rdp.active().is_none() {
            self.focus_mode = false;
        }
        if compact != (self.focus_mode || self.ssh.in_multi_exec()) {
            ui.ctx().request_repaint();
            return;
        }
        ui.separator();
        if !compact && let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if self.rdp.workspace(
            ui,
            &self.config.entries,
            self.vault.as_ref(),
            self.dialog.is_some()
                || self.vault_dialog.is_some()
                || self.credential_catalog.is_some()
                || self.help.is_some()
                || self.settings.is_some()
                || self.server_monitor.is_some(),
            self.focus_mode,
        ) {
            return;
        }
        let previous_width = self.preferences.sftp_panel_width;
        let (showing_ssh, reconnect) = self.ssh.workspace(
            ui,
            self.dialog.is_some()
                || self.vault_dialog.is_some()
                || self.credential_catalog.is_some()
                || self.help.is_some()
                || self.settings.is_some()
                || self.server_monitor.is_some()
                || self.rdp.blocks_shortcuts(),
            &mut self.preferences,
            self.focus_mode,
        );
        if let Some(id) = reconnect
            && let Some(dir) = self.config_path.as_deref().and_then(Path::parent)
        {
            self.ssh
                .reconnect(ui.ctx(), id, &self.config.entries, self.vault.as_ref(), dir);
            ui.ctx().request_repaint();
        }
        if showing_ssh {
            if previous_width != self.preferences.sftp_panel_width {
                self.autosave_preferences();
            }
            return;
        }
        self.hosts(ui);
    }

    fn modal_open(&self, ctx: &egui::Context) -> bool {
        self.dialog.is_some()
            || self.help.is_some()
            || self.settings.is_some()
            || self.vault_dialog.is_some()
            || self.credential_catalog.is_some()
            || self.server_monitor.is_some()
            || ctx.memory(|memory| memory.top_modal_layer().is_some())
    }

    fn shortcuts_blocked(&self, ctx: &egui::Context) -> bool {
        self.modal_open(ctx)
            || self.ssh.blocks_shortcuts()
            || self.rdp.blocks_shortcuts()
            || ctx
                .memory(|memory| memory.focused())
                .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
    }

    fn toggle_focus(&mut self, ctx: &egui::Context) {
        if !self.ssh.in_multi_exec() && (self.ssh.active().is_some() || self.rdp.active().is_some())
        {
            self.focus_mode = !self.focus_mode;
            if let Some(id) = self.ssh.active() {
                self.ssh.select(id);
            }
            ctx.request_repaint();
        }
    }

    fn switch_tab(&mut self, previous: bool) {
        let current = self.ssh.active().or(self.rdp.active());
        let next = {
            let mut tabs = self
                .ssh
                .tab_ids()
                .map(|id| (id, false))
                .chain(self.rdp.tab_ids().map(|id| (id, true)));
            if previous {
                let mut previous = None;
                let mut last = None;
                for tab in tabs {
                    if Some(tab.0) == current {
                        previous = last;
                    }
                    last = Some(tab);
                }
                previous.or(last)
            } else {
                let first = tabs.next();
                if first.is_some_and(|(id, _)| Some(id) == current) {
                    tabs.next().or(first)
                } else {
                    tabs.find(|(id, _)| Some(*id) == current)
                        .and_then(|_| tabs.next())
                        .or(first)
                }
            }
        };
        if let Some((id, rdp)) = next
            && Some(id) != current
        {
            if rdp {
                self.ssh.hide();
                self.rdp.select(id);
            } else {
                self.rdp.hide();
                self.ssh.select(id);
            }
        }
    }
}

impl eframe::App for RegulusApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        self.rdp
            .set_native_window(crate::rdp_native_keyboard::window(_frame));
        if let Some(activation) = &mut self.activation {
            activation.update(ctx);
        }
        self.ssh.poll(ctx, self.preferences);
        self.rdp.poll(ctx);
        self.auto_lock_vault(ctx);
        if !self.modal_open(ctx)
            && !self.ssh.has_modal()
            && !self.rdp.has_modal()
            && !self.ssh.in_multi_exec()
            && (self.ssh.active().is_some() || self.rdp.active().is_some())
        {
            let (toggle, previous) =
                ctx.input_mut(|input| focus_shortcut(&mut input.events, self.focus_mode));
            if let Some(previous) = previous {
                self.switch_tab(previous);
            }
            if toggle {
                self.toggle_focus(ctx);
            }
        }
        let blocked = self.shortcuts_blocked(ctx);
        let compact = self.focus_mode || self.ssh.in_multi_exec();
        if !compact {
            Self::top_bar(ctx);
            self.status_bar(ctx);
            self.show_sessions(ctx);
        }
        let mut panel = egui::CentralPanel::default();
        if compact {
            panel = panel.frame(
                egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(4)),
            );
        }
        panel.show(ctx, |ui| self.show_workspace(ui));
        if let Some(id) = server_monitor::take_request(ctx) {
            self.monitor_server(ctx, id);
        }

        if let Some(id) = self.ssh.take_unlock_request() {
            self.ssh_after_unlock = Some(id);
            self.vault_dialog.get_or_insert_with(VaultDialog::default);
        }
        let vault_was_unlocked = self.vault.as_ref().is_some_and(Vault::is_unlocked);
        if let Some(dialog) = &mut self.vault_dialog
            && let Some(vault) = &mut self.vault
        {
            if dialog.show(ctx, vault, &mut self.error, self.portable) {
                self.vault_dialog = None;
                if let Some(id) = self.ssh_after_unlock.take()
                    && vault.is_unlocked()
                    && let Some(dir) = self.config_path.as_deref().and_then(Path::parent)
                {
                    self.ssh
                        .reconnect(ctx, id, &self.config.entries, Some(vault), dir);
                }
            }
        } else {
            self.show_dialog(ctx);
        }
        if self.dialog.is_none() && self.vault_dialog.is_none() {
            if self.credential_catalog.is_some() {
                self.show_credential_catalog(ctx);
            } else {
                self.show_help(ctx);
                self.show_settings(ctx);
            }
        }
        if self.vault.as_ref().is_some_and(Vault::is_unlocked)
            && (!vault_was_unlocked
                || (self.preferences.vault_timeout_minutes != 0 && self.vault_deadline.is_none()))
        {
            self.auto_lock_vault(ctx);
            if !vault_was_unlocked {
                ctx.request_repaint();
            }
        }
        if self.vault_dialog.is_none()
            && self.dialog.is_none()
            && self.credential_catalog.is_none()
            && self.help.is_none()
            && self.settings.is_none()
            && self.server_monitor.is_none()
            && !self.rdp.prompt(ctx, &mut self.error)
        {
            self.ssh.prompt(ctx);
        }
        if self
            .server_monitor
            .as_mut()
            .is_some_and(|monitor| monitor.show(ctx))
        {
            self.server_monitor = None;
        }
        let blocked = blocked || self.shortcuts_blocked(ctx);
        match ctx.input_mut(|input| take_shortcut(&mut input.events, blocked || compact)) {
            Some(Shortcut::FindSession) => {
                self.ssh.hide();
                self.rdp.hide();
                ctx.memory_mut(|memory| memory.request_focus(search_id()))
            }
            Some(Shortcut::NewSession) if self.config_path.is_some() => {
                self.tree_action(ctx, TreeAction::AddSession(None));
                ctx.request_repaint();
            }
            Some(Shortcut::NextTab) => {
                self.switch_tab(false);
                ctx.request_repaint();
            }
            _ => {}
        }
    }
}

fn vault_repaint_timer(ctx: egui::Context) -> mpsc::Sender<Instant> {
    let (send, recv) = mpsc::channel::<Instant>();
    thread::spawn(move || {
        while let Ok(mut deadline) = recv.recv() {
            loop {
                match recv.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(next) => deadline = next,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        ctx.request_repaint();
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    });
    send
}

fn session_children(config: &mut Config, parent: Option<Uuid>) -> Result<&mut Vec<Entry>, String> {
    sessions::children_mut(&mut config.entries, parent)
        .ok_or_else(|| "A pasta não está mais disponível.".into())
}

fn collect_folder_inheritors(entries: &[Entry], prefix: &str, hosts: &mut Vec<String>) {
    for entry in entries {
        match entry {
            Entry::Folder(folder) if folder.default_credential_id.is_none() => {
                collect_folder_inheritors(
                    &folder.entries,
                    &format!("{prefix}{} / ", folder.name),
                    hosts,
                );
            }
            Entry::Session(session) if session.inherit_credential => {
                hosts.push(format!("{prefix}{}", session.name));
            }
            _ => {}
        }
    }
}

fn saved_sessions(entries: &[Entry]) -> Vec<&Session> {
    let mut pending = vec![entries.iter()];
    let mut sessions = Vec::new();
    while let Some(entries) = pending.last_mut() {
        match entries.next() {
            Some(Entry::Session(session)) => sessions.push(session),
            Some(Entry::Folder(folder)) => pending.push(folder.entries.iter()),
            None => {
                pending.pop();
            }
        }
    }
    sessions
}

fn jump_dependents<'a>(entries: &'a [Entry], removed: &Entry) -> Vec<&'a str> {
    let sessions = saved_sessions(entries);
    let mut reverse = HashMap::<Uuid, Vec<Uuid>>::new();
    for session in &sessions {
        if let SessionTarget::Ssh(settings) = &session.target {
            for &jump in &settings.jump_hosts {
                reverse.entry(jump).or_default().push(session.id);
            }
        }
    }
    let mut pending: Vec<_> = saved_sessions(std::slice::from_ref(removed))
        .into_iter()
        .map(|session| session.id)
        .collect();
    let removed: HashSet<_> = pending.iter().copied().collect();
    let mut affected = removed.clone();
    while let Some(id) = pending.pop() {
        for dependent in reverse.remove(&id).into_iter().flatten() {
            if affected.insert(dependent) {
                pending.push(dependent);
            }
        }
    }
    sessions
        .into_iter()
        .filter_map(|session| {
            (affected.contains(&session.id) && !removed.contains(&session.id))
                .then_some(session.name.as_str())
        })
        .collect()
}

fn count_label(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn pick_mobaxterm_file(ctx: egui::Context) -> std::io::Result<mpsc::Receiver<Option<PathBuf>>> {
    let (send, recv) = mpsc::channel();
    thread::Builder::new()
        .name("mobaxterm-file-picker".into())
        .spawn(move || {
            let file = rfd::FileDialog::new()
                .set_title("Selecionar arquivo do MobaXterm")
                .add_filter("Sessões do MobaXterm", &["mxtsessions"])
                .add_filter("Todos os arquivos", &["*"])
                .pick_file();
            let _ = send.send(file);
            ctx.request_repaint();
        })?;
    Ok(recv)
}

fn show_import_report(ui: &mut egui::Ui, report: &mobaxterm::Import, folder: Option<&str>) {
    if let Some(folder) = folder {
        ui.label(format!("Sessões salvas na pasta «{folder}»."));
        ui.weak("Configure a autenticação dos hosts antes de conectar.");
    } else if report.sessions == 0 {
        ui.label("Nenhuma sessão SSH ou RDP pôde ser importada.");
    }
    ui.strong(format!(
        "{} · {}",
        if folder.is_some() {
            count_label(report.sessions, "sessão importada", "sessões importadas")
        } else {
            count_label(report.sessions, "sessão encontrada", "sessões encontradas")
        },
        count_label(report.ignored.len(), "item ignorado", "itens ignorados"),
    ));
    egui::ScrollArea::vertical()
        .id_salt("mobaxterm-preview")
        .max_height((ui.ctx().content_rect().height() - 220.0).max(56.0))
        .show(ui, |ui| {
            if folder.is_none() {
                show_import_entries(ui, &report.entries);
            }
            for entry in &report.ignored {
                ui.weak(format!("Linha {}: {}.", entry.line, entry.reason));
            }
        });
}

fn show_import_entries(ui: &mut egui::Ui, entries: &[Entry]) {
    for entry in entries {
        match entry {
            Entry::Folder(folder) => {
                egui::CollapsingHeader::new(&folder.name)
                    .id_salt(folder.id)
                    .default_open(true)
                    .show(ui, |ui| show_import_entries(ui, &folder.entries));
            }
            Entry::Session(session) => {
                let (protocol, _) = sessions::protocol(session);
                let Some(connection) = session.target.connection() else {
                    ui.label(format!("{protocol} · {}", session.name));
                    continue;
                };
                let host = &connection.host;
                let destination = if host.contains(':') && !host.starts_with('[') {
                    format!("[{host}]:{}", connection.port)
                } else {
                    format!("{host}:{}", connection.port)
                };
                ui.label(format!("{protocol} · {} ({destination})", session.name));
            }
        }
    }
}

fn vault_menu_item(ui: &mut egui::Ui, icon: &str, label: &str) -> egui::Response {
    ui.add(egui::Button::new(format!("{icon}  {label}")).wrap_mode(egui::TextWrapMode::Extend))
}

fn update_entry(siblings: &mut Vec<Entry>, existing: Option<Uuid>, entry: Entry) {
    if let Some(id) = existing {
        if let Some(previous) = siblings.iter_mut().find(|entry| entry.id() == id) {
            *previous = entry;
        }
    } else {
        siblings.push(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regulus_core::{ConnectionSettings, RdpSettings, SshAuth, SshSettings};

    #[test]
    fn folder_dialog_fits_the_minimum_window_with_validation() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp {
            dialog: Some(Dialog::Folder {
                parent: None,
                existing: None,
                name: String::new(),
                default_credential_id: None,
            }),
            dialog_error: Some("Informe o nome da pasta.".into()),
            ..Default::default()
        };
        for size in [egui::vec2(480.0, 320.0), egui::vec2(960.0, 600.0)] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut rect = None;
            for _ in 0..3 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        app.show_dialog(ctx);
                        rect = ctx
                            .read_response(egui::Id::new("session_action"))
                            .map(|response| response.rect);
                    },
                );
            }
            let rect = rect.expect("folder dialog should be visible");
            assert!(screen.contains_rect(rect), "{rect:?}");
            assert!(rect.width() <= 412.0 && rect.height() < 280.0, "{rect:?}");
        }
    }

    #[test]
    fn delete_confirmation_stays_compact() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp {
            dialog: Some(Dialog::Delete {
                id: Uuid::new_v4(),
                name: "Servidor de teste".into(),
            }),
            ..Default::default()
        };
        for screen_size in [egui::vec2(960.0, 600.0), egui::vec2(480.0, 320.0)] {
            let mut rect = None;
            for _ in 0..2 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen_size)),
                        ..Default::default()
                    },
                    |ctx| {
                        app.show_dialog(ctx);
                        rect = ctx
                            .read_response(egui::Id::new("session_action"))
                            .map(|r| r.rect);
                    },
                );
            }
            let rect = rect.expect("delete confirmation should be visible");
            assert!(rect.height() < 160.0, "delete confirmation: {rect:?}");
        }
    }

    fn jump_session(name: &str, jump_hosts: Vec<Uuid>) -> Session {
        Session {
            id: Uuid::new_v4(),
            name: name.into(),
            credential_id: None,
            named_credential_id: None,
            inherit_credential: false,
            prompt_for_password: false,
            target: SessionTarget::Ssh(SshSettings {
                connection: ConnectionSettings {
                    host: "example.test".into(),
                    port: 22,
                    username: None,
                },
                auth: SshAuth::Agent,
                keepalive_seconds: 30,
                startup_command: None,
                jump_hosts,
                tunnels: Vec::new(),
            }),
        }
    }

    #[test]
    fn locked_vault_allows_keeping_an_existing_named_credential_when_editing() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = jump_session("Web", Vec::new());
        session.named_credential_id = Some(Uuid::new_v4());
        let config = Config {
            entries: vec![Entry::Session(session.clone())],
        };
        let mut app = RegulusApp {
            config,
            config_path: Some(dir.path().join("sessions.toml")),
            vault: Some(Vault::new(dir.path().join("vault.bin"))),
            ..RegulusApp::default()
        };
        session.name = "Novo nome".into();
        let mut dialog = Dialog::Session(Box::new(SessionEditor::new(None, Some(&session))));
        assert!(app.submit_dialog(&mut dialog).unwrap());
        let saved = saved_sessions(&app.config.entries)[0];
        assert_eq!(saved.name, "Novo nome");
        assert_eq!(saved.named_credential_id, session.named_credential_id);

        session.named_credential_id = Some(Uuid::new_v4());
        let mut dialog = Dialog::Session(Box::new(SessionEditor::new(None, Some(&session))));
        assert!(app.submit_dialog(&mut dialog).is_err());
    }

    #[test]
    fn clearing_folder_default_preserves_inherited_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let mut host = jump_session("Web 01", Vec::new());
        host.inherit_credential = true;
        let parent = Uuid::new_v4();
        let folder = Uuid::new_v4();
        let child = Uuid::new_v4();
        let credential = Uuid::new_v4();
        let mut app = RegulusApp {
            config: Config {
                entries: vec![Entry::Folder(Folder {
                    id: parent,
                    name: "Produção".into(),
                    default_credential_id: None,
                    entries: vec![Entry::Folder(Folder {
                        id: folder,
                        name: "Web".into(),
                        default_credential_id: Some(credential),
                        entries: vec![Entry::Folder(Folder {
                            id: child,
                            name: "Front".into(),
                            default_credential_id: None,
                            entries: vec![Entry::Session(host.clone())],
                        })],
                    })],
                })],
            },
            config_path: Some(dir.path().join("sessions.toml")),
            ..Default::default()
        };
        let mut clear = Dialog::Folder {
            parent: Some(parent),
            existing: Some(folder),
            name: "Web".into(),
            default_credential_id: None,
        };
        assert!(
            app.submit_dialog(&mut clear)
                .unwrap_err()
                .contains("Front / Web 01")
        );
        assert_eq!(
            crate::credentials::reference(&host, &app.config.entries)
                .unwrap()
                .unwrap()
                .0,
            credential
        );

        let mut clear_parent = Dialog::Folder {
            parent: None,
            existing: Some(parent),
            name: "Produção".into(),
            default_credential_id: Some(credential),
        };
        assert!(app.submit_dialog(&mut clear_parent).unwrap());
        assert!(app.submit_dialog(&mut clear).unwrap());
        assert_eq!(
            crate::credentials::reference(&host, &app.config.entries).unwrap(),
            Some((credential, Some("Produção".into())))
        );
    }

    #[test]
    fn deleting_used_credential_requires_opt_in_and_converts_hosts_to_password_prompt() {
        use regulus_vault::NamedCredential;
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("master").unwrap();
        vault
            .set_named_credential(
                id,
                NamedCredential {
                    name: "Produção".into(),
                    username: "alice".into(),
                    domain: Some("EXAMPLE".into()),
                    secret: regulus_vault::CredentialSecret::Password(zeroize::Zeroizing::new(
                        "shared secret".into(),
                    )),
                },
            )
            .unwrap();
        let mut ssh = jump_session("Web", Vec::new());
        ssh.named_credential_id = Some(id);
        let rdp = Session {
            id: Uuid::new_v4(),
            name: "Desktop".into(),
            credential_id: None,
            named_credential_id: Some(id),
            inherit_credential: false,
            prompt_for_password: false,
            target: SessionTarget::Rdp(regulus_core::RdpSettings {
                connection: regulus_core::ConnectionSettings {
                    host: "desktop.test".into(),
                    port: 3389,
                    username: None,
                },
                domain: Some("OVERRIDE".into()),
            }),
        };
        let mut app = RegulusApp {
            config_path: Some(dir.path().join("sessions.toml")),
            vault: Some(vault),
            ..RegulusApp::default()
        };
        let config = Config {
            entries: vec![
                Entry::Session(ssh),
                Entry::Folder(Folder {
                    default_credential_id: None,
                    id: Uuid::new_v4(),
                    name: "Ops".into(),
                    entries: vec![Entry::Session(rdp)],
                }),
            ],
        };
        app.store(config.clone()).unwrap();
        assert_eq!(
            crate::credentials::used_by(&app.config.entries, id),
            ["Web", "Ops / Desktop"]
        );
        assert!(app.delete_named_credential(id).is_err());
        assert_eq!(app.config, config);
        app.store(Config::default()).unwrap();
        assert!(crate::credentials::lookup(app.vault.as_ref(), id).is_ok());
        app.store(config).unwrap();
        app.preferences.allow_delete_used_credentials = true;
        app.delete_named_credential(id).unwrap();
        assert!(crate::credentials::lookup(app.vault.as_ref(), id).is_err());
        let sessions = saved_sessions(&app.config.entries);
        assert_eq!(sessions.len(), 2);
        for session in sessions {
            assert!(session.named_credential_id.is_none());
            assert!(session.prompt_for_password);
            assert_eq!(
                session.target.connection().unwrap().username.as_deref(),
                Some("alice")
            );
            if let SessionTarget::Rdp(settings) = &session.target {
                assert_eq!(settings.domain.as_deref(), Some("OVERRIDE"));
            }
        }
        assert!(
            !std::fs::read_to_string(app.config_path.unwrap())
                .unwrap()
                .contains("shared secret")
        );
    }

    #[test]
    fn cannot_edit_a_jump_into_rdp_when_other_hosts_depend_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut jump = jump_session("Salto", vec![]);
        let dependent = jump_session("Aplicação", vec![jump.id]);
        let mut app = RegulusApp {
            config: Config {
                entries: vec![Entry::Session(jump.clone()), Entry::Session(dependent)],
            },
            config_path: Some(dir.path().join("config.toml")),
            ..Default::default()
        };
        let original = app.config.clone();
        jump.target = SessionTarget::Rdp(RdpSettings {
            connection: jump.target.connection().unwrap().clone(),
            domain: None,
        });
        let editor = SessionEditor::new(None, Some(&jump));
        let error = app
            .submit_dialog(&mut Dialog::Session(Box::new(editor)))
            .unwrap_err();
        assert!(
            error.contains("Aplicação") && error.contains("host SSH salvo"),
            "{error}"
        );
        assert_eq!(app.config, original);
        assert!(!app.config_path.as_ref().unwrap().exists());
    }

    #[test]
    fn existing_jump_errors_do_not_block_unrelated_edits_or_repairs() {
        let dir = tempfile::tempdir().unwrap();
        let missing = Uuid::new_v4();
        let mut first = jump_session("Primeiro", vec![missing]);
        let second = jump_session("Segundo", vec![Uuid::new_v4()]);
        let mut unrelated = jump_session("Outro", vec![]);
        let mut app = RegulusApp {
            config: Config {
                entries: vec![
                    Entry::Session(first.clone()),
                    Entry::Session(second.clone()),
                    Entry::Session(unrelated.clone()),
                ],
            },
            config_path: Some(dir.path().join("config.toml")),
            ..Default::default()
        };
        unrelated.name = "Outro renomeado".into();
        app.submit_dialog(&mut Dialog::Session(Box::new(SessionEditor::new(
            None,
            Some(&unrelated),
        ))))
        .unwrap();
        let SessionTarget::Ssh(settings) = &mut first.target else {
            unreachable!()
        };
        settings.jump_hosts.clear();
        app.submit_dialog(&mut Dialog::Session(Box::new(SessionEditor::new(
            None,
            Some(&first),
        ))))
        .unwrap();
        assert_eq!(
            Config::load(app.config_path.as_ref().unwrap())
                .unwrap()
                .entries,
            [
                Entry::Session(first),
                Entry::Session(second),
                Entry::Session(unrelated),
            ]
        );
    }

    #[test]
    fn renaming_a_jump_does_not_change_the_identity_of_an_existing_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = jump_session("Primeiro", vec![]);
        let second = jump_session("Segundo", vec![first.id]);
        let SessionTarget::Ssh(settings) = &mut first.target else {
            unreachable!()
        };
        settings.jump_hosts.push(second.id);
        let mut app = RegulusApp {
            config: Config {
                entries: vec![Entry::Session(first.clone()), Entry::Session(second)],
            },
            config_path: Some(dir.path().join("config.toml")),
            ..Default::default()
        };
        first.name = "Primeiro renomeado".into();
        app.submit_dialog(&mut Dialog::Session(Box::new(SessionEditor::new(
            None,
            Some(&first),
        ))))
        .unwrap();
        assert_eq!(app.config.entries[0], Entry::Session(first));
    }

    #[test]
    fn deleting_a_jump_or_its_folder_lists_external_dependents() {
        let dir = tempfile::tempdir().unwrap();
        let jump = jump_session("Salto", vec![]);
        let inside = jump_session("Interno", vec![jump.id]);
        let outside = jump_session("Aplicação", vec![inside.id]);
        let indirect = jump_session("Relatórios", vec![outside.id]);
        let folder = Folder {
            default_credential_id: None,
            id: Uuid::new_v4(),
            name: "Infraestrutura".into(),
            entries: vec![Entry::Session(jump.clone()), Entry::Session(inside)],
        };
        let mut app = RegulusApp {
            config: Config {
                entries: vec![
                    Entry::Folder(folder.clone()),
                    Entry::Session(outside),
                    Entry::Session(indirect),
                ],
            },
            config_path: Some(dir.path().join("config.toml")),
            ..Default::default()
        };
        let original = app.config.clone();
        for (id, name) in [(jump.id, jump.name), (folder.id, folder.name.clone())] {
            let error = app
                .submit_dialog(&mut Dialog::Delete { id, name })
                .unwrap_err();
            assert!(
                error.contains("Aplicação") && error.contains("Relatórios"),
                "{error}"
            );
            assert_eq!(error.contains("Interno"), id == jump.id);
            assert_eq!(app.config, original);
        }
        assert!(!app.config_path.as_ref().unwrap().exists());
        app.config.entries.truncate(1);
        app.submit_dialog(&mut Dialog::Delete {
            id: folder.id,
            name: folder.name,
        })
        .unwrap();
        assert!(app.config.entries.is_empty());
    }

    fn zoom_workspace() -> (egui::Context, RegulusApp, tempfile::TempDir) {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let directory = tempfile::tempdir().unwrap();
        let mut app = RegulusApp {
            config_path: Some(directory.path().join("sessions.toml")),
            config: Config::from_toml(
                r#"
                [[entries]]
                kind = "session"
                id = "b0000000-0000-4000-8000-000000000001"
                name = "SSH de teste"
                [entries.target]
                protocol = "ssh"
                host = "ssh.example.test"
                port = 22
                [entries.target.auth]
                auth_method = "password"
                [[entries]]
                kind = "session"
                id = "b0000000-0000-4000-8000-000000000002"
                name = "RDP de teste"
                [entries.target]
                protocol = "rdp"
                host = "rdp.example.test"
                port = 3389
            "#,
            )
            .unwrap(),
            ..Default::default()
        };
        app.connect(&ctx, app.config.entries[1].id());
        app.connect(&ctx, app.config.entries[0].id());
        (ctx, app, directory)
    }

    fn workspace_frame(
        ctx: &egui::Context,
        app: &mut RegulusApp,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 650.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.show_workspace(ui));
                app.show_help(ctx);
                app.show_settings(ctx);
                app.rdp.prompt(ctx, &mut app.error);
            },
        )
    }

    #[test]
    fn settings_keep_header_and_actions_visible_while_the_body_scrolls_at_minimum_size() {
        for theme in [egui::ThemePreference::Light, egui::ThemePreference::Dark] {
            let ctx = egui::Context::default();
            design::install(&ctx);
            ctx.set_theme(theme);
            ctx.style_mut(|style| style.animation_time = 0.0);
            let mut app = RegulusApp {
                settings: Some((theme, Preferences::default())),
                ..Default::default()
            };
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 320.0));
            let mut draw = |events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ctx| app.show_settings(ctx),
                )
            };
            let visible = |output: &egui::FullOutput, label| {
                hosts_test_text(output, label)
                    .filter(|rect| screen.contains_rect(*rect))
                    .unwrap_or_else(|| panic!("{label} should be fully visible"))
            };
            draw(vec![]);
            draw(vec![]);
            let output = draw(vec![]);
            let fixed = ["Configurações", icons::X, "Cancelar", "Salvar"];
            let fixed_rects = fixed.map(|label| visible(&output, label));
            ctx.data_mut(|data| {
                data.insert_temp(egui::Id::new("preferences-section"), SettingsSection::Ssh)
            });
            let output = draw(vec![]);
            assert_eq!(fixed.map(|label| visible(&output, label)), fixed_rects);
            visible(&output, "Compressão SSH");
            visible(&output, "Monitorar servidor Linux");
            assert!(hosts_test_text(&output, "Bloqueio automático do cofre").is_none());
            ctx.data_mut(|data| {
                data.insert_temp(
                    egui::Id::new("preferences-section"),
                    SettingsSection::Terminal,
                )
            });
            let output = draw(vec![]);
            let font = visible(&output, "Fonte");
            assert!(hosts_test_text(&output, "Copiar texto ao selecionar").is_none());
            let terminal = SettingsSection::Terminal.icon_label();
            let section = visible(&output, &terminal);

            draw(vec![
                egui::Event::PointerMoved(font.center()),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -750.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
            let output = (0..20).map(|_| draw(vec![])).last().unwrap();
            visible(&output, "Copiar texto ao selecionar");
            assert_eq!(fixed.map(|label| visible(&output, label)), fixed_rects);
            assert_eq!(visible(&output, &terminal), section);
            assert!(hosts_test_text(&output, "Fonte").is_none());

            let pos = fixed_rects[2].center();
            for pressed in [true, false] {
                draw(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            assert!(app.settings.is_none());
        }
    }

    #[test]
    fn tabbing_to_the_last_terminal_preference_scrolls_it_into_view() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        ctx.data_mut(|data| {
            data.insert_temp(
                egui::Id::new("preferences-section"),
                SettingsSection::Terminal,
            )
        });
        let mut app = RegulusApp {
            settings: Some((egui::ThemePreference::Dark, Preferences::default())),
            ..Default::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 320.0));
        let mut draw = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.show_settings(ctx),
            )
        };
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let label = "Copiar texto ao selecionar";
        draw(vec![]);
        let output = draw(vec![]);
        assert!(hosts_test_text(&output, label).is_none());
        let fixed = ["Configurações", "Cancelar", "Salvar"];
        let fixed_rects = fixed.map(|label| hosts_test_text(&output, label).unwrap());

        let reached_checkbox = (0..20).any(|_| {
            let output = draw(vec![key(egui::Key::Tab, true)]);
            draw(vec![key(egui::Key::Tab, false)]);
            output.platform_output.events.iter().any(|event| {
                matches!(event, egui::output::OutputEvent::FocusGained(info) if info.typ == egui::WidgetType::Checkbox)
            })
        });
        assert!(reached_checkbox, "Tab must reach the terminal checkbox");
        let output = (0..30).map(|_| draw(vec![])).last().unwrap();
        draw(vec![key(egui::Key::Space, true)]);
        assert!(
            !app.settings.unwrap().1.copy_selection,
            "Space must reach the checkbox"
        );
        assert!(
            hosts_test_text(&output, label).is_some(),
            "focused checkbox was below the fold"
        );
        assert_eq!(
            fixed.map(|label| hosts_test_text(&output, label).unwrap()),
            fixed_rects
        );
    }

    #[test]
    fn global_ssh_options_are_applied_only_after_saving_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.toml");
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp::load(dir.path(), false, &ctx);
        ctx.data_mut(|data| {
            data.insert_temp(egui::Id::new("preferences-section"), SettingsSection::Ssh)
        });
        let click = |app: &mut RegulusApp, label, checkbox: bool| {
            let output = workspace_frame(&ctx, app, vec![]);
            let label_rect = hosts_test_text(&output, label).unwrap();
            let pos = if checkbox {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect)
                            if (12.0..=16.0).contains(&rect.rect.width())
                                && (12.0..=16.0).contains(&rect.rect.height())
                                && label_rect.y_range().contains(rect.rect.center().y)
                                && rect.rect.left() > label_rect.right() =>
                        {
                            Some(rect.rect.center())
                        }
                        _ => None,
                    })
                    .expect("visible checkbox")
            } else {
                label_rect.center()
            };
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            workspace_frame(
                &ctx,
                app,
                vec![egui::Event::PointerMoved(pos), button(true)],
            );
            workspace_frame(&ctx, app, vec![button(false)]);
        };
        app.settings = Some((app.theme, app.preferences));
        workspace_frame(&ctx, &mut app, vec![]);
        click(&mut app, "Salvar", false);
        assert!(app.settings.is_some());
        click(&mut app, "Compressão SSH", true);
        assert!(app.settings.unwrap().1.ssh_compression);
        click(&mut app, "Compressão SSH", true);
        click(&mut app, "Salvar", false);
        assert!(app.settings.is_some());
        assert!(!path.exists());
        click(&mut app, "Compressão SSH", true);
        assert!(app.settings.unwrap().1.ssh_compression);
        click(&mut app, "Cancelar", false);
        assert!(app.settings.is_none());
        assert!(!app.preferences.ssh_compression);
        assert!(!path.exists());

        app.settings = Some((app.theme, app.preferences));
        workspace_frame(&ctx, &mut app, vec![]);
        click(&mut app, "Monitorar servidor Linux", true);
        assert!(app.settings.unwrap().1.ssh_remote_monitor);
        click(&mut app, "Salvar", false);
        assert!(app.settings.is_none());
        let restarted = RegulusApp::load(dir.path(), false, &ctx);
        assert!(restarted.preferences.ssh_remote_monitor);
        assert!(!restarted.preferences.ssh_compression);
    }

    fn workspace_zoom_key() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Equals,
            physical_key: Some(egui::Key::Equals),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
        }
    }

    #[test]
    fn focus_shortcuts_leave_key_releases_for_the_session() {
        let key = |key, pressed, modifiers| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        };
        let down = key(egui::Key::PageDown, true, egui::Modifiers::NONE);
        let up = key(egui::Key::PageDown, false, egui::Modifiers::CTRL);
        let shortcut = key(egui::Key::PageDown, true, egui::Modifiers::CTRL);
        let mut events = vec![down.clone(), up.clone(), shortcut];
        assert_eq!(focus_shortcut(&mut events, true), (false, Some(false)));
        assert_eq!(events, [down, up]);
    }

    #[test]
    fn focus_shortcuts_switch_sessions_without_restoring_application_chrome() {
        use eframe::App as _;

        let (ctx, mut app, _directory) = zoom_workspace();
        let mut frame = eframe::Frame::_new_kittest();
        let ctrl = egui::Modifiers::CTRL;
        for (key, modifiers, focused, rdp) in [
            (egui::Key::F11, ctrl | egui::Modifiers::SHIFT, true, false),
            (egui::Key::Tab, ctrl, true, true),
            (egui::Key::PageDown, ctrl, true, false),
            (egui::Key::PageUp, ctrl, true, true),
            (egui::Key::F11, ctrl | egui::Modifiers::SHIFT, false, true),
        ] {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 650.0),
                    )),
                    events: [true, false]
                        .into_iter()
                        .map(|pressed| egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers,
                        })
                        .collect(),
                    ..Default::default()
                },
                |ctx| app.update(ctx, &mut frame),
            );
            assert_eq!(app.focus_mode, focused, "{key:?}");
            assert_eq!(app.rdp.active().is_some(), rdp);
            let shows = |label| {
                output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text().ends_with(label))
            })
            };
            assert_eq!(shows("NAVEGAÇÃO"), !focused);
            assert_eq!(shows(EXIT_FOCUS), focused);
        }
    }

    #[test]
    fn workspace_tabs_and_controls_use_separate_compact_rows() {
        let (ctx, mut app, _directory) = zoom_workspace();
        let output = workspace_frame(&ctx, &mut app, vec![]);
        let center = |label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().ends_with(label) => {
                        Some(text.pos.y + text.galley.size().y / 2.0)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        for label in ["SSH de teste", "RDP de teste"] {
            assert!((center(label) - 24.0).abs() <= 3.0, "{label}");
        }
        let toolbar = center("MultiExec");
        assert!(toolbar - center("SSH de teste") >= 28.0);
        for label in [icons::HOUSE_SIMPLE, icons::PLUS, ENTER_FOCUS] {
            assert!((center(label) - toolbar).abs() <= 3.0, "{label}");
        }
    }

    #[test]
    fn overflow_tab_actions_do_not_activate_the_hidden_tab() {
        let (ctx, mut app, _directory) = zoom_workspace();
        let active = app.ssh.active().unwrap();
        let ssh = app.config.entries[0].id();
        for _ in 0..5 {
            app.connect(&ctx, ssh);
        }
        app.ssh.select(active);
        let draw = |app: &mut RegulusApp, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(480.0, 320.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.workspace_tabs(ui, false, ENTER_FOCUS);
                    });
                },
            )
        };
        let text_positions = |frame: &egui::FullOutput, needle: &str| {
            frame
                .shapes
                .iter()
                .filter_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else {
                        return None;
                    };
                    text.galley
                        .text()
                        .ends_with(needle)
                        .then_some(text.pos + text.galley.size() / 2.0)
                })
                .collect::<Vec<_>>()
        };
        let click = |pos, button| {
            let event = |pressed| egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            vec![egui::Event::PointerMoved(pos), event(true), event(false)]
        };
        let trigger = text_positions(&draw(&mut app, vec![]), " abas")[0];
        draw(&mut app, click(trigger, egui::PointerButton::Primary));
        let frame = draw(&mut app, vec![]);
        let hidden_ssh = text_positions(&frame, "SSH de teste")
            .into_iter()
            .find(|pos| pos.y > trigger.y + design::TAB_HEIGHT)
            .unwrap();
        draw(&mut app, click(hidden_ssh, egui::PointerButton::Secondary));
        let frame = draw(&mut app, vec![]);
        assert!(!text_positions(&frame, "Salvar saída como .txt…").is_empty());
        let rename = text_positions(&frame, "Renomear aba")[0];
        draw(&mut app, click(rename, egui::PointerButton::Primary));
        assert!(app.ssh.has_modal());
        assert_eq!(app.ssh.active(), Some(active));

        draw(&mut app, vec![]);
        draw(&mut app, click(trigger, egui::PointerButton::Primary));
        let frame = draw(&mut app, vec![]);
        let hidden_rdp = text_positions(&frame, "RDP de teste")[0];
        let close = text_positions(&frame, icons::X)
            .into_iter()
            .find(|pos| (pos.y - hidden_rdp.y).abs() < 3.0)
            .unwrap();
        draw(&mut app, click(close, egui::PointerButton::Primary));
        assert_eq!(app.rdp.tab_ids().count(), 0);
        assert_eq!(app.ssh.active(), Some(active));
    }

    #[test]
    fn shortcuts_do_not_zoom_the_app_with_a_modal_over_the_selected_ssh_tab() {
        for settings in [false, true] {
            let (ctx, mut app, _directory) = zoom_workspace();
            if settings {
                app.settings = Some((app.theme, app.preferences));
            } else {
                app.help = Some(Help::Shortcuts);
            }
            workspace_frame(&ctx, &mut app, vec![]);
            for _ in 0..3 {
                workspace_frame(&ctx, &mut app, vec![workspace_zoom_key()]);
            }
            workspace_frame(&ctx, &mut app, vec![]);
            assert_eq!(ctx.zoom_factor(), 1.0);
        }
    }

    #[test]
    fn app_zoom_does_not_reach_ssh_when_renaming_an_inactive_rdp_tab() {
        let (ctx, mut app, _directory) = zoom_workspace();
        let ssh = app.ssh.active().unwrap();
        let locate_text = |output: &egui::FullOutput, label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().ends_with(label) => {
                        Some(text.pos + text.galley.size() / 2.0)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let click = |pos, button| {
            [true, false].map(|pressed| egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            })
        };
        let output = workspace_frame(&ctx, &mut app, vec![]);
        let rdp = locate_text(&output, "RDP de teste");
        workspace_frame(&ctx, &mut app, vec![egui::Event::PointerMoved(rdp)]);
        workspace_frame(
            &ctx,
            &mut app,
            click(rdp, egui::PointerButton::Secondary).to_vec(),
        );
        let output = workspace_frame(&ctx, &mut app, vec![]);
        let rename = locate_text(&output, "Renomear aba");
        workspace_frame(&ctx, &mut app, vec![egui::Event::PointerMoved(rename)]);
        workspace_frame(
            &ctx,
            &mut app,
            click(rename, egui::PointerButton::Primary)
                .into_iter()
                .chain([workspace_zoom_key()])
                .collect(),
        );
        assert_eq!(app.ssh.active(), Some(ssh));
        assert!(app.rdp.active().is_none() && app.rdp.blocks_shortcuts());
        workspace_frame(&ctx, &mut app, vec![]);
        assert_eq!(ctx.zoom_factor(), 1.0);
    }

    #[test]
    fn host_editor_fits_its_contents_and_keeps_actions_visible_on_short_windows() {
        for (protocol, width, height) in [
            ("SSH", 960.0, 900.0),
            ("RDP", 960.0, 900.0),
            ("SSH", 960.0, 600.0),
            ("RDP", 480.0, 320.0),
            ("SSH", 480.0, 320.0),
        ] {
            let ctx = egui::Context::default();
            design::install(&ctx);
            let session = (protocol == "RDP").then(|| Session {
                id: Uuid::new_v4(),
                name: "Desktop".into(),
                credential_id: None,
                named_credential_id: None,
                inherit_credential: false,
                prompt_for_password: false,
                target: SessionTarget::Rdp(RdpSettings {
                    connection: ConnectionSettings {
                        host: "desktop.test".into(),
                        port: 3389,
                        username: None,
                    },
                    domain: None,
                }),
            });
            let mut app = RegulusApp {
                dialog: Some(Dialog::Session(Box::new(SessionEditor::new(
                    None,
                    session.as_ref(),
                )))),
                ..Default::default()
            };
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            for frame in 0..2 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show_dialog(ctx),
                );
                if frame == 0 {
                    continue;
                }
                let modal = ctx
                    .memory(|memory| memory.area_rect(egui::Id::new("session_action")))
                    .unwrap();
                let visible = |label: &str| {
                    output
                        .shapes
                        .iter()
                        .find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.text().contains(label) => {
                                let rect = text.galley.rect.translate(text.pos.to_vec2());
                                (shape.clip_rect.contains_rect(rect) && screen.contains_rect(rect))
                                    .then_some(rect)
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("{protocol}: missing {label} at {height}"))
                };
                for label in ["Salvar host", "Cancelar", icons::X, "Pasta: Raiz", "Nome"] {
                    visible(label);
                }
                if height >= 600.0 && protocol == "SSH" {
                    assert!(visible("Nome").top() < visible("Host").top());
                    assert!(visible("Host").top() < visible("Método").top());
                    assert!(visible("Método").top() < visible("Executar comando").top());
                    visible("Keepalive (s)");
                    visible("Jump hosts");
                    visible("Túneis");
                } else if height >= 600.0 {
                    visible("Domínio");
                    visible("Método");
                }
                if height == 900.0 {
                    assert!(modal.height() < height - 100.0, "{protocol}: {modal:?}");
                    assert!(
                        modal.bottom() - visible("Salvar host").bottom() < 36.0,
                        "{protocol}"
                    );
                }
            }
        }
    }

    #[test]
    fn opening_a_host_form_starts_at_the_top_after_saving_a_scrolled_form() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut app = RegulusApp {
            config_path: Some(dir.path().join("sessions.toml")),
            ..Default::default()
        };
        let standard = egui::vec2(960.0, 600.0);
        let compact = egui::vec2(480.0, 320.0);
        let draw = |app: &mut RegulusApp, size| draw_hosts_test_frame(&ctx, app, size, vec![]);
        let click = |app: &mut RegulusApp, size, pos| click_hosts_test_target(&ctx, app, size, pos);
        app.tree_action(&ctx, TreeAction::AddSession(None));
        draw(&mut app, standard);
        for (label, value) in [("Nome", "QA"), ("Host", "qa.example.test")] {
            let output = draw(&mut app, standard);
            let field = hosts_test_text(&output, label).unwrap().center() + egui::vec2(8.0, 26.0);
            click(&mut app, standard, field);
            draw_hosts_test_frame(
                &ctx,
                &mut app,
                standard,
                vec![egui::Event::Text(value.into())],
            );
        }
        draw(&mut app, compact);
        let output = draw(&mut app, compact);
        let name = hosts_test_text(&output, "Nome").unwrap().center();
        draw_hosts_test_frame(
            &ctx,
            &mut app,
            compact,
            vec![
                egui::Event::PointerMoved(name),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -800.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let output = (0..20).map(|_| draw(&mut app, compact)).last().unwrap();
        assert!(hosts_test_text(&output, "Executar comando").is_some());
        assert!(hosts_test_text(&output, "Host").is_none());
        click(
            &mut app,
            compact,
            hosts_test_text(&output, "Salvar host").unwrap().center(),
        );
        assert!(app.dialog.is_none(), "{:?}", app.dialog_error);
        assert_eq!(app.config.entries.len(), 1);

        app.tree_action(&ctx, TreeAction::AddSession(None));
        draw(&mut app, compact);
        let output = draw(&mut app, compact);
        for label in ["Nome", "Host", "Porta"] {
            assert!(hosts_test_text(&output, label).is_some(), "hidden: {label}");
        }
    }

    #[test]
    fn mobaxterm_file_step_fits_its_contents_and_preview_can_grow() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let (send, picker) = mpsc::channel();
        let mut app = RegulusApp {
            dialog: Some(Dialog::Import(ImportStep::File(String::new()))),
            import_picker: Some(picker),
            ..Default::default()
        };
        let draw = |app: &mut RegulusApp| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ctx| app.show_dialog(ctx),
            );
            let height = ctx
                .memory(|memory| memory.area_rect(egui::Id::new("session_action")))
                .unwrap()
                .height();
            (height, output)
        };
        draw(&mut app);
        let (height, output) = draw(&mut app);
        assert!(height < 240.0, "empty import dialog height: {height}");
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Procurar…"
        )));

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../regulus-core/src/mobaxterm_fixture.mxtsessions");
        send.send(Some(fixture.clone())).unwrap();
        draw(&mut app);
        let mut dialog = app.dialog.take().unwrap();
        assert!(matches!(&dialog, Dialog::Import(ImportStep::File(path))
            if Path::new(path) == fixture));
        assert!(!app.submit_dialog(&mut dialog).unwrap());
        app.dialog = Some(dialog);
        draw(&mut app);
        assert!(draw(&mut app).0 > height);
    }

    #[test]
    fn mobaxterm_import_previews_before_saving_and_does_not_replace_existing_entries() {
        let directory = tempfile::tempdir().unwrap();
        let config_path = directory.path().join("sessions.toml");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../regulus-core/src/mobaxterm_fixture.mxtsessions");
        let existing = Entry::Folder(Folder {
            default_credential_id: None,
            id: Uuid::new_v4(),
            name: "Importado do MobaXterm".into(),
            entries: Vec::new(),
        });
        let mut app = RegulusApp {
            config: Config {
                entries: vec![existing.clone()],
            },
            config_path: Some(config_path.clone()),
            vault: Some(Vault::new(directory.path().join("vault.bin"))),
            ..Default::default()
        };
        let mut dialog = Dialog::Import(ImportStep::File(fixture.to_string_lossy().into_owned()));
        assert!(!app.submit_dialog(&mut dialog).unwrap());
        let Dialog::Import(ImportStep::Preview(report)) = &dialog else {
            panic!("expected preview")
        };
        assert_eq!((report.sessions, report.ignored.len()), (3, 5));
        assert!(!config_path.exists());
        assert_eq!(app.config.entries, std::slice::from_ref(&existing));

        assert!(!app.submit_dialog(&mut dialog).unwrap());
        let Dialog::Import(ImportStep::Done(name, report)) = &dialog else {
            panic!("expected receipt")
        };
        assert_eq!(name, "Importado do MobaXterm (2)");
        assert_eq!(report.ignored.len(), 5);
        assert_eq!(Config::load(&config_path).unwrap(), app.config);
        let [original, Entry::Folder(folder)] = app.config.entries.as_slice() else {
            panic!("expected new folder")
        };
        assert_eq!(original, &existing);
        assert_eq!(folder.name, *name);
        assert_eq!(folder.entries, report.entries);
        assert_eq!(app.folder, Some(folder.id));
        assert!(app.submit_dialog(&mut dialog).unwrap());
    }

    #[test]
    fn minimum_window_toolbar_only_displays_the_title() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(480.0, 320.0),
                )),
                ..Default::default()
            },
            |ctx| {
                RegulusApp::top_bar(ctx);
                assert!(
                    ctx.available_rect().top() <= 55.0,
                    "toolbar wrapped at minimum width: {:?}",
                    ctx.available_rect()
                );
            },
        );
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let egui::Shape::Text(text) = &shape.shape {
                    Some(text.galley.text())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(labels, [format!("{}  Regulus", icons::ASTERISK)]);
    }

    #[test]
    fn minimum_window_can_scroll_to_logs_settings_and_help() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp {
            vault: Some(Vault::new(dir.path().join("vault.bin"))),
            ..Default::default()
        };
        let mut frame = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(480.0, 320.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    RegulusApp::top_bar(ctx);
                    app.status_bar(ctx);
                    app.show_sessions(ctx);
                },
            )
        };
        let pointer = egui::Event::PointerMoved(egui::pos2(50.0, 200.0));
        let _ = frame(vec![pointer]);
        let _ = frame(vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -750.0),
            modifiers: egui::Modifiers::NONE,
        }]);
        let output = frame(vec![]);
        for icon in [icons::LIST_BULLETS, icons::GEAR, icons::QUESTION] {
            assert!(
                output.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text)
                        if text.galley.text() == icon && text.pos.x < 58.0
                            && text.pos.y >= shape.clip_rect.top()
                            && text.pos.y + text.galley.size().y <= shape.clip_rect.bottom()
                )),
                "{icon} is clipped"
            );
        }
        let settings = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == icons::GEAR => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap();
        let click = |pressed| egui::Event::PointerButton {
            pos: settings,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(settings), click(true)]);
        frame(vec![click(false)]);
        assert!(app.settings.is_some(), "one click should open preferences");
    }

    #[test]
    fn unlocked_vault_popup_fits_its_longest_label_with_padding() {
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("test vault password").unwrap();
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp {
            vault: Some(vault),
            ..Default::default()
        };
        let mut popup_rect = egui::Rect::NOTHING;
        let mut draw = || {
            ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let button = design::menu_item(ui, icons::VAULT, "Cofre");
                    popup_rect = egui::Popup::menu(&button)
                        .open(true)
                        .layout(egui::Layout::top_down(egui::Align::Min))
                        .show(|ui| app.vault_menu(ui))
                        .unwrap()
                        .response
                        .rect;
                });
            })
        };
        let _ = draw();
        let output = draw();
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else {
                    return None;
                };
                [
                    "Bloquear cofre",
                    "Trocar senha mestra…",
                    "Esquecer senha lembrada",
                ]
                .iter()
                .any(|label| text.galley.text().ends_with(label))
                .then(|| {
                    assert!(
                        !text.galley.elided
                            && shape.clip_rect.contains_rect(text.visual_bounding_rect())
                    );
                    text.galley.size().x
                })
            })
            .collect();
        assert!(labels.len() >= 2);
        let longest = labels.into_iter().fold(0.0_f32, f32::max);
        assert!(
            (20.0..=40.0).contains(&(popup_rect.width() - longest)),
            "{popup_rect:?}, label: {longest}"
        );
        assert!(popup_rect.height() < 110.0, "{popup_rect:?}");
    }

    #[test]
    fn host_and_group_counts_use_singular_only_for_one() {
        assert_eq!(count_label(0, "host", "hosts"), "0 hosts");
        assert_eq!(count_label(1, "host", "hosts"), "1 host");
        assert_eq!(count_label(3, "grupo", "grupos"), "3 grupos");
    }

    #[test]
    fn compact_hosts_keeps_actions_and_groups_visible_and_restores_navigation_on_resize() {
        use eframe::App as _;

        let config = Config::from_toml(
            r#"
            [[entries]]
            kind = "folder"
            id = "b0000000-0000-4000-8000-000000000001"
            name = "Plataforma Digital"
            [[entries]]
            kind = "folder"
            id = "b0000000-0000-4000-8000-000000000002"
            name = "Observabilidade"
            [[entries]]
            kind = "session"
            id = "b0000000-0000-4000-8000-000000000003"
            name = "Desktop QA"
            [entries.target]
            protocol = "rdp"
            host = "desktop.example.test"
            port = 3389
        "#,
        )
        .unwrap();
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp {
            config,
            config_path: Some("sessions.toml".into()),
            ..Default::default()
        };
        let mut frame = eframe::Frame::_new_kittest();
        for (size, sidebar_width) in [
            (egui::vec2(960.0, 600.0), 230.0 * 0.82),
            (egui::vec2(480.0, 320.0), 58.0),
            (egui::vec2(600.0, 600.0), 180.0 * 0.82),
            (egui::vec2(960.0, 600.0), 230.0 * 0.82),
        ] {
            let narrow = size.x == 480.0;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            let _ = ctx.run(input.clone(), |ctx| app.update(ctx, &mut frame));
            let output = ctx.run(input, |ctx| app.update(ctx, &mut frame));
            let find = |label: &str| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        let rect = text.galley.rect.translate(text.pos.to_vec2());
                        shape.clip_rect.contains_rect(rect).then_some(rect)
                    }
                    _ => None,
                })
            };
            assert!((ctx.available_rect().left() - sidebar_width).abs() <= 1.0);
            assert_eq!(find("NAVEGAÇÃO").is_none(), narrow);
            assert_eq!(find("Configurações").is_none(), narrow);
            assert!(!app.preferences.sidebar_collapsed);
            assert!(find("ÁREA DE TRABALHO").is_none());
            assert!(find("Organize e acesse suas conexões SSH e RDP.").is_none());
            let new_host = format!("{}  Novo host", icons::PLUS);
            assert!(
                find(if size.x < 700.0 {
                    icons::PLUS
                } else {
                    &new_host
                })
                .is_some()
            );
            let search = find("Buscar hosts").unwrap();
            let filter = find("Todos os protocolos").unwrap();
            let groups = find("Grupos").unwrap();
            let first_group = find("Plataforma Digital").unwrap();
            let second_group = find("Observabilidade").unwrap();
            let hosts = find("Todos os hosts").unwrap();
            assert!(
                (search.center().y - filter.center().y).abs() <= 4.0,
                "{size:?}: {search:?} vs. {filter:?}"
            );
            assert!(
                groups.top() - search.bottom() < 44.0,
                "{size:?}: {search:?} vs. {groups:?}"
            );
            assert_eq!(first_group.top(), second_group.top());
            assert!(hosts.top() > first_group.bottom());
            assert!(find("Desktop QA").is_some());
        }
    }

    #[test]
    fn three_groups_and_the_first_host_fit_before_scrolling_in_grid_and_list() {
        use eframe::App as _;

        let name = "Servidor de processamento e consolidação de relatórios operacionais da plataforma de faturamento e conciliação de pagamentos da região sudeste — homologação e auditoria";
        let mut config = Config::default();
        for group in ["Plataforma", "Dados", "Operações"] {
            config.entries.push(Entry::Folder(Folder {
                id: Uuid::new_v4(),
                name: group.into(),
                entries: Vec::new(),
                default_credential_id: None,
            }));
        }
        for i in 0..13 {
            let label = if i == 0 {
                name.to_owned()
            } else {
                format!("Host QA {i:02}")
            };
            config
                .entries
                .push(Entry::Session(jump_session(&label, Vec::new())));
        }

        for size in [egui::vec2(480.0, 320.0), egui::vec2(960.0, 600.0)] {
            for list_hosts in [false, true] {
                let ctx = egui::Context::default();
                design::install(&ctx);
                let mut app = RegulusApp {
                    config: config.clone(),
                    config_path: Some("sessions.toml".into()),
                    list_hosts,
                    ..Default::default()
                };
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                let mut frame = eframe::Frame::_new_kittest();
                let mut draw = |events, time| {
                    ctx.run(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            events,
                            time: Some(time),
                            ..Default::default()
                        },
                        |ctx| app.update(ctx, &mut frame),
                    )
                };
                draw(vec![], 0.0);
                let output = draw(vec![], 0.1);
                let visible = |output: &egui::FullOutput, label: &str| {
                    output
                        .shapes
                        .iter()
                        .find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.text() == label => {
                                let rect = text.galley.rect.translate(text.pos.to_vec2());
                                shape
                                    .clip_rect
                                    .contains_rect(rect)
                                    .then(|| (rect, text.galley.clone()))
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| {
                            panic!("{label} is not visible at {size:?}, list={list_hosts}")
                        })
                };
                let group_positions = |output| {
                    ["Plataforma", "Dados", "Operações"].map(|label| visible(output, label).0)
                };
                let groups = group_positions(&output);
                assert_eq!(groups[0].top(), groups[2].top());
                let (name_rect, galley) = visible(&output, name);
                assert!(galley.elided);
                assert_eq!(galley.rows[0].glyphs.last().unwrap().chr, '…');
                let badge = visible(&output, "SSH").0;
                assert!(name_rect.right() < badge.left());
                let menu = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text)
                            if text.galley.text() == icons::DOTS_THREE_VERTICAL =>
                        {
                            let rect = text.galley.rect.translate(text.pos.to_vec2());
                            ((rect.center().y - badge.center().y).abs() <= 2.0).then_some(rect)
                        }
                        _ => None,
                    })
                    .unwrap();
                assert!(badge.right() < menu.left());
                let detail = visible(&output, "example.test").0;
                assert!(detail.top() > name_rect.top());

                let pointer = egui::Event::PointerMoved(name_rect.center());
                draw(vec![pointer], 0.2);
                draw(vec![], 1.2);
                let hovered = draw(vec![], 1.5);
                assert!(hovered.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text)
                        if !text.galley.elided && text.galley.text().contains(name)
                            && text.galley.text().contains("example.test")
                )));

                draw(
                    vec![egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -300.0),
                        modifiers: egui::Modifiers::NONE,
                    }],
                    1.6,
                );
                let scrolled = draw(vec![], 1.9);
                assert_eq!(group_positions(&scrolled), groups);
                assert!(!scrolled.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == name
                        && shape.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2()))
                )));
            }
        }
    }

    #[test]
    fn short_hosts_window_keeps_a_full_host_row_visible_inside_a_folder() {
        let folder_id = Uuid::new_v4();
        let config = Config {
            entries: vec![Entry::Folder(Folder {
                id: folder_id,
                name: "Pasta QA".into(),
                entries: vec![
                    test_host_folder("Subgrupo QA", vec![]),
                    Entry::Session(jump_session("Primeiro host", vec![])),
                ],
                default_credential_id: None,
            })],
        };
        for (size, list_hosts) in [480.0, 960.0].into_iter().flat_map(|width| {
            [false, true].map(|list_hosts| (egui::vec2(width, 320.0), list_hosts))
        }) {
            let ctx = egui::Context::default();
            design::install(&ctx);
            let mut app = RegulusApp {
                config: config.clone(),
                folder: Some(folder_id),
                list_hosts,
                ..Default::default()
            };
            draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
            let output = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
            for label in ["Pasta QA", "Subgrupo QA", "Primeiro host", "example.test"] {
                assert!(
                    hosts_test_text(&output, label).is_some(),
                    "{label}, {size:?}, list={list_hosts}: {:?}",
                    output
                        .shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.text() == label => {
                                Some((
                                    text.galley.rect.translate(text.pos.to_vec2()),
                                    shape.clip_rect,
                                ))
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn opening_a_folder_does_not_inherit_the_root_host_scroll_offset() {
        let sessions = |prefix| {
            (0..14)
                .map(|i| Entry::Session(jump_session(&format!("{prefix} {i:02}"), vec![])))
                .collect::<Vec<_>>()
        };
        let mut entries = vec![test_host_folder("Pasta QA", sessions("Interno"))];
        entries.extend(sessions("Externo"));
        let mut app = RegulusApp {
            config: Config { entries },
            list_hosts: true,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        design::install(&ctx);
        let size = egui::vec2(960.0, 600.0);
        draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        let output = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        let host = hosts_test_text(&output, "Interno 00").unwrap().center();
        draw_hosts_test_frame(
            &ctx,
            &mut app,
            size,
            vec![
                egui::Event::PointerMoved(host),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -360.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let scrolled = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        assert!(hosts_test_text(&scrolled, "Interno 00").is_none());
        let folder = hosts_test_text(&scrolled, "Pasta QA").unwrap().center();
        click_hosts_test_target(&ctx, &mut app, size, folder);
        assert!(app.folder.is_some());
        let output = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        assert!(hosts_test_text(&output, "Interno 00").is_some());
    }

    #[test]
    fn returning_from_a_folder_preserves_the_parent_group_page() {
        let entries = vec![
            test_host_folder("Grupo 1", vec![]),
            test_host_folder("Grupo 2", vec![]),
            test_host_folder("Grupo 3", vec![]),
            test_host_folder("Grupo 4", vec![test_host_folder("Subgrupo", vec![])]),
        ];
        let mut app = RegulusApp {
            config: Config { entries },
            ..Default::default()
        };
        let ctx = egui::Context::default();
        design::install(&ctx);
        let size = egui::vec2(960.0, 600.0);
        draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        let output = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        let next = hosts_test_text(&output, icons::CARET_RIGHT)
            .unwrap()
            .center();
        click_hosts_test_target(&ctx, &mut app, size, next);
        let second_page = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        let child = hosts_test_text(&second_page, "Grupo 4").unwrap().center();
        click_hosts_test_target(&ctx, &mut app, size, child);
        let inside = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        assert!(hosts_test_text(&inside, "Subgrupo").is_some());
        let back = format!("{}  Voltar", icons::CARET_LEFT);
        let back = hosts_test_text(&inside, &back).unwrap().center();
        click_hosts_test_target(&ctx, &mut app, size, back);
        assert!(app.folder.is_none());
        let returned = draw_hosts_test_frame(&ctx, &mut app, size, vec![]);
        assert!(hosts_test_text(&returned, "Grupo 4").is_some());
    }

    fn click_hosts_test_target(
        ctx: &egui::Context,
        app: &mut RegulusApp,
        size: egui::Vec2,
        pos: egui::Pos2,
    ) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw_hosts_test_frame(
            ctx,
            app,
            size,
            vec![egui::Event::PointerMoved(pos), button(true)],
        );
        draw_hosts_test_frame(ctx, app, size, vec![button(false)]);
    }

    fn test_host_folder(name: &str, entries: Vec<Entry>) -> Entry {
        Entry::Folder(Folder {
            id: Uuid::new_v4(),
            name: name.into(),
            entries,
            default_credential_id: None,
        })
    }

    fn draw_hosts_test_frame(
        ctx: &egui::Context,
        app: &mut RegulusApp,
        size: egui::Vec2,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        use eframe::App as _;
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| app.update(ctx, &mut eframe::Frame::_new_kittest()),
        )
    }

    fn hosts_test_text(output: &egui::FullOutput, label: &str) -> Option<egui::Rect> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                shape.clip_rect.contains_rect(rect).then_some(rect)
            }
            _ => None,
        })
    }

    #[test]
    fn opening_a_group_found_by_name_displays_its_hosts() {
        let config = Config::from_toml(
            r#"
            [[entries]]
            kind = "folder"
            id = "b0000000-0000-4000-8000-000000000001"
            name = "Produção"
            [[entries.entries]]
            kind = "session"
            id = "b0000000-0000-4000-8000-000000000002"
            name = "edge-01"
            [entries.entries.target]
            protocol = "rdp"
            host = "edge.example.test"
            port = 3389
        "#,
        )
        .unwrap();
        let mut app = RegulusApp {
            folder: Some(config.entries[0].id()),
            config,
            search: "  PRODUÇÃO  ".into(),
            protocol_filter: ProtocolFilter::Rdp,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        design::install(&ctx);
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.hosts(ui));
        });
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "edge-01"
        )));
    }

    #[test]
    fn hidden_selected_host_does_not_offer_connection_actions() {
        let config = Config::from_toml(
            r#"
            [[entries]]
            kind = "session"
            id = "b0000000-0000-4000-8000-000000000001"
            name = "Windows QA SSH"
            [entries.target]
            protocol = "ssh"
            host = "ssh.example.test"
            port = 22
            [entries.target.auth]
            auth_method = "agent"
            [[entries]]
            kind = "session"
            id = "b0000000-0000-4000-8000-000000000002"
            name = "Windows QA RDP"
            [entries.target]
            protocol = "rdp"
            host = "rdp.example.test"
            port = 3389
        "#,
        )
        .unwrap();
        let mut app = RegulusApp {
            selected: Some(config.entries[0].id()),
            config,
            search: "Windows".into(),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut shows_connect = |filter, search: &str| {
            app.protocol_filter = filter;
            app.search = search.into();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.hosts(ui));
            });
            output.shapes.iter().any(|shape| {
                matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Conectar"
                )
            })
        };
        assert!(shows_connect(ProtocolFilter::default(), "Windows"));
        assert!(!shows_connect(ProtocolFilter::Rdp, "Windows"));
        assert!(!shows_connect(ProtocolFilter::default(), "RDP"));
    }

    #[test]
    fn sidebar_toggle_keeps_keyboard_focus_between_layouts() {
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp::default();
        let draw = |app: &mut RegulusApp, events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 650.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| app.show_sessions(ctx),
            );
        };
        draw(&mut app, vec![]);
        let toggle = egui::Id::new(egui::Id::new("sidebar-toggle").value().wrapping_add(1));
        ctx.memory_mut(|memory| memory.request_focus(toggle));
        for (key, collapsed) in [(egui::Key::Enter, true), (egui::Key::Space, false)] {
            draw(
                &mut app,
                vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            draw(&mut app, vec![]);
            assert!(ctx.memory(|memory| memory.has_focus(toggle)));
            assert_eq!(app.preferences.sidebar_collapsed, collapsed);
        }
    }

    #[test]
    fn sidebar_toggle_does_not_overwrite_unreadable_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.toml");
        let invalid = "terminal_size = 19\nterminal_colors = ???";
        std::fs::write(&path, invalid).unwrap();
        let ctx = egui::Context::default();
        let mut app = RegulusApp::load(dir.path(), false, &ctx);
        app.toggle_sidebar(&ctx);
        assert!(app.preferences.sidebar_collapsed);
        assert_eq!(std::fs::read_to_string(path).unwrap(), invalid);
    }

    #[test]
    fn preferences_autosave_preserves_unreadable_file_after_sftp_resize() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.toml");
        let invalid = "sftp_panel_width = ???";
        std::fs::write(&path, invalid).unwrap();
        let mut app = RegulusApp::load(dir.path(), false, &egui::Context::default());
        app.preferences.sftp_panel_width = Some(350);
        app.autosave_preferences();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
    }

    #[test]
    fn sidebar_toggle_persists_and_hides_navigation_labels_profile_and_footer() {
        use eframe::App as _;

        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp {
            theme_path: Some(dir.path().join("theme")),
            ..Default::default()
        };
        let mut frame = eframe::Frame::_new_kittest();
        for collapsed in [false, true, false] {
            if collapsed != app.preferences.sidebar_collapsed {
                app.toggle_sidebar(&ctx);
            }
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 650.0),
                    )),
                    ..Default::default()
                },
                |ctx| app.update(ctx, &mut frame),
            );
            for label in [
                "NAVEGAÇÃO",
                "Known hosts",
                "Perfil local",
                "Nenhuma sessão ativa",
            ] {
                let visible = output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text().ends_with(label))
                });
                assert_eq!(visible, !collapsed, "{label}");
            }
            assert_eq!(
                Preferences::load(&dir.path().join("preferences.toml"))
                    .unwrap()
                    .sidebar_collapsed,
                collapsed
            );
        }
    }

    #[test]
    fn vault_deadline_wakes_the_ui_and_updates_the_footer_without_input() {
        use eframe::App as _;

        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::new(dir.path().join("vault.bin"));
        vault.create("test vault password").unwrap();
        let ctx = egui::Context::default();
        design::install(&ctx);
        let mut app = RegulusApp {
            vault: Some(vault),
            preferences: Preferences {
                vault_timeout_minutes: 5,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut frame = eframe::Frame::_new_kittest();
        let state_drawn = |output: egui::FullOutput, state: &str| {
            output.shapes.iter().any(|shape| {
                matches!(
                    &shape.shape, egui::Shape::Text(text)
                        if text.galley.text().ends_with(state) && text.pos.y > 250.0
                )
            })
        };
        let output = ctx.run(egui::RawInput::default(), |ctx| app.update(ctx, &mut frame));
        assert!(state_drawn(output, "Cofre desbloqueado"));
        while ctx.has_requested_repaint() {
            let _ = ctx.run(egui::RawInput::default(), |_| {});
        }
        let (wake, wait) = mpsc::channel();
        ctx.set_request_repaint_callback(move |_| {
            let _ = wake.send(());
        });
        let deadline = Instant::now() + Duration::from_millis(30);
        app.vault_deadline = Some(deadline);
        app.vault_repaint.as_ref().unwrap().send(deadline).unwrap();
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        let output = ctx.run(egui::RawInput::default(), |ctx| app.update(ctx, &mut frame));
        assert!(!app.vault.as_ref().unwrap().is_unlocked());
        assert!(state_drawn(output, "Cofre bloqueado"));
    }

    #[test]
    fn shortcut_labels_use_glyphs_in_the_default_ui_font() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let font = egui::TextStyle::Body.resolve(&ctx.style());
            for (_, _, binding, label) in SHORTCUTS {
                let text = format!("{binding} — {label}");
                assert!(
                    ctx.fonts_mut(|fonts| fonts.has_glyphs(&font, &text)),
                    "{text}"
                );
            }
        });
    }

    #[test]
    fn app_shortcuts_leave_word_selection_to_the_focused_text_edit() {
        use eframe::App as _;

        let mut app = RegulusApp {
            search: "one two".into(),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        design::install(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            ctx.memory_mut(|memory| memory.request_focus(search_id()));
            app.update(ctx, &mut frame);
            let mut state = egui::TextEdit::load_state(ctx, search_id()).unwrap();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(0),
                )));
            egui::TextEdit::store_state(ctx, search_id(), state);
        });
        let modifiers = egui::Modifiers {
            ctrl: true,
            shift: true,
            command: true,
            ..Default::default()
        };
        let event = egui::Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: Some(egui::Key::ArrowRight),
            pressed: true,
            repeat: false,
            modifiers,
        };
        let input = egui::RawInput {
            modifiers,
            events: vec![event.clone()],
            ..Default::default()
        };
        let _ = ctx.run(input.clone(), |ctx| {
            assert!(ctx.memory(|memory| memory.has_focus(search_id())));
            app.update(ctx, &mut frame);
            let state = egui::TextEdit::load_state(ctx, search_id()).unwrap();
            let selected = state.cursor.char_range().unwrap().as_sorted_char_range();
            assert_eq!(&app.search[selected], "one");
            assert!(ctx.input(|input| input.events.contains(&event)));
        });
        let mut input = input;
        input.events.insert(
            0,
            egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: Some(egui::Key::ArrowRight),
                pressed: false,
                repeat: false,
                modifiers,
            },
        );
        let _ = ctx.run(input, |ctx| {
            ctx.memory_mut(|memory| memory.surrender_focus(search_id()));
            app.update(ctx, &mut frame);
            assert!(!ctx.input(|input| input.events.contains(&event)));
        });
    }

    #[test]
    fn app_shortcuts_preserve_blocked_input_and_match_exactly() {
        let event = |modifiers, repeat| egui::Event::Key {
            key: egui::Key::F,
            physical_key: Some(egui::Key::F),
            pressed: true,
            repeat,
            modifiers,
        };
        let chord = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        let mut events = vec![event(chord, false)];
        assert_eq!(take_shortcut(&mut events, true), None);
        assert_eq!(events, vec![event(chord, false)]);
        assert_eq!(
            take_shortcut(&mut events, false),
            Some(Shortcut::FindSession)
        );
        assert!(events.is_empty());

        let mut events = vec![
            event(chord | egui::Modifiers::ALT, false),
            event(chord, true),
        ];
        assert_eq!(take_shortcut(&mut events, false), None);
        assert_eq!(events.len(), 2);
    }
}
