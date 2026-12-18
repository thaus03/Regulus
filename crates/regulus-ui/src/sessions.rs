use eframe::egui;
use regulus_core::{Entry, SessionTarget, Uuid};

#[derive(Clone, Copy)]
pub enum TreeAction {
    AddSession(Option<Uuid>),
    AddFolder(Option<Uuid>),
    Select(Uuid),
    Connect(Uuid),
    Edit(Uuid),
    Duplicate(Uuid),
    Delete(Uuid),
}

pub fn new_menu(ui: &mut egui::Ui, parent: Option<Uuid>, action: &mut Option<TreeAction>) {
    action_button(ui, "Nova sessão", TreeAction::AddSession(parent), action);
    action_button(ui, "Nova pasta", TreeAction::AddFolder(parent), action);
}

pub fn show_tree(
    ui: &mut egui::Ui,
    entries: &[Entry],
    query: &str,
    selected: Option<Uuid>,
    action: &mut Option<TreeAction>,
) {
    for entry in entries.iter().filter(|entry| matches_tree(entry, query)) {
        let id = entry.id();
        let response = match entry {
            Entry::Folder(folder) => {
                egui::CollapsingHeader::new(&folder.name)
                    .id_salt(id)
                    .default_open(true)
                    .open((!query.is_empty()).then_some(true))
                    .show(ui, |ui| {
                        let child_query = if name_matches(&folder.name, query) {
                            ""
                        } else {
                            query
                        };
                        show_tree(ui, &folder.entries, child_query, selected, action);
                    })
                    .header_response
            }
            Entry::Session(session) => {
                let response = ui
                    .push_id(id, |ui| {
                        ui.selectable_label(selected == Some(id), &session.name)
                    })
                    .inner;
                if response.double_clicked() && matches!(session.target, SessionTarget::Ssh(_)) {
                    *action = Some(TreeAction::Connect(id));
                } else if response.clicked() {
                    *action = Some(TreeAction::Select(id));
                }
                response
            }
        };
        response.context_menu(|ui| {
            if matches!(entry, Entry::Folder(_)) {
                new_menu(ui, Some(id), action);
                ui.separator();
            }
            action_button(ui, "Editar", TreeAction::Edit(id), action);
            action_button(ui, "Duplicar", TreeAction::Duplicate(id), action);
            action_button(ui, "Excluir…", TreeAction::Delete(id), action);
        });
    }
}

fn action_button(
    ui: &mut egui::Ui,
    label: &str,
    item: TreeAction,
    action: &mut Option<TreeAction>,
) {
    if ui.button(label).clicked() {
        *action = Some(item);
        ui.close();
    }
}

pub fn matches_tree(entry: &Entry, query: &str) -> bool {
    match entry {
        Entry::Session(session) => {
            name_matches(&session.name, query)
                || name_matches(&session.target.connection().host, query)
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

pub fn credentials(entries: &[Entry], ids: &mut std::collections::BTreeSet<Uuid>) {
    for entry in entries {
        match entry {
            Entry::Folder(folder) => credentials(&folder.entries, ids),
            Entry::Session(session) => ids.extend(session.credential_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regulus_core::{ConnectionSettings, Folder, Session, SessionTarget, SshAuth, SshSettings};

    #[test]
    fn search_matches_names_hosts_and_ancestors() {
        let entry = Entry::Folder(Folder {
            id: Uuid::new_v4(),
            name: "Produção".into(),
            entries: vec![Entry::Session(Session {
                id: Uuid::new_v4(),
                name: "Banco de Dados".into(),
                credential_id: None,
                target: SessionTarget::Ssh(SshSettings {
                    connection: ConnectionSettings {
                        host: "DB.Example.test".into(),
                        port: 22,
                        username: Some("admin".into()),
                    },
                    auth: SshAuth::Agent,
                    keepalive_seconds: regulus_core::default_ssh_keepalive(),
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
