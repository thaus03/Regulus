use zeroize::Zeroizing;

use crate::Vault;

impl Vault {
    fn keyring_entry(&self) -> Result<keyring::Entry, keyring::Error> {
        keyring::Entry::new("Regulus", &self.path.to_string_lossy())
    }

    pub fn remember_master_password(&self, password: &str) -> Result<(), keyring::Error> {
        self.keyring_entry()?.set_password(password)
    }

    pub fn remembered_master_password(&self) -> Result<Option<Zeroizing<String>>, keyring::Error> {
        match self.keyring_entry()?.get_password() {
            Ok(password) => Ok(Some(Zeroizing::new(password))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn forget_master_password(&self) -> Result<(), keyring::Error> {
        match self.keyring_entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        }
    }
}
