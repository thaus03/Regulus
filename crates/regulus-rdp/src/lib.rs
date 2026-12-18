use regulus_core::ConnectionSettings;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RdpError {
    #[error("o backend RDP ainda não foi implementado")]
    Unavailable,
}

#[derive(Debug, Default)]
pub struct RdpClient;

impl RdpClient {
    pub fn connect(&self, _settings: &ConnectionSettings) -> Result<(), RdpError> {
        Err(RdpError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_reports_unavailable() {
        let settings = ConnectionSettings {
            host: "rdp.example.test".into(),
            port: 3389,
            username: None,
        };

        assert_eq!(RdpClient.connect(&settings), Err(RdpError::Unavailable));
    }
}
