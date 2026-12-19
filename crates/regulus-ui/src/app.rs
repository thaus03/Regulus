use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use eframe::egui;
use regulus_core::{Config, Entry, Folder, SessionTarget, Uuid};
use regulus_vault::Vault;

use crate::{
    editor::SessionEditor,
    instance::Activation,
    preferences::{THEMES, load_theme, save_theme},
    rdp_tabs::RdpTabs,
    sessions::{self, TreeAction},
    ssh_tabs::SshTabs,
    vault_dialog::VaultDialog,
};

#[derive(Default)]
pub struct RegulusApp {
    config: Config,
    config_path: Option<PathBuf>,
    vault: Option<Vault>,
    vault_dialog: Option<VaultDialog>,
    dialog: Option<Dialog>,
    dialog_error: Option<String>,
    error: Option<String>,
    selected: Option<Uuid>,
    search: String,
    theme: egui::ThemePreference,
    theme_path: Option<PathBuf>,
    activation: Option<Activation>,
    ssh: SshTabs,
    rdp: RdpTabs,
}

enum Dialog {
    Session(Box<SessionEditor>),
    Folder {
        parent: Option<Uuid>,
        existing: Option<Uuid>,
        name: String,
    },
    Delete {
        id: Uuid,
        name: String,
    },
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
    pub fn load(dir: &Path, ctx: &egui::Context) -> Self {
        let mut app = Self::default();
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
        let mut action = None;
        egui::SidePanel::left("sessions")
            .default_width(220.0)
            .max_width(ctx.available_rect().width() * 0.4)
            .show(ctx, |ui| {
                ui.heading("Sessões");
                ui.add_enabled_ui(self.config_path.is_some(), |ui| {
                    ui.menu_button("Novo", |ui| sessions::new_menu(ui, None, &mut action));
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .id(search_id())
                        .desired_width(ui.available_width())
                        .hint_text("Buscar nome ou host"),
                );
                ui.separator();

                let query = self.search.trim().to_lowercase();
                if self.config.entries.is_empty() {
                    ui.label("Nenhuma sessão salva.");
                } else if !self
                    .config
                    .entries
                    .iter()
                    .any(|entry| sessions::matches_tree(entry, &query))
                {
                    ui.label("Nenhum resultado.");
                } else {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        sessions::show_tree(
                            ui,
                            &self.config.entries,
                            &query,
                            self.selected,
                            &mut action,
                        );
                    });
                }
            });

        if let Some(action) = action {
            self.tree_action(ctx, action);
        }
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
                });
            }
            TreeAction::Select(id) => self.selected = Some(id),
            TreeAction::Connect(id) => {
                self.selected = Some(id);
                self.connect(ctx, id);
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
            && !matches!(dialog, Dialog::Folder { .. });
        let modal = egui::Modal::new(egui::Id::new("session_action")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            let button = match &mut dialog {
                Dialog::Session(editor) => {
                    editor.show(ui);
                    "Salvar"
                }
                Dialog::Folder { name, existing, .. } => {
                    ui.heading(if existing.is_some() {
                        "Editar pasta"
                    } else {
                        "Nova pasta"
                    });
                    ui.label("Nome");
                    ui.text_edit_singleline(name);
                    "Salvar"
                }
                Dialog::Delete { name, .. } => {
                    ui.heading("Confirmar exclusão");
                    ui.label(format!("Excluir «{name}» e todo o seu conteúdo?"));
                    "Excluir"
                }
            };
            if let Some(error) = &self.dialog_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.separator();
            ui.horizontal(|ui| {
                (
                    ui.button(button).clicked(),
                    ui.button("Cancelar").clicked(),
                    needs_vault && ui.button("Abrir cofre").clicked(),
                )
            })
            .inner
        });
        if modal.inner.1 || modal.should_close() {
            self.dialog_error = None;
            return;
        }
        if modal.inner.2 {
            self.vault_dialog = Some(VaultDialog::default());
        }
        if modal.inner.0 {
            self.dialog_error = None;
            match self.submit_dialog(&dialog) {
                Ok(()) => return,
                Err(error) => self.dialog_error = Some(error),
            }
        }
        self.dialog = Some(dialog);
    }

    fn submit_dialog(&mut self, dialog: &Dialog) -> Result<(), String> {
        let mut config = self.config.clone();
        let mut new_credential = None;
        let mut selected = self.selected;
        match dialog {
            Dialog::Session(editor) => {
                let mut session = editor.session()?;
                let siblings = session_children(&mut config, editor.parent)?;
                if let Some(password) = editor.password() {
                    let id = Uuid::new_v4();
                    self.unlocked_vault()?
                        .set_password(id, password.clone())
                        .map_err(|error| error.to_string())?;
                    session.credential_id = Some(id);
                    new_credential = Some(id);
                }
                selected = Some(session.id);
                update_entry(siblings, editor.existing, Entry::Session(session));
            }
            Dialog::Folder {
                parent,
                existing,
                name,
            } => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("Informe o nome da pasta.".into());
                }
                let siblings = session_children(&mut config, *parent)?;
                if let Some(id) = existing {
                    if let Some(Entry::Folder(folder)) =
                        siblings.iter_mut().find(|entry| entry.id() == *id)
                    {
                        folder.name = name.into();
                    }
                } else {
                    siblings.push(Entry::Folder(Folder {
                        id: Uuid::new_v4(),
                        name: name.into(),
                        entries: Vec::new(),
                    }));
                }
            }
            Dialog::Delete { id, .. } => {
                if let Some((parent, _)) = sessions::locate(&config.entries, *id, None) {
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
        Ok(())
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
        sessions::credentials(&self.config.entries, &mut old_ids);
        sessions::credentials(&config.entries, &mut new_ids);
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

    fn connect(&mut self, ctx: &egui::Context, id: Uuid) {
        if let Some((_, Entry::Session(session))) = sessions::locate(&self.config.entries, id, None)
            && let Some(dir) = self.config_path.as_deref().and_then(Path::parent)
        {
            match session.target {
                SessionTarget::Ssh(_) => {
                    self.rdp.hide();
                    self.ssh
                        .open(ctx, session.clone(), self.vault.as_ref(), dir);
                }
                SessionTarget::Rdp(_) => {
                    self.ssh.hide();
                    self.rdp
                        .open(ctx, session.clone(), self.vault.as_ref(), dir);
                }
            }
        }
    }

    fn show_workspace(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(vault) = &mut self.vault {
                ui.menu_button("Cofre", |ui| {
                    if vault.is_unlocked() {
                        if ui.button("Bloquear").clicked() {
                            vault.lock();
                            ui.close();
                        }
                        if ui.button("Trocar senha mestra…").clicked() {
                            self.vault_dialog = Some(VaultDialog::change_password());
                            ui.close();
                        }
                    } else if ui.button("Abrir…").clicked() {
                        self.vault_dialog = Some(VaultDialog::default());
                        ui.close();
                    }
                    #[cfg(all(
                        feature = "keyring",
                        any(target_os = "linux", target_os = "windows")
                    ))]
                    if ui.button("Esquecer senha lembrada").clicked() {
                        if let Err(error) = vault.forget_master_password() {
                            self.error = Some(error.to_string());
                        }
                        ui.close();
                    }
                });
            }
            ui.menu_button("Aparência", |ui| {
                for (theme, label) in THEMES {
                    if ui.selectable_label(self.theme == theme, label).clicked() {
                        if let Some(path) = &self.theme_path
                            && let Err(error) = save_theme(path, theme)
                        {
                            self.error = Some(format!("Não foi possível salvar o tema: {error}"));
                        }
                        self.theme = theme;
                        ui.ctx().set_theme(theme);
                        ui.close();
                    }
                }
            });
            ui.menu_button("Atalhos", |ui| {
                for (_, _, binding, label) in SHORTCUTS {
                    ui.label(format!("{binding} — {label}"));
                }
            });
        });
        if self.ssh.tabs(ui) {
            self.rdp.hide();
        }
        if self.rdp.tabs(ui) {
            self.ssh.hide();
        }
        ui.separator();
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if self.rdp.workspace(
            ui,
            &self.config.entries,
            self.vault.as_ref(),
            self.dialog.is_some() || self.vault_dialog.is_some(),
        ) {
            return;
        }
        if self.ssh.workspace(
            ui,
            &self.config.entries,
            self.vault.as_ref(),
            self.config_path.as_deref().and_then(Path::parent),
            self.dialog.is_some() || self.vault_dialog.is_some(),
        ) {
            return;
        }
        if let Some((_, Entry::Session(session))) = self
            .selected
            .and_then(|id| sessions::locate(&self.config.entries, id, None))
        {
            let connection = session.target.connection();
            ui.heading(&session.name);
            ui.label(format!("{}:{}", connection.host, connection.port));
            let connect = ui.button("Conectar").clicked();
            if let SessionTarget::Rdp(settings) = &session.target
                && ui.button("Abrir no cliente do sistema").clicked()
                && let Err(error) = regulus_rdp::launch_system_client(settings)
            {
                self.error = Some(error.to_string());
            }
            if connect {
                self.connect(ui.ctx(), session.id);
            }
        } else {
            ui.centered_and_justified(|ui| ui.label("Nenhuma sessão aberta."));
        }
    }

    fn shortcuts_blocked(&self, ctx: &egui::Context) -> bool {
        self.dialog.is_some()
            || self.vault_dialog.is_some()
            || self.ssh.blocks_shortcuts()
            || self.rdp.blocks_shortcuts()
            || ctx.memory(|memory| memory.top_modal_layer().is_some())
            || ctx
                .memory(|memory| memory.focused())
                .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
    }

    fn next_tab(&mut self) {
        let current = self.ssh.active().or(self.rdp.active());
        let next = {
            let mut tabs = self
                .ssh
                .tab_ids()
                .map(|id| (id, false))
                .chain(self.rdp.tab_ids().map(|id| (id, true)));
            let first = tabs.next();
            if first.is_some_and(|(id, _)| Some(id) == current) {
                tabs.next().or(first)
            } else {
                tabs.find(|(id, _)| Some(*id) == current)
                    .and_then(|_| tabs.next())
                    .or(first)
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
        if let Some(activation) = &mut self.activation {
            activation.update(ctx);
        }
        self.ssh.poll(ctx);
        self.rdp.poll(ctx);
        let blocked = self.shortcuts_blocked(ctx);
        self.show_sessions(ctx);
        egui::CentralPanel::default().show(ctx, |ui| self.show_workspace(ui));

        if let Some(dialog) = &mut self.vault_dialog
            && let Some(vault) = &mut self.vault
        {
            if dialog.show(ctx, vault, &mut self.error) {
                self.vault_dialog = None;
            }
        } else {
            self.show_dialog(ctx);
        }
        if self.vault_dialog.is_none() && self.dialog.is_none() && !self.rdp.prompt(ctx) {
            self.ssh.prompt(ctx);
        }
        let blocked = blocked || self.shortcuts_blocked(ctx);
        match ctx.input_mut(|input| take_shortcut(&mut input.events, blocked)) {
            Some(Shortcut::FindSession) => {
                ctx.memory_mut(|memory| memory.request_focus(search_id()))
            }
            Some(Shortcut::NewSession) if self.config_path.is_some() => {
                self.tree_action(ctx, TreeAction::AddSession(None));
                ctx.request_repaint();
            }
            Some(Shortcut::NextTab) => {
                self.next_tab();
                ctx.request_repaint();
            }
            _ => {}
        }
    }
}

fn session_children(config: &mut Config, parent: Option<Uuid>) -> Result<&mut Vec<Entry>, String> {
    sessions::children_mut(&mut config.entries, parent)
        .ok_or_else(|| "A pasta não está mais disponível.".into())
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
