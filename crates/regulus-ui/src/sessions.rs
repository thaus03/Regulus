use eframe::egui;
use regulus_core::{Entry, Session, SessionTarget, Uuid};

use crate::design::{self, icons};

#[derive(Clone, Copy)]
pub enum TreeAction {
    AddSession(Option<Uuid>),
    AddFolder(Option<Uuid>),
    Select(Uuid),
    Connect(Uuid),
    Monitor(Uuid),
    Edit(Uuid),
    Duplicate(Uuid),
    Delete(Uuid),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ProtocolFilter {
    #[default]
    All,
    Ssh,
    Rdp,
    #[cfg(windows)]
    Wsl,
}

impl ProtocolFilter {
    pub const CHOICES: &'static [(Self, &'static str)] = &[
        (Self::All, "Todos os protocolos"),
        (Self::Ssh, "SSH"),
        (Self::Rdp, "RDP"),
        #[cfg(windows)]
        (Self::Wsl, "WSL local"),
    ];

    fn accepts(self, session: &Session) -> bool {
        #[cfg(windows)]
        if self == Self::Wsl {
            return matches!(session.target, SessionTarget::Wsl(_));
        }
        matches!(
            (self, &session.target),
            (Self::All, _)
                | (Self::Ssh, SessionTarget::Ssh(_))
                | (Self::Rdp, SessionTarget::Rdp(_))
        )
    }
}

pub fn collect<'a>(
    entries: &'a [Entry],
    query: &str,
    filter: ProtocolFilter,
    hosts: &mut Vec<&'a Session>,
) {
    for entry in entries {
        match entry {
            Entry::Session(session) if filter.accepts(session) && matches_tree(entry, query) => {
                hosts.push(session)
            }
            Entry::Session(_) => {}
            Entry::Folder(folder) => collect(
                &folder.entries,
                folder_query(&folder.name, query),
                filter,
                hosts,
            ),
        }
    }
}

pub fn folder_query<'a>(name: &str, query: &'a str) -> &'a str {
    if name_matches(name, query) { "" } else { query }
}

pub fn entry_menu(
    ui: &mut egui::Ui,
    id: Uuid,
    folder: bool,
    monitorable: bool,
    action: &mut Option<TreeAction>,
) {
    let create = [
        (icons::PLUS, "Novo host", TreeAction::AddSession(Some(id))),
        (
            icons::FOLDER_SIMPLE_PLUS,
            "Nova pasta",
            TreeAction::AddFolder(Some(id)),
        ),
    ];
    let open = [
        (!folder).then_some((icons::PLAY, "Conectar", TreeAction::Connect(id))),
        monitorable.then_some((icons::ACTIVITY, "Monitorar", TreeAction::Monitor(id))),
    ];
    let manage = [
        (icons::PENCIL_SIMPLE, "Editar", TreeAction::Edit(id)),
        (icons::COPY, "Duplicar", TreeAction::Duplicate(id)),
        (icons::TRASH, "Excluir…", TreeAction::Delete(id)),
    ];
    let create = create.into_iter().filter(|_| folder);
    let actions = open.into_iter().flatten().chain(manage);
    let text_width = create
        .clone()
        .chain(actions.clone())
        .map(|(_, label, _)| design::menu_label_width(ui, label))
        .fold(0.0_f32, f32::max);
    ui.set_width(text_width);
    let height = if ui.ctx().content_rect().height() < 400.0 {
        ui.spacing_mut().item_spacing.y = 4.0;
        28.0
    } else {
        40.0
    };
    for (icon, label, item) in create {
        action_button(ui, icon, label, height, item, action);
    }
    if folder {
        ui.separator();
    }
    for (icon, label, item) in actions {
        action_button(ui, icon, label, height, item, action);
    }
}

pub fn card(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    icon: &str,
    name: &str,
    detail: &str,
    pill: Option<&str>,
    selected: bool,
) -> Card {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let visual = ui.visuals();
    ui.painter().rect(
        rect,
        10,
        if response.hovered() {
            visual.faint_bg_color
        } else {
            visual.window_fill
        },
        if selected {
            visual.selection.stroke
        } else {
            visual.window_stroke
        },
        egui::StrokeKind::Inside,
    );
    let accent = match (pill, visual.dark_mode) {
        (Some("SSH"), true) => design::hex(0x67dbc1),
        (Some("SSH"), false) => design::hex(0x106a5b),
        (Some("RDP"), true) => design::hex(0xd4b9ff),
        (Some("RDP"), false) => design::hex(0x634291),
        _ => visual.hyperlink_color,
    };
    let compact = size.y <= 44.0;
    let slim = size.y <= 32.0;
    let (tile_inset, tile_size, text_inset) = if slim {
        (14.0, 20.0, 28.0)
    } else if compact {
        (22.0, 28.0, 42.0)
    } else {
        (30.0, 36.0, 56.0)
    };
    let tile = egui::Rect::from_center_size(
        rect.left_center() + egui::vec2(tile_inset, 0.0),
        egui::Vec2::splat(tile_size),
    );
    ui.painter()
        .rect_filled(tile, 8, accent.gamma_multiply(0.18));
    ui.painter().text(
        tile.center(),
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::proportional(if slim { 14.0 } else { 20.0 }),
        accent,
    );
    let text_end = rect.right()
        - if pill.is_some() {
            89.0
        } else if compact {
            31.0
        } else {
            35.0
        };
    let origin = rect.left_center() + egui::vec2(text_inset, 0.0);
    let text_clip = egui::Rect::from_min_max(
        egui::pos2(origin.x, rect.top()),
        egui::pos2(text_end, rect.bottom()),
    );
    let painter = ui.painter().with_clip_rect(text_clip);
    let name_size = if slim { 12.0 } else { 14.0 };
    for (text, font, color, offset) in [
        (
            name,
            egui::FontId::new(name_size, egui::FontFamily::Name("Inter SemiBold".into())),
            visual.text_color(),
            if slim { -6.5 } else { -9.0 },
        ),
        (
            detail,
            egui::FontId::proportional(if slim { 10.0 } else { 11.0 }),
            visual.weak_text_color(),
            if slim { 7.5 } else { 10.0 },
        ),
    ] {
        let mut job =
            egui::text::LayoutJob::simple(text.to_owned(), font, color, text_clip.width().max(0.0));
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = painter.layout_job(job);
        painter.galley(
            origin + egui::vec2(0.0, offset - galley.size().y / 2.0),
            galley,
            color,
        );
    }
    if let Some(pill) = pill {
        let chip = egui::Rect::from_center_size(
            rect.right_center() - egui::vec2(54.0, 0.0),
            egui::vec2(38.0, 22.0),
        );
        ui.painter()
            .rect_filled(chip, 6, accent.gamma_multiply(0.18));
        ui.painter().text(
            chip.center(),
            egui::Align2::CENTER_CENTER,
            pill,
            egui::FontId::proportional(12.0),
            accent,
        );
    }
    Card(response.on_hover_text(format!("{name}\n{detail}")))
}

pub struct Card(egui::Response);

impl Card {
    pub fn with_menu(
        self,
        ui: &mut egui::Ui,
        mut content: impl FnMut(&mut egui::Ui),
    ) -> egui::Response {
        let area = egui::Rect::from_center_size(
            self.0.rect.right_center() - egui::vec2(18.0, 0.0),
            egui::vec2(26.0, 32.0),
        );
        let menu = ui.interact(area, self.0.id.with("actions"), egui::Sense::click());
        menu.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Ações")
        });
        if menu.hovered() || menu.has_focus() {
            ui.painter()
                .rect_filled(area, 6, ui.visuals().faint_bg_color);
        }
        ui.painter().text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            icons::DOTS_THREE_VERTICAL,
            egui::FontId::proportional(17.0),
            ui.visuals().weak_text_color(),
        );
        egui::Popup::menu(&menu)
            .align(egui::RectAlign::BOTTOM_END)
            .width(0.0)
            .show(&mut content);
        egui::Popup::context_menu(&self.0).width(0.0).show(content);
        self.0
    }
}

pub fn protocol(session: &Session) -> (&'static str, &'static str) {
    match session.target {
        SessionTarget::Ssh(_) => ("SSH", icons::TERMINAL_WINDOW),
        SessionTarget::Rdp(_) => ("RDP", icons::WINDOWS_LOGO),
        SessionTarget::Wsl(_) => ("WSL", icons::TERMINAL_WINDOW),
    }
}

fn action_button(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    height: f32,
    item: TreeAction,
    action: &mut Option<TreeAction>,
) {
    if design::card_menu_item(ui, icon, label, height).clicked() {
        *action = Some(item);
        ui.close();
    }
}

pub fn matches_tree(entry: &Entry, query: &str) -> bool {
    match entry {
        Entry::Session(session) => {
            name_matches(&session.name, query)
                || match &session.target {
                    SessionTarget::Ssh(settings) => name_matches(&settings.connection.host, query),
                    SessionTarget::Rdp(settings) => name_matches(&settings.connection.host, query),
                    SessionTarget::Wsl(settings) => name_matches(&settings.distro, query),
                }
        }
        Entry::Folder(folder) => {
            name_matches(&folder.name, query)
                || folder
                    .entries
                    .iter()
                    .any(|entry| matches_tree(entry, query))
        }
    }
}

fn name_matches(value: &str, query: &str) -> bool {
    value.to_lowercase().contains(query)
}

pub fn locate(entries: &[Entry], id: Uuid, parent: Option<Uuid>) -> Option<(Option<Uuid>, &Entry)> {
    for entry in entries {
        if entry.id() == id {
            return Some((parent, entry));
        }
        if let Entry::Folder(folder) = entry
            && let Some(found) = locate(&folder.entries, id, Some(folder.id))
        {
            return Some(found);
        }
    }
    None
}

pub fn children_mut(entries: &mut Vec<Entry>, parent: Option<Uuid>) -> Option<&mut Vec<Entry>> {
    let Some(id) = parent else {
        return Some(entries);
    };
    for entry in entries {
        if let Entry::Folder(folder) = entry {
            if folder.id == id {
                return Some(&mut folder.entries);
            }
            if let Some(found) = children_mut(&mut folder.entries, parent) {
                return Some(found);
            }
        }
    }
    None
}

pub fn duplicate(entry: &mut Entry) {
    match entry {
        Entry::Session(session) => session.id = Uuid::new_v4(),
        Entry::Folder(folder) => {
            folder.id = Uuid::new_v4();
            folder.entries.iter_mut().for_each(duplicate);
        }
    }
}

pub fn private_credentials(entries: &[Entry], ids: &mut std::collections::BTreeSet<Uuid>) {
    for entry in entries {
        match entry {
            Entry::Folder(folder) => private_credentials(&folder.entries, ids),
            Entry::Session(session) => ids.extend(session.credential_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regulus_core::{ConnectionSettings, Folder, Session, SessionTarget, SshAuth, SshSettings};

    #[test]
    fn card_actions_fit_at_the_window_edge_for_both_triggers() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 320.0));
        let card_size = egui::vec2(230.0, 66.0);
        let card_rect = egui::Rect::from_min_size(egui::pos2(242.0, 246.0), card_size);
        let menu_button = card_rect.right_center() - egui::vec2(18.0, 0.0);
        let pointer = card_rect.right_bottom() - egui::vec2(8.0, 3.0);
        let id = Uuid::new_v4();
        for (folder, monitorable, labels) in [
            (
                false,
                true,
                vec!["Conectar", "Monitorar", "Editar", "Duplicar", "Excluir…"],
            ),
            (
                false,
                false,
                vec!["Conectar", "Editar", "Duplicar", "Excluir…"],
            ),
            (
                true,
                false,
                vec!["Novo host", "Nova pasta", "Editar", "Duplicar", "Excluir…"],
            ),
        ] {
            for (button, anchor) in [
                (egui::PointerButton::Primary, menu_button),
                (egui::PointerButton::Secondary, pointer),
            ] {
                let ctx = egui::Context::default();
                design::install(&ctx);
                let mut action = None;
                let mut menu_rect = egui::Rect::NOTHING;
                let mut draw =
                    |events| {
                        ctx.run(
                            egui::RawInput {
                                screen_rect: Some(screen),
                                events,
                                ..Default::default()
                            },
                            |ctx| {
                                egui::CentralPanel::default().frame(egui::Frame::NONE).show(
                                    ctx,
                                    |ui| {
                                        let mut card_ui = ui
                                            .new_child(egui::UiBuilder::new().max_rect(card_rect));
                                        let response = card(
                                            &mut card_ui,
                                            card_size,
                                            icons::FOLDER_SIMPLE,
                                            "Teste",
                                            "Dados fictícios",
                                            None,
                                            false,
                                        )
                                        .with_menu(&mut card_ui, |ui| {
                                            entry_menu(ui, id, folder, monitorable, &mut action);
                                            menu_rect = ui.min_rect();
                                        });
                                        assert_eq!(response.rect, card_rect);
                                    },
                                );
                            },
                        )
                    };
                draw(vec![]);
                let click = |pos, button, pressed| egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                draw(vec![
                    egui::Event::PointerMoved(anchor),
                    click(anchor, button, true),
                ]);
                draw(vec![click(anchor, button, false)]);
                draw(vec![]);
                let frame = draw(vec![]);
                let entries: Vec<_> = frame
                    .shapes
                    .iter()
                    .filter_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else {
                            return None;
                        };
                        labels
                            .contains(&text.galley.text())
                            .then(|| (text.galley.text(), text.pos, text.galley.size()))
                    })
                    .collect();
                assert_eq!(
                    entries.iter().map(|entry| entry.0).collect::<Vec<_>>(),
                    labels
                );
                let longest = entries
                    .iter()
                    .map(|entry| entry.2.x)
                    .fold(0.0_f32, f32::max);
                let edit = entries.iter().find(|entry| entry.0 == "Editar").unwrap();
                let edit_pos = edit.1 + edit.2 * 0.5;
                draw(vec![
                    egui::Event::PointerMoved(edit_pos),
                    click(edit_pos, egui::PointerButton::Primary, true),
                ]);
                draw(vec![click(edit_pos, egui::PointerButton::Primary, false)]);
                assert!(matches!(action, Some(TreeAction::Edit(target)) if target == id));
                assert!(
                    screen.contains_rect(menu_rect),
                    "{menu_rect:?} outside {screen:?}"
                );
                assert!(
                    menu_rect.height() <= 168.0,
                    "{menu_rect:?} too tall for a short window"
                );
                assert!(
                    (menu_rect.width() - longest - 46.0).abs() < 1.0,
                    "{menu_rect:?}"
                );
                let trigger = if button == egui::PointerButton::Primary {
                    egui::Rect::from_center_size(anchor, egui::vec2(26.0, 32.0))
                } else {
                    egui::Rect::from_min_max(anchor, anchor)
                };
                assert!(
                    menu_rect.expand(12.0).intersects(trigger),
                    "{menu_rect:?} detached from {trigger:?}"
                );
                assert!(entries.iter().all(|entry| {
                    menu_rect.contains_rect(egui::Rect::from_min_size(entry.1, entry.2))
                }));
            }
        }
    }

    #[test]
    fn search_matches_names_hosts_and_ancestors() {
        let entry = Entry::Folder(Folder {
            default_credential_id: None,
            id: Uuid::new_v4(),
            name: "Produção".into(),
            entries: vec![Entry::Session(Session {
                id: Uuid::new_v4(),
                name: "Banco de Dados".into(),
                credential_id: None,
                named_credential_id: None,
                inherit_credential: false,
                prompt_for_password: false,
                target: SessionTarget::Ssh(SshSettings {
                    connection: ConnectionSettings {
                        host: "DB.Example.test".into(),
                        port: 22,
                        username: Some("admin".into()),
                    },
                    auth: SshAuth::Agent,
                    keepalive_seconds: regulus_core::default_ssh_keepalive(),
                    compression: false,
                    startup_command: None,
                    remote_monitor: false,
                    jump_hosts: Vec::new(),
                    tunnels: Vec::new(),
                }),
            })],
        });

        for query in ["", "produção", "banco", "db.example"] {
            assert!(matches_tree(&entry, query));
        }
        for query in ["admin", "example.com", "staging"] {
            assert!(!matches_tree(&entry, query));
        }
    }
}
