use eframe::egui;
use regulus_core::{Entry, SessionTarget, SshAuth, Uuid};
use regulus_vault::{NamedCredential, Vault};
use zeroize::Zeroizing;

use crate::{design, secret_input::password_field};

pub fn lookup(vault: Option<&Vault>, id: Uuid) -> Result<&NamedCredential, String> {
    vault
        .filter(|vault| vault.is_unlocked())
        .ok_or("Desbloqueie o cofre para usar a credencial.")?
        .named_credentials()
        .map_err(|error| error.to_string())?
        .get(&id)
        .ok_or_else(|| "Credencial indisponível. Escolha outra no editor do host.".into())
}

pub fn origin(vault: Option<&Vault>, id: Option<Uuid>) -> String {
    match id {
        None => "Autenticação própria".into(),
        Some(id) => match lookup(vault, id) {
            Ok(credential) => format!("Credencial do cofre: {}", credential.name),
            Err(error) => error,
        },
    }
}

pub fn used_by(entries: &[Entry], id: Uuid) -> Vec<String> {
    fn visit(entries: &[Entry], id: Uuid, prefix: &str, used: &mut Vec<String>) {
        for entry in entries {
            match entry {
                Entry::Session(session) if session.named_credential_id == Some(id) => {
                    used.push(format!("{prefix}{}", session.name));
                }
                Entry::Folder(folder) => visit(
                    &folder.entries,
                    id,
                    &format!("{prefix}{} / ", folder.name),
                    used,
                ),
                _ => {}
            }
        }
    }
    let mut used = Vec::new();
    visit(entries, id, "", &mut used);
    used
}

pub fn detach(entries: &mut [Entry], id: Uuid, credential: &NamedCredential) {
    for entry in entries {
        match entry {
            Entry::Session(session) if session.named_credential_id == Some(id) => {
                session.named_credential_id = None;
                session.prompt_for_password = true;
                match &mut session.target {
                    SessionTarget::Ssh(settings) => {
                        settings.auth = SshAuth::Password;
                        settings.connection.username = Some(credential.username.clone());
                    }
                    SessionTarget::Rdp(settings) => {
                        settings.connection.username = Some(credential.username.clone());
                        if settings.domain.is_none() {
                            settings.domain.clone_from(&credential.domain);
                        }
                    }
                }
            }
            Entry::Folder(folder) => detach(&mut folder.entries, id, credential),
            _ => {}
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    selected: Option<Uuid>,
    page: Page,
    error: Option<String>,
}

#[derive(Default)]
enum Page {
    #[default]
    List,
    Edit(Draft),
    Delete(Uuid),
}

#[derive(Default)]
struct Draft {
    id: Option<Uuid>,
    name: String,
    username: String,
    domain: String,
    password: Zeroizing<String>,
}

pub enum Action {
    Close,
    Save(Uuid, NamedCredential),
    Delete(Uuid),
}

impl Catalog {
    pub fn finish(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.error = None;
                self.page = Page::List;
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        vault: &Vault,
        entries: &[Entry],
        allow_delete_used: bool,
    ) -> Option<Action> {
        let credentials = vault.named_credentials().ok()?;
        let compact = !matches!(self.page, Page::List);
        let modal = design::modal(ctx, egui::Id::new("named-credentials")).show(ctx, |ui| {
            let width = if compact { 412.0 } else { 680.0 };
            ui.set_width((ctx.content_rect().width().min(width) - 32.0).max(120.0));
            let mut action = None;
            match &mut self.page {
                Page::List => {
                    if design::dialog_heading(ui, design::icons::VAULT, "Credenciais", "COFRE") {
                        return Some(Action::Close);
                    }
                    ui.separator();
                    let selected = self.selected.filter(|id| credentials.contains_key(id));
                    self.selected = selected.or_else(|| credentials.keys().next().copied());
                    let height = (ctx.content_rect().height() - 180.0).clamp(100.0, 320.0);
                    ui.columns(2, |cols| {
                        egui::ScrollArea::vertical().id_salt("catalog-list").max_height(height)
                            .show(&mut cols[0], |ui| {
                                ui.strong("Nome · Usuário · Tipo · Usos");
                                for (&id, credential) in credentials {
                                    let count = used_by(entries, id).len();
                                    ui.selectable_value(&mut self.selected, Some(id),
                                        format!("{} · {} · Senha · {count}", credential.name, credential.username));
                                }
                                if credentials.is_empty() {
                                    ui.weak("Nenhuma credencial cadastrada.");
                                }
                            });
                        egui::ScrollArea::vertical().id_salt("catalog-details").max_height(height)
                            .show(&mut cols[1], |ui| {
                                if let Some(id) = self.selected {
                                    let credential = &credentials[&id];
                                    ui.heading(&credential.name);
                                    ui.label(format!("Usuário: {}", credential.username));
                                    ui.label(format!("Domínio RDP: {}", credential.domain.as_deref().unwrap_or("—")));
                                    ui.separator();
                                    ui.strong("Usada por");
                                    show_hosts(ui, &used_by(entries, id));
                                }
                            });
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.add(design::primary(ui, "Nova")).clicked() {
                            self.page = Page::Edit(Draft::default());
                        }
                        if let Some(id) = self.selected {
                            if ui.button("Editar").clicked() {
                                let credential = &credentials[&id];
                                self.page = Page::Edit(Draft {
                                    id: Some(id),
                                    name: credential.name.clone(),
                                    username: credential.username.clone(),
                                    domain: credential.domain.clone().unwrap_or_default(),
                                    ..Draft::default()
                                });
                            }
                            if ui.button("Excluir").clicked() {
                                self.page = Page::Delete(id);
                            }
                        }
                    });
                }
                Page::Edit(draft) => {
                    ui.heading(if draft.id.is_some() { "Editar credencial" } else { "Nova credencial" });
                    ui.spacing_mut().text_edit_width = f32::INFINITY;
                    ui.label("Nome");
                    ui.text_edit_singleline(&mut draft.name);
                    ui.label("Usuário");
                    ui.text_edit_singleline(&mut draft.username);
                    ui.label("Domínio RDP (opcional)");
                    ui.text_edit_singleline(&mut draft.domain);
                    ui.label("Senha");
                    let previous = draft.id.and_then(|id| credentials.get(&id));
                    password_field(ui, &mut draft.password, if previous.is_some() {
                        "Em branco para manter"
                    } else { "Informe uma senha" });
                    let valid = !draft.name.trim().is_empty() && !draft.username.trim().is_empty()
                        && (previous.is_some() || !draft.password.is_empty());
                    ui.separator();
                    let cancel = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(valid, design::primary(ui, "Salvar")).clicked() {
                            let id = draft.id.unwrap_or_else(Uuid::new_v4);
                            self.selected = Some(id);
                            action = Some(Action::Save(id, NamedCredential {
                                name: draft.name.trim().into(), username: draft.username.trim().into(),
                                domain: (!draft.domain.trim().is_empty()).then(|| draft.domain.trim().into()),
                                password: if draft.password.is_empty() {
                                    previous.unwrap().password.clone()
                                } else { draft.password.clone() },
                            }));
                        }
                        ui.button("Cancelar").clicked()
                    }).inner;
                    if cancel {
                        self.page = Page::List;
                        self.error = None;
                    }
                }
                Page::Delete(id) => {
                    let Some(credential) = credentials.get(id) else {
                        self.page = Page::List;
                        return None;
                    };
                    let id = *id;
                    let hosts = used_by(entries, id);
                    let blocked = !hosts.is_empty() && !allow_delete_used;
                    if blocked {
                        ui.heading("Credencial em uso");
                        ui.label(format!("«{}» está em uso por {} host(s).", credential.name, hosts.len()));
                        ui.label("Remova os vínculos ou permita a exclusão em Configurações → Segurança.");
                    } else {
                        ui.heading(format!("Excluir {}?", credential.name));
                        if !hosts.is_empty() {
                            ui.label(format!("Em uso por {} host(s). Eles passarão a pedir a senha ao conectar.", hosts.len()));
                        }
                    }
                    if !hosts.is_empty() {
                        egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| show_hosts(ui, &hosts));
                    }
                    ui.separator();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if hosts.is_empty() { "Excluir" } else { "Excluir mesmo assim" };
                        if !blocked && ui.button(egui::RichText::new(label).color(ui.visuals().error_fg_color)).clicked() {
                            action = Some(Action::Delete(id));
                        }
                        if ui.button(if blocked { "Fechar" } else { "Cancelar" }).clicked() {
                            self.page = Page::List;
                            self.error = None;
                        }
                    });
                }
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            action
        });
        if modal.should_close() {
            if compact {
                self.page = Page::List;
                self.error = None;
            } else {
                return Some(Action::Close);
            }
        }
        modal.inner
    }
}

fn show_hosts(ui: &mut egui::Ui, hosts: &[String]) {
    if hosts.is_empty() {
        ui.weak("Nenhum host vinculado.");
    }
    for host in hosts {
        ui.label(host);
    }
}
