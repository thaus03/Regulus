mod format;
#[cfg(all(feature = "keyring", any(target_os = "linux", target_os = "windows")))]
mod keyring;

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use regulus_core::{Uuid, write_atomic};
use zeroize::Zeroizing;

use crate::format::Kdf;

type Secrets = BTreeMap<Uuid, Zeroizing<String>>;

pub struct NamedCredential {
    pub name: String,
    pub username: String,
    pub domain: Option<String>,
    pub secret: CredentialSecret,
}

#[derive(Clone)]
pub enum CredentialSecret {
    Password(Zeroizing<String>),
    SshKey {
        private_key: Zeroizing<String>,
        passphrase: Option<Zeroizing<String>>,
    },
}

impl CredentialSecret {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Password(_) => "senha",
            Self::SshKey { .. } => "chave SSH",
        }
    }
}

#[derive(Default)]
struct Contents {
    private: Secrets,
    named: BTreeMap<Uuid, NamedCredential>,
}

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
    contents: Contents,
    version: u8,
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
        let contents = Contents::default();
        let version = format::V2;
        write_atomic(
            &self.path,
            &format::seal(&kdf, &key, &contents, version)?,
            false,
        )?;
        self.unlocked = Some(Unlocked {
            kdf,
            key,
            contents,
            version,
        });
        Ok(())
    }

    pub fn unlock(&mut self, password: &str) -> Result<(), VaultError> {
        self.unlocked = Some(format::open(&fs::read(&self.path)?, password)?);
        Ok(())
    }

    pub fn lock(&mut self) {
        self.unlocked = None;
    }

    pub fn get_password(&self, id: Uuid) -> Result<Option<&str>, VaultError> {
        let state = self.unlocked.as_ref().ok_or(VaultError::Locked)?;
        Ok(state
            .contents
            .private
            .get(&id)
            .map(|secret| secret.as_str()))
    }

    pub fn set_password(
        &mut self,
        id: Uuid,
        password: Zeroizing<String>,
    ) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        let previous = state.contents.private.insert(id, password);
        if let Err(error) = state.save(&self.path, state.version) {
            state.contents.private.remove(&id);
            state
                .contents
                .private
                .extend(previous.map(|secret| (id, secret)));
            return Err(error);
        }
        Ok(())
    }

    pub fn remove_password(&mut self, id: Uuid) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        if let Some(previous) = state.contents.private.remove(&id)
            && let Err(error) = state.save(&self.path, state.version)
        {
            state.contents.private.insert(id, previous);
            return Err(error);
        }
        Ok(())
    }

    pub fn change_master_password(&mut self, password: &str) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        let (kdf, key) = new_key(password)?;
        write_atomic(
            &self.path,
            &format::seal(&kdf, &key, &state.contents, state.version)?,
            true,
        )?;
        state.kdf = kdf;
        state.key = key;
        Ok(())
    }

    pub fn named_credentials(&self) -> Result<&BTreeMap<Uuid, NamedCredential>, VaultError> {
        let state = self.unlocked.as_ref().ok_or(VaultError::Locked)?;
        Ok(&state.contents.named)
    }

    pub fn set_named_credential(
        &mut self,
        id: Uuid,
        credential: NamedCredential,
    ) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        if matches!(credential.secret, CredentialSecret::SshKey { .. })
            && credential.domain.is_some()
        {
            return Err(VaultError::InvalidFormat);
        }
        let version = if matches!(credential.secret, CredentialSecret::SshKey { .. }) {
            format::V3
        } else {
            state.version.max(format::V2)
        };
        let previous = state.contents.named.insert(id, credential);
        if let Err(error) = state.save(&self.path, version) {
            state.contents.named.remove(&id);
            state
                .contents
                .named
                .extend(previous.map(|credential| (id, credential)));
            return Err(error);
        }
        Ok(())
    }

    pub fn remove_named_credential(&mut self, id: Uuid) -> Result<(), VaultError> {
        let state = self.unlocked.as_mut().ok_or(VaultError::Locked)?;
        if let Some(credential) = state.contents.named.remove(&id)
            && let Err(error) = state.save(&self.path, state.version.max(format::V2))
        {
            state.contents.named.insert(id, credential);
            return Err(error);
        }
        Ok(())
    }
}

impl Unlocked {
    fn save(&mut self, path: &Path, version: u8) -> Result<(), VaultError> {
        let sealed = format::seal(&self.kdf, &self.key, &self.contents, version)?;
        if self.version == format::V1 && version != format::V1 {
            backup_v1(path, &fs::read(path)?)?;
        }
        write_atomic(path, &sealed, true)?;
        self.version = version;
        Ok(())
    }
}

fn backup_v1(path: &Path, original: &[u8]) -> io::Result<()> {
    for index in 0u64.. {
        let extension = if index == 0 {
            "v1.bak".into()
        } else {
            format!("v1.{index}.bak")
        };
        let backup = path.with_extension(extension);
        match write_atomic(&backup, original, false) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if fs::read(backup)? == original {
                    return Ok(());
                }
            }
            result => return result,
        }
    }
    unreachable!()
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

    fn named() -> NamedCredential {
        NamedCredential {
            name: "Produção".into(),
            username: "root".into(),
            domain: Some("EXAMPLE".into()),
            secret: CredentialSecret::Password(Zeroizing::new("named secret".into())),
        }
    }

    #[test]
    fn shared_key_upgrades_v2_and_keeps_both_credential_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let mut vault = Vault::new(path.clone());
        vault.create("master").unwrap();
        let password_id = Uuid::new_v4();
        let key_id = Uuid::new_v4();
        vault.set_named_credential(password_id, named()).unwrap();
        assert_eq!(fs::read(&path).unwrap()[8], format::V2);
        vault
            .set_named_credential(
                key_id,
                NamedCredential {
                    domain: None,
                    secret: CredentialSecret::SshKey {
                        private_key: Zeroizing::new("test-only serialized key".into()),
                        passphrase: Some(Zeroizing::new("test-only passphrase".into())),
                    },
                    ..named()
                },
            )
            .unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes[8], format::V3);
        assert!(!bytes.windows(10).any(|window| window == b"test-only "));
        vault.set_named_credential(password_id, named()).unwrap();
        vault.lock();
        vault.unlock("master").unwrap();
        let credentials = vault.named_credentials().unwrap();
        assert!(
            matches!(&credentials[&password_id].secret, CredentialSecret::Password(value) if value.as_str() == "named secret")
        );
        assert!(
            matches!(&credentials[&key_id].secret, CredentialSecret::SshKey { private_key, passphrase: Some(passphrase) } if private_key.as_str() == "test-only serialized key" && passphrase.as_str() == "test-only passphrase")
        );
    }

    #[test]
    fn migrates_v1_only_on_first_named_write_and_preserves_encrypted_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let backup = path.with_extension("v1.bak");
        let id = Uuid::new_v4();
        let (kdf, key) = new_key("master").unwrap();
        let mut contents = Contents::default();
        contents
            .private
            .insert(id, Zeroizing::new("private".into()));
        let original = format::seal(&kdf, &key, &contents, format::V1).unwrap();
        fs::write(&path, &original).unwrap();
        let mut vault = Vault::new(path.clone());
        vault.unlock("master").unwrap();
        assert!(vault.named_credentials().unwrap().is_empty());
        assert!(!backup.exists());

        fs::create_dir(&backup).unwrap();
        assert!(vault.set_named_credential(id, named()).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(vault.named_credentials().unwrap().is_empty());
        fs::remove_dir(&backup).unwrap();

        vault.set_named_credential(id, named()).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), original);
        vault.change_master_password("new master").unwrap();
        vault.lock();
        vault.unlock("new master").unwrap();
        assert_eq!(vault.get_password(id).unwrap(), Some("private"));
        let credentials = vault.named_credentials().unwrap();
        assert_eq!(credentials[&id].domain.as_deref(), Some("EXAMPLE"));
        assert!(
            matches!(&credentials[&id].secret, CredentialSecret::Password(value) if value.as_str() == "named secret")
        );
        vault.remove_password(id).unwrap();
        assert!(vault.named_credentials().unwrap().contains_key(&id));
        vault.remove_named_credential(id).unwrap();
        assert_eq!(fs::read(backup).unwrap(), original);
    }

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
    fn reconversion_after_rollback_and_password_change_keeps_both_v1_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.bin");
        let (kdf, key) = new_key("master").unwrap();
        let first = format::seal(&kdf, &key, &Contents::default(), format::V1).unwrap();
        fs::write(&path, &first).unwrap();
        let mut vault = Vault::new(path.clone());
        vault.unlock("master").unwrap();
        vault.set_named_credential(Uuid::new_v4(), named()).unwrap();
        vault.lock();
        fs::copy(path.with_extension("v1.bak"), &path).unwrap();
        vault.unlock("master").unwrap();
        vault.change_master_password("new master").unwrap();
        let second = fs::read(&path).unwrap();
        assert_ne!(first, second);
        vault.set_named_credential(Uuid::new_v4(), named()).unwrap();
        assert_eq!(fs::read(path.with_extension("v1.bak")).unwrap(), first);
        assert_eq!(fs::read(path.with_extension("v1.1.bak")).unwrap(), second);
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
