use std::collections::{HashMap, HashSet};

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_credential_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub named_credential_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherit_credential: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_for_password: bool,
    pub target: SessionTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "lowercase")]
pub enum SessionTarget {
    Ssh(SshSettings),
    Rdp(RdpSettings),
    Wsl(WslSettings),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslSettings {
    pub distro: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshSettings {
    #[serde(flatten)]
    pub connection: ConnectionSettings,
    pub auth: SshAuth,
    #[serde(default = "default_ssh_keepalive")]
    pub keepalive_seconds: u16,
    #[serde(default)]
    pub compression: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_command: Option<String>,
    #[serde(default)]
    pub remote_monitor: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jump_hosts: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<SshTunnel>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum JumpError {
    #[error("O salto {0} não referencia um host SSH salvo.")]
    Invalid(Uuid),
    #[error("Há um ciclo de saltos SSH em «{name}».")]
    Cycle { id: Uuid, name: String },
    #[error("O salto SSH «{name}» aparece mais de uma vez na rota.")]
    Repeated { id: Uuid, name: String },
}

impl JumpError {
    pub fn same_issue(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Invalid(a), Self::Invalid(b))
            | (Self::Cycle { id: a, .. }, Self::Cycle { id: b, .. })
            | (Self::Repeated { id: a, .. }, Self::Repeated { id: b, .. }) => a == b,
            _ => false,
        }
    }
}

pub fn resolve_jump_hosts<'a>(
    entries: &'a [Entry],
    destination: &Session,
) -> Result<Vec<&'a Session>, JumpError> {
    let SessionTarget::Ssh(settings) = &destination.target else {
        return Ok(Vec::new());
    };
    if settings.jump_hosts.is_empty() {
        return Ok(Vec::new());
    }
    let mut saved = HashMap::new();
    let mut pending = vec![entries.iter()];
    while let Some(iter) = pending.last_mut() {
        match iter.next() {
            Some(Entry::Session(session)) => {
                saved.insert(session.id, session);
            }
            Some(Entry::Folder(folder)) => pending.push(folder.entries.iter()),
            None => {
                pending.pop();
            }
        }
    }

    enum Visit<'a> {
        Enter(Uuid),
        Leave(&'a Session),
    }
    let mut pending: Vec<_> = settings
        .jump_hosts
        .iter()
        .rev()
        .copied()
        .map(Visit::Enter)
        .collect();
    let mut visiting = HashSet::from([destination.id]);
    let mut seen = HashSet::new();
    let mut route = Vec::new();
    while let Some(visit) = pending.pop() {
        match visit {
            Visit::Enter(id) => {
                if id == destination.id {
                    return Err(JumpError::Cycle {
                        id,
                        name: destination.name.clone(),
                    });
                }
                let session = saved.get(&id).copied().ok_or(JumpError::Invalid(id))?;
                let SessionTarget::Ssh(settings) = &session.target else {
                    return Err(JumpError::Invalid(id));
                };
                if !visiting.insert(id) {
                    return Err(JumpError::Cycle {
                        id,
                        name: session.name.clone(),
                    });
                }
                if !seen.insert(id) {
                    return Err(JumpError::Repeated {
                        id,
                        name: session.name.clone(),
                    });
                }
                pending.push(Visit::Leave(session));
                pending.extend(settings.jump_hosts.iter().rev().copied().map(Visit::Enter));
            }
            Visit::Leave(session) => {
                visiting.remove(&session.id);
                route.push(session);
            }
        }
    }
    Ok(route)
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
    pub fn connection(&self) -> Option<&ConnectionSettings> {
        match self {
            Self::Ssh(settings) => Some(&settings.connection),
            Self::Rdp(settings) => Some(&settings.connection),
            Self::Wsl(_) => None,
        }
    }
}
