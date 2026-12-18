mod format;
#[cfg(all(feature = "keyring", any(target_os = "linux", target_os = "windows")))]
mod keyring;

use std::{collections::BTreeMap, fs, io, path::PathBuf};

use regulus_core::{Uuid, write_atomic};
use zeroize::Zeroizing;

use crate::format::Kdf;

type Secrets = BTreeMap<Uuid, Zeroizing<String>>;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("erro de acesso ao cofre: {0}")]
    Io(#[from] io::Error),
    #[error("o cofre está bloqueado")]
    Locked,
    #[error("a senha mestra não pode estar vazia")]
    EmptyPassword,
    #[error("senha mestra incorreta ou arquivo do cofre adulterado")]
    Authentication,
    #[error("formato do cofre inválido ou incompatível")]
    InvalidFormat,
    #[error("não foi possível derivar a chave do cofre")]
    KeyDerivation,
    #[error("não foi possível criptografar o cofre")]
    Encryption,
    #[error("não foi possível gerar aleatoriedade no sistema")]
    Random,
}

pub struct Vault {
    path: PathBuf,
    unlocked: Option<Unlocked>,
}

struct Unlocked {
    kdf: Kdf,
    key: Zeroizing<[u8; 32]>,
    secrets: Secrets,
}

impl Vault {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            unlocked: None,
        }
    }

    pub fn exists(&self) -> Result<bool, VaultError> {
        Ok(self.path.try_exists()?)
    }

    pub fn is_unlocked(&self) -> bool {
        self.unlocked.is_some()
    }

    pub fn create(&mut self, password: &str) -> Result<(), VaultError> {
        let (kdf, key) = new_key(password)?;
        let secrets = Secrets::new();
        write_atomic(&self.path, &format::seal(&kdf, &key, &secrets)?, false)?;
        self.unlocked = Some(Unlocked { kdf, key, secrets });
        Ok(())
    }

    pub fn unlock(&mut self, password: &str) -> Result<(), VaultError> {
        let (kdf, key, secrets) = format::open(&fs::read(&self.path)?, password)?;
        self.unlocked = Some(Unlocked { kdf, key, secrets });
        Ok(())
    }

    pub fn lock(&mut self) {
        self.unlocked = None;
    }

    pub fn get_password(&self, id: Uuid) -> Result<Option<&str>, VaultError> {
        let state = self.unlocked.as_ref().ok_or(VaultError::Locked)?;
        Ok(state.secrets.get(&id).map(|secret| secret.as_str()))
    }

    pub fn set_password(
        &mut self,
        id: Uuid,
        password: Zeroizing<String>,
    ) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        let previous = state.secrets.insert(id, password);
        if let Err(error) = state.save(&self.path) {
            state.secrets.remove(&id);
            state.secrets.extend(previous.map(|secret| (id, secret)));
            return Err(error);
        }
        Ok(())
    }

    pub fn remove_password(&mut self, id: Uuid) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        if let Some(previous) = state.secrets.remove(&id)
            && let Err(error) = state.save(&self.path)
        {
            state.secrets.insert(id, previous);
            return Err(error);
        }
        Ok(())
    }

    pub fn change_master_password(&mut self, password: &str) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        let (kdf, key) = new_key(password)?;
        write_atomic(&self.path, &format::seal(&kdf, &key, &state.secrets)?, true)?;
        state.kdf = kdf;
        state.key = key;
        Ok(())
    }
}

impl Unlocked {
    fn save(&self, path: &std::path::Path) -> Result<(), VaultError> {
        write_atomic(
            path,
            &format::seal(&self.kdf, &self.key, &self.secrets)?,
            true,
        )?;
        Ok(())
    }
}

fn new_key(password: &str) -> Result<(Kdf, Zeroizing<[u8; 32]>), VaultError> {
    if password.is_empty() {
        return Err(VaultError::EmptyPassword);
    }
    let kdf = Kdf::new()?;
    let key = kdf.derive(password)?;
    Ok((kdf, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_removes_credentials_after_unlock() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.bin");
        let mut vault = Vault::new(path.clone());
        let id = Uuid::new_v4();

        assert!(!vault.exists().unwrap());
        vault.create("senha mestra").unwrap();
        vault
            .set_password(id, Zeroizing::new("senha da sessão".into()))
            .unwrap();
        assert!(
            !fs::read(&path)
                .unwrap()
                .windows("senha da sessão".len())
                .any(|bytes| bytes == "senha da sessão".as_bytes())
        );
        vault.lock();
        assert!(matches!(vault.get_password(id), Err(VaultError::Locked)));

        let mut vault = Vault::new(path);
        assert!(matches!(
            vault.unlock("outra senha"),
            Err(VaultError::Authentication)
        ));
        assert!(!vault.is_unlocked());
        vault.unlock("senha mestra").unwrap();
        assert_eq!(vault.get_password(id).unwrap(), Some("senha da sessão"));
        vault.remove_password(id).unwrap();
        vault.lock();
        vault.unlock("senha mestra").unwrap();
        assert_eq!(vault.get_password(id).unwrap(), None);
    }

    #[test]
    fn rejects_authentication_when_ciphertext_is_modified() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.bin");
        let mut vault = Vault::new(path.clone());
        vault.create("mestra").unwrap();
        vault.lock();

        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(path, bytes).unwrap();
        assert!(matches!(
            vault.unlock("mestra"),
            Err(VaultError::Authentication)
        ));
    }

    #[test]
    fn changes_master_password_without_losing_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.bin");
        let mut vault = Vault::new(path.clone());
        let id = Uuid::new_v4();
        vault.create("primeira").unwrap();
        vault
            .set_password(id, Zeroizing::new("segredo".into()))
            .unwrap();
        vault.change_master_password("segunda").unwrap();

        let mut vault = Vault::new(path);
        assert!(matches!(
            vault.unlock("primeira"),
            Err(VaultError::Authentication)
        ));
        vault.unlock("segunda").unwrap();
        assert_eq!(vault.get_password(id).unwrap(), Some("segredo"));
    }
}
