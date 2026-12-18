use regulus_core::ConnectionSettings;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SshError {
    #[error("o backend SSH ainda não foi implementado")]
    Unavailable,
}

#[derive(Debug, Default)]
pub struct SshClient;

impl SshClient {
    pub fn connect(&self, _settings: &ConnectionSettings) -> Result<(), SshError> {
        Err(SshError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_reports_unavailable() {
        let settings = ConnectionSettings {
            host: "ssh.example.test".into(),
            port: 22,
            username: None,
        };

        assert_eq!(SshClient.connect(&settings), Err(SshError::Unavailable));
    }
}
