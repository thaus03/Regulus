use serde::{Deserialize, Serialize};

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub sessions: Vec<Session>,
}

impl Config {
    pub fn from_toml(input: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(input)
    }

    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    pub target: SessionTarget,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "lowercase")]
pub enum SessionTarget {
    Ssh(ConnectionSettings),
    Rdp(ConnectionSettings),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionSettings {
    pub host: String,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_toml_has_no_sessions() {
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn ssh_and_rdp_sessions_round_trip() {
        let config = Config::from_toml(
            r#"
[[sessions]]
name = "Servidor"
credential_id = "ops"

[sessions.target]
protocol = "ssh"
host = "ssh.example.test"
port = 22
username = "admin"

[[sessions]]
name = "Desktop"

[sessions.target]
protocol = "rdp"
host = "rdp.example.test"
port = 3389
"#,
        )
        .unwrap();

        assert_eq!(
            config.sessions,
            [
                Session {
                    name: "Servidor".into(),
                    credential_id: Some("ops".into()),
                    target: SessionTarget::Ssh(ConnectionSettings {
                        host: "ssh.example.test".into(),
                        port: 22,
                        username: Some("admin".into()),
                    }),
                },
                Session {
                    name: "Desktop".into(),
                    credential_id: None,
                    target: SessionTarget::Rdp(ConnectionSettings {
                        host: "rdp.example.test".into(),
                        port: 3389,
                        username: None,
                    }),
                },
            ]
        );

        let encoded = config.to_toml().unwrap();
        assert_eq!(Config::from_toml(&encoded).unwrap(), config);
    }
}
