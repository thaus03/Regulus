use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Config {
    pub fn from_toml(input: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(input)
    }

    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Entry {
    Folder(Folder),
    Session(Session),
}

impl Entry {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Folder(folder) => folder.id,
            Self::Session(session) => session.id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<Uuid>,
    pub target: SessionTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "lowercase")]
pub enum SessionTarget {
    Ssh(SshSettings),
    Rdp(RdpSettings),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshSettings {
    #[serde(flatten)]
    pub connection: ConnectionSettings,
    pub auth: SshAuth,
    #[serde(default = "default_ssh_keepalive")]
    pub keepalive_seconds: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<SshTunnel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTunnel {
    pub listen_port: u16,
    #[serde(flatten)]
    pub kind: SshTunnelKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum SshTunnelKind {
    Local { host: String, port: u16 },
    Remote { host: String, port: u16 },
    Dynamic,
}

impl SshTunnel {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.listen_port == 0 {
            return Err("Informe uma porta de escuta entre 1 e 65535.");
        }
        if let SshTunnelKind::Local { host, port } | SshTunnelKind::Remote { host, port } =
            &self.kind
            && (*port == 0
                || host.is_empty()
                || host.chars().any(|c| c.is_whitespace() || c.is_control()))
        {
            return Err("Informe um host e uma porta de destino válidos.");
        }
        Ok(())
    }
}

pub const fn default_ssh_keepalive() -> u16 {
    30
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "auth_method", rename_all = "lowercase")]
pub enum SshAuth {
    Password,
    Key { key_path: std::path::PathBuf },
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpSettings {
    #[serde(flatten)]
    pub connection: ConnectionSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionSettings {
    pub host: String,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

impl SessionTarget {
    pub fn connection(&self) -> &ConnectionSettings {
        match self {
            Self::Ssh(settings) => &settings.connection,
            Self::Rdp(settings) => &settings.connection,
        }
    }
}
