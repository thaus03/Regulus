use eframe::egui;
use regulus_vault::Vault;
use zeroize::Zeroizing;

use crate::secret_input::password_field;

#[derive(Default)]
pub struct VaultDialog {
    password: Zeroizing<String>,
    confirm: Zeroizing<String>,
    error: Option<String>,
    change_password: bool,
    #[cfg(all(feature = "keyring", any(target_os = "linux", target_os = "windows")))]
    remember: bool,
}

impl VaultDialog {
    pub fn change_password() -> Self {
        Self {
            change_password: true,
            ..Self::default()
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        vault: &mut Vault,
        notice: &mut Option<String>,
        portable: bool,
    ) -> bool {
        let exists = vault.exists();
        let modal = egui::Modal::new(egui::Id::new("vault")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            let Ok(exists) = exists else {
                ui.label(exists.unwrap_err().to_string());
                return ui.button("Fechar").clicked();
            };
            let (title, submit) = if self.change_password {
                ("Trocar senha mestra", "Alterar")
            } else if exists {
                ("Desbloquear cofre", "Desbloquear")
            } else {
                ("Criar cofre", "Criar")
            };
            let confirm = self.change_password || !exists;
            ui.heading(title);
            ui.label(if self.change_password { "Nova senha mestra" } else { "Senha mestra" });
            password_field(ui, &mut self.password, "");
            if confirm {
                ui.label("Confirme a senha mestra");
                password_field(ui, &mut self.confirm, "");
            }
            #[cfg(all(feature = "keyring", any(target_os = "linux", target_os = "windows")))]
            if !portable {
                ui.checkbox(&mut self.remember, "Lembrar no cofre do sistema");
            }
            if portable {
                ui.weak("No modo portátil, a senha mestra não é lembrada no cofre do sistema.");
            }

            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            let submitted = ui.horizontal(|ui| {
                let accept = ui.button(submit).clicked();
                (accept, ui.button("Agora não").clicked())
            }).inner;
            if submitted.1 {
                return true;
            }
            #[cfg(all(feature = "keyring", any(target_os = "linux", target_os = "windows")))]
            if !portable && exists && !self.change_password && ui.button("Usar senha lembrada").clicked() {
                match vault.remembered_master_password() {
                    Ok(Some(password)) => match vault.unlock(&password) {
                        Ok(()) => return true,
                        Err(error) => self.error = Some(error.to_string()),
                    },
                    Ok(None) => self.error = Some("Não há senha lembrada.".into()),
                    Err(error) => self.error = Some(error.to_string()),
                }
            }
            if !submitted.0 {
                return false;
            }
            if self.password.is_empty() || (confirm && *self.password != *self.confirm) {
                self.error = Some(if self.password.is_empty() {
                    "Preencha a senha mestra.".into()
                } else {
                    "As senhas não coincidem.".into()
                });
                return false;
            }

            let outcome = if self.change_password {
                vault.change_master_password(&self.password)
            } else if exists {
                vault.unlock(&self.password)
            } else {
                vault.create(&self.password)
            };
            if let Err(error) = outcome {
                self.error = Some(error.to_string());
                return false;
            }

            *notice = None;
            #[cfg(all(feature = "keyring", any(target_os = "linux", target_os = "windows")))]
            if !portable {
                let keyring_result = if self.remember {
                    vault.remember_master_password(&self.password)
                } else if self.change_password {
                    vault.forget_master_password()
                } else {
                    Ok(())
                };
                if let Err(error) = keyring_result {
                    *notice = Some(format!("O cofre foi aberto, mas não foi possível atualizar o cofre do sistema: {error}"));
                }
            }
            true
        });
        modal.inner || modal.should_close()
    }
}
