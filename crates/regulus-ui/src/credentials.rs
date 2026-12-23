use std::{fs::File, io::Read};

use eframe::egui;
use regulus_core::{Entry, Session, SessionTarget, SshAuth, Uuid};
use regulus_vault::{CredentialSecret, NamedCredential, Vault};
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

pub const RDP_KEY_ERROR: &str =
    "Esta credencial contém uma chave SSH. O RDP exige uma credencial de senha.";

pub fn rdp_credential(vault: Option<&Vault>, id: Uuid) -> Result<&NamedCredential, String> {
    let credential = lookup(vault, id)?;
    if matches!(credential.secret, CredentialSecret::Password(_)) {
        Ok(credential)
    } else {
        Err(RDP_KEY_ERROR.into())
    }
}

pub fn lookup_for(vault: Option<&Vault>, id: Uuid, rdp: bool) -> Result<&NamedCredential, String> {
    if rdp {
        rdp_credential(vault, id)
    } else {
        lookup(vault, id)
    }
}

pub fn inherited(entries: &[Entry], parent: Option<Uuid>) -> Result<(Uuid, String), String> {
    fn visit(
        entries: &[Entry],
        parent: Uuid,
        prefix: &str,
        inherited: Option<(Uuid, String)>,
    ) -> Option<Option<(Uuid, String)>> {
        for entry in entries {
            if let Entry::Folder(folder) = entry {
                let path = if prefix.is_empty() {
                    folder.name.clone()
                } else {
                    format!("{prefix} / {}", folder.name)
                };
                let effective = folder
                    .default_credential_id
                    .map(|id| (id, path.clone()))
                    .or_else(|| inherited.clone());
                if folder.id == parent {
                    return Some(effective);
                }
                if let Some(found) = visit(&folder.entries, parent, &path, effective) {
                    return Some(found);
                }
            }
        }
        None
    }
    parent
        .and_then(|parent| visit(entries, parent, "", None))
        .flatten()
        .ok_or_else(|| {
            "Nenhuma credencial padrão foi definida nesta pasta ou nas pastas superiores.".into()
        })
}

pub fn reference(
    session: &Session,
    entries: &[Entry],
) -> Result<Option<(Uuid, Option<String>)>, String> {
    if session.inherit_credential {
        let parent =
            crate::sessions::locate(entries, session.id, None).and_then(|(parent, _)| parent);
        inherited(entries, parent).map(|(id, path)| Some((id, Some(path))))
    } else {
        Ok(session.named_credential_id.map(|id| (id, None)))
    }
}

pub fn session_origin(vault: Option<&Vault>, session: &Session, entries: &[Entry]) -> String {
    match reference(session, entries) {
        Ok(Some((id, Some(path)))) => inherited_label(vault, id, &path),
        Ok(reference) => origin(vault, reference.map(|(id, _)| id)),
        Err(error) => error,
    }
}

pub fn inherited_label(vault: Option<&Vault>, id: Uuid, path: &str) -> String {
    match lookup(vault, id) {
        Ok(credential) => format!("Herdada de: {path} → {}", credential.name),
        Err(error) => format!("Herdada de: {path} — {error}"),
    }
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
    fn visit(
        entries: &[Entry],
        id: Uuid,
        prefix: &str,
        inherited: Option<Uuid>,
        used: &mut Vec<String>,
    ) {
        for entry in entries {
            match entry {
                Entry::Session(session) if uses(session, inherited, id) => {
                    used.push(format!("{prefix}{}", session.name));
                }
                Entry::Folder(folder) => {
                    let path = format!("{prefix}{}", folder.name);
                    if folder.default_credential_id == Some(id) {
                        used.push(format!("{path} (pasta)"));
                    }
                    visit(
                        &folder.entries,
                        id,
                        &format!("{path} / "),
                        folder.default_credential_id.or(inherited),
                        used,
                    );
                }
                _ => {}
            }
        }
    }
    let mut used = Vec::new();
    visit(entries, id, "", None, &mut used);
    used
}

pub fn detach(entries: &mut [Entry], id: Uuid, credential: &NamedCredential) {
    detach_from(entries, id, credential, None);
}

fn uses(session: &Session, inherited: Option<Uuid>, id: Uuid) -> bool {
    if matches!(session.target, SessionTarget::Wsl(_)) {
        false
    } else if session.inherit_credential {
        inherited == Some(id)
    } else {
        session.named_credential_id == Some(id)
    }
}

fn detach_from(
    entries: &mut [Entry],
    id: Uuid,
    credential: &NamedCredential,
    inherited: Option<Uuid>,
) {
    for entry in entries {
        match entry {
            Entry::Session(session) if uses(session, inherited, id) => {
                session.named_credential_id = None;
                session.inherit_credential = false;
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
                    SessionTarget::Wsl(_) => {}
                }
            }
            Entry::Folder(folder) => {
                let effective = folder.default_credential_id.or(inherited);
                if folder.default_credential_id == Some(id) {
                    folder.default_credential_id = None;
                }
                detach_from(&mut folder.entries, id, credential, effective);
            }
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
    ssh_key: bool,
    key_path: String,
    passphrase: Zeroizing<String>,
}

impl Draft {
    fn secret(&self, previous: Option<&NamedCredential>) -> Result<CredentialSecret, String> {
        if self.ssh_key && !self.key_path.trim().is_empty() {
            const MAX_KEY_SIZE: usize = 64 * 1024;
            let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_KEY_SIZE + 1));
            File::open(self.key_path.trim())
                .and_then(|file| file.take((MAX_KEY_SIZE + 1) as u64).read_to_end(&mut bytes))
                .map_err(|_| "Não foi possível ler o arquivo de chave privada SSH.")?;
            if bytes.len() > MAX_KEY_SIZE {
                return Err("Arquivo de chave privada SSH grande demais.".into());
            }
            let private_key = std::str::from_utf8(&bytes)
                .map_err(|_| "Formato de chave privada SSH inválido.")?;
            let key = regulus_ssh::SharedKey {
                private_key: Zeroizing::new(private_key.to_owned()),
                passphrase: (!self.passphrase.is_empty()).then(|| self.passphrase.clone()),
            };
            key.validate().map_err(|error| error.to_string())?;
            return Ok(CredentialSecret::SshKey {
                private_key: key.private_key,
                passphrase: key.passphrase,
            });
        }
        if !self.ssh_key && !self.password.is_empty() {
            return Ok(CredentialSecret::Password(self.password.clone()));
        }
        previous
            .map(|credential| credential.secret.clone())
            .ok_or_else(|| "Informe o segredo da credencial.".into())
    }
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
                                        format!("{} · {} · {} · {count}", credential.name, credential.username, credential.secret.kind()));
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
                                    if matches!(credential.secret, CredentialSecret::Password(_)) {
                                        ui.label(format!("Domínio RDP: {}", credential.domain.as_deref().unwrap_or("—")));
                                    } else {
                                        ui.label("Tipo: chave SSH");
                                    }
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
                                    ssh_key: matches!(credential.secret, CredentialSecret::SshKey { .. }),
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
                    let previous = draft.id.and_then(|id| credentials.get(&id));
                    if previous.is_none() {
                        ui.label("Tipo");
                        egui::ComboBox::from_id_salt("credential-kind")
                            .selected_text(if draft.ssh_key { "Chave SSH" } else { "Senha" })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut draft.ssh_key, false, "Senha");
                                ui.selectable_value(&mut draft.ssh_key, true, "Chave SSH");
                            });
                    }
                    if draft.ssh_key {
                        ui.label("Arquivo de chave privada SSH");
                        ui.text_edit_singleline(&mut draft.key_path);
                        ui.weak(if previous.is_some() { "Deixe o caminho em branco para manter a chave e a passphrase atuais." } else { "O Regulus lê o arquivo e guarda a chave apenas no cofre." });
                        ui.add_enabled_ui(!draft.key_path.trim().is_empty(), |ui| {
                            ui.label("Passphrase da chave (opcional)");
                            password_field(ui, &mut draft.passphrase, "");
                        });
                    } else {
                        ui.label("Domínio RDP (opcional)");
                        ui.text_edit_singleline(&mut draft.domain);
                        ui.label("Senha");
                        password_field(ui, &mut draft.password, if previous.is_some() {
                            "Em branco para manter"
                        } else { "Informe uma senha" });
                    }
                    let valid = !draft.name.trim().is_empty() && !draft.username.trim().is_empty()
                        && (previous.is_some() || if draft.ssh_key { !draft.key_path.trim().is_empty() } else { !draft.password.is_empty() });
                    ui.separator();
                    let cancel = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(valid, design::primary(ui, "Salvar")).clicked() {
                            let id = draft.id.unwrap_or_else(Uuid::new_v4);
                            self.selected = Some(id);
                            match draft.secret(previous) {
                                Ok(secret) => action = Some(Action::Save(id, NamedCredential {
                                    name: draft.name.trim().into(), username: draft.username.trim().into(),
                                    domain: (!draft.ssh_key && !draft.domain.trim().is_empty()).then(|| draft.domain.trim().into()),
                                    secret,
                                })),
                                Err(error) => self.error = Some(error),
                            }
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
                        ui.label(format!("«{}» está em uso.", credential.name));
                        ui.label("Remova os vínculos ou permita a exclusão em Configurações → Segurança.");
                    } else {
                        ui.heading(format!("Excluir {}?", credential.name));
                        if !hosts.is_empty() {
                            ui.label("O padrão das pastas listadas será removido. Os hosts listados passarão a pedir a senha ao conectar.");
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
        ui.weak("Nenhum host ou pasta vinculada.");
    }
    for host in hosts {
        ui.label(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regulus_core::{ConnectionSettings, Folder, RdpSettings};

    #[test]
    fn nearest_folder_wins_and_deletion_does_not_switch_affected_hosts_to_its_parent() {
        let parent_id = Uuid::new_v4();
        let folder_id = Uuid::new_v4();
        let parent_default = Uuid::new_v4();
        let child_default = Uuid::new_v4();
        let host = Session {
            id: Uuid::new_v4(),
            name: "Web 01".into(),
            named_credential_id: None,
            inherit_credential: true,
            credential_id: None,
            prompt_for_password: false,
            target: SessionTarget::Rdp(RdpSettings {
                connection: ConnectionSettings {
                    host: "web.example".into(),
                    port: 3389,
                    username: None,
                },
                domain: None,
            }),
        };
        let mut entries = vec![Entry::Folder(Folder {
            id: parent_id,
            name: "Produção".into(),
            default_credential_id: Some(parent_default),
            entries: vec![Entry::Folder(Folder {
                id: folder_id,
                name: "Web".into(),
                default_credential_id: Some(child_default),
                entries: vec![Entry::Session(host.clone())],
            })],
        })];
        assert_eq!(
            reference(&host, &entries).unwrap(),
            Some((child_default, Some("Produção / Web".into())))
        );
        assert_eq!(
            used_by(&entries, child_default),
            ["Produção / Web (pasta)", "Produção / Web / Web 01"]
        );
        assert_eq!(used_by(&entries, parent_default), ["Produção (pasta)"]);
        detach(
            &mut entries,
            child_default,
            &NamedCredential {
                name: "web".into(),
                username: "user".into(),
                domain: None,
                secret: regulus_vault::CredentialSecret::Password(Zeroizing::new(
                    "not-a-real-secret".into(),
                )),
            },
        );
        assert_eq!(
            inherited(&entries, Some(folder_id)).unwrap(),
            (parent_default, "Produção".into())
        );
        let Some((_, Entry::Session(detached))) = crate::sessions::locate(&entries, host.id, None)
        else {
            panic!("missing host")
        };
        assert!(!detached.inherit_credential);
        assert!(detached.prompt_for_password);
        assert_eq!(reference(detached, &entries).unwrap(), None);
    }
}
