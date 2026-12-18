#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum VaultError {
    #[error("o cofre de credenciais ainda não foi implementado")]
    Unavailable,
}

#[derive(Debug, Default)]
pub struct Vault;

impl Vault {
    pub fn get_password(&self, _credential_id: &str) -> Result<Option<String>, VaultError> {
        Err(VaultError::Unavailable)
    }

    pub fn set_password(&self, _credential_id: &str, _password: &str) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_reports_unavailable_for_reads_and_writes() {
        let vault = Vault;
        assert_eq!(vault.get_password("test"), Err(VaultError::Unavailable));
        assert_eq!(
            vault.set_password("test", "example"),
            Err(VaultError::Unavailable)
        );
    }
}
