use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use crate::{
    ConnectionSettings, Entry, Folder, RdpSettings, Session, SessionTarget, SshAuth, SshSettings,
    Uuid, default_ssh_keepalive,
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("Não foi possível ler o arquivo: {0}")]
    Io(#[from] io::Error),
    #[error("O arquivo excede o limite de 4 MiB.")]
    TooLarge,
    #[error("O arquivo não tem uma codificação de texto válida.")]
    Encoding,
    #[error("O arquivo não contém seções de sessões do MobaXterm.")]
    NoBookmarks,
}

#[derive(Debug, Default)]
pub struct Import {
    pub entries: Vec<Entry>,
    pub sessions: usize,
    pub ignored: Vec<IgnoredEntry>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct IgnoredEntry {
    pub line: usize,
    pub reason: IgnoreReason,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum IgnoreReason {
    #[error("formato de sessão não reconhecido")]
    InvalidEntry,
    #[error("tipo de sessão não suportado ({0})")]
    Unsupported(u16),
    #[error("endereço ou porta inválidos")]
    InvalidDestination,
    #[error("caminho de pasta inválido ou muito profundo")]
    InvalidFolder,
    #[error("gateway SSH não importado; configure o salto manualmente antes de conectar")]
    SshGateway,
}

impl Import {
    pub fn load(path: &Path) -> Result<Self, ImportError> {
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "selecione um arquivo regular",
            )
            .into());
        }
        let file = File::open(path)?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(ImportError::TooLarge);
        }
        Self::parse(&decode(&bytes)?)
    }

    fn parse(text: &str) -> Result<Self, ImportError> {
        let mut report = Self::default();
        let mut records = Vec::new();
        let mut active = false;
        let mut found = false;
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with([';', '#']) {
                continue;
            }
            if let Some(section) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                report.read_bookmarks(&records);
                records.clear();
                active = section == "Bookmarks"
                    || section.strip_prefix("Bookmarks_").is_some_and(|suffix| {
                        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
                    });
                found |= active;
            } else if active {
                records.push((index + 1, line));
            }
        }
        if !found {
            return Err(ImportError::NoBookmarks);
        }
        report.read_bookmarks(&records);
        Ok(report)
    }

    fn read_bookmarks(&mut self, records: &[(usize, &str)]) {
        if records.is_empty() {
            return;
        }
        let path = records
            .iter()
            .find_map(|(_, line)| line.strip_prefix("SubRep="))
            .unwrap_or("");
        let path = path
            .split('\\')
            .filter(|part| !part.is_empty())
            .map(unescape)
            .collect::<Vec<_>>();
        let valid_path = path.len() <= MAX_DEPTH && path.iter().all(|part| safe_field(part));
        let mut sessions = Vec::new();
        for &(line, record) in records {
            if record.starts_with("SubRep=") || record.starts_with("ImgNum=") {
                continue;
            }
            let result = if valid_path {
                parse_session(record)
            } else {
                Err(IgnoreReason::InvalidFolder)
            };
            match result {
                Ok((session, has_gateway)) => {
                    sessions.push(Entry::Session(session));
                    if has_gateway {
                        self.ignored.push(IgnoredEntry {
                            line,
                            reason: IgnoreReason::SshGateway,
                        });
                    }
                }
                Err(reason) => self.ignored.push(IgnoredEntry { line, reason }),
            }
        }
        self.sessions += sessions.len();
        if valid_path {
            folder_entries(&mut self.entries, &path).extend(sessions);
        }
    }
}

fn decode(bytes: &[u8]) -> Result<String, ImportError> {
    if let Some((bytes, little_endian)) = bytes
        .strip_prefix(&[0xff, 0xfe])
        .map(|b| (b, true))
        .or_else(|| bytes.strip_prefix(&[0xfe, 0xff]).map(|b| (b, false)))
    {
        let (units, remainder) = bytes.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(ImportError::Encoding);
        }
        let units = units.iter().map(|unit| {
            if little_endian {
                u16::from_le_bytes(*unit)
            } else {
                u16::from_be_bytes(*unit)
            }
        });
        return char::decode_utf16(units)
            .collect::<Result<_, _>>()
            .map_err(|_| ImportError::Encoding);
    }
    if let Some(bytes) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8(bytes.to_vec()).map_err(|_| ImportError::Encoding);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.into());
    }
    const WINDOWS_1252: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    Ok(bytes
        .iter()
        .map(|&byte| match byte {
            0x80..=0x9f => WINDOWS_1252[usize::from(byte - 0x80)],
            _ => char::from(byte),
        })
        .collect())
}

fn safe_field(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}

fn unescape(value: &str) -> String {
    [
        ("__DIEZE__", "#"),
        ("__PTVIRG__", ";"),
        ("__PIPE__", "|"),
        ("__PERCENT__", "%"),
        ("__EGAL__", "="),
        ("__DBLQUO__", "\""),
    ]
    .into_iter()
    .fold(value.to_owned(), |value, (token, replacement)| {
        value.replace(token, replacement)
    })
}

fn parse_session(record: &str) -> Result<(Session, bool), IgnoreReason> {
    let (name, record) = record.split_once('=').ok_or(IgnoreReason::InvalidEntry)?;
    let name = unescape(name.trim());
    if !safe_field(&name) {
        return Err(IgnoreReason::InvalidEntry);
    }
    let (_, settings) = record
        .split_once('#')
        .filter(|(prefix, _)| {
            let prefix = prefix.trim();
            prefix.is_empty()
                || prefix
                    .strip_prefix(';')
                    .is_some_and(|flag| flag.trim() == "logout")
        })
        .and_then(|(_, record)| record.split_once('#'))
        .ok_or(IgnoreReason::InvalidEntry)?;
    let mut fields = settings.split('#').next().unwrap_or_default().split('%');
    let protocol = fields
        .next()
        .and_then(|kind| kind.parse::<u16>().ok())
        .ok_or(IgnoreReason::InvalidEntry)?;
    let default_port = match protocol {
        0 => 22,
        4 => 3389,
        other => return Err(IgnoreReason::Unsupported(other)),
    };
    let host = unescape(fields.next().unwrap_or_default().trim());
    if !safe_field(&host) || host.chars().any(char::is_whitespace) {
        return Err(IgnoreReason::InvalidDestination);
    }
    let port = match fields.next().map(str::trim) {
        None | Some("") => default_port,
        Some(port) => port
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .ok_or(IgnoreReason::InvalidDestination)?,
    };
    let username = unescape(fields.next().unwrap_or_default().trim());
    let has_gateway = protocol == 0
        && fields.nth(4).is_some_and(|gateways| {
            gateways
                .replace("__PIPE__", "|")
                .split('|')
                .any(|host| !host.trim().is_empty())
        });
    let (domain, username) = if protocol == 4 {
        username.split_once('\\').unwrap_or(("", &username))
    } else {
        ("", username.as_str())
    };
    if username.chars().chain(domain.chars()).any(char::is_control) {
        return Err(IgnoreReason::InvalidEntry);
    }
    let connection = ConnectionSettings {
        host,
        port,
        username: (!matches!(username, "" | "<default>" | "<none>")).then(|| username.to_owned()),
    };
    let target = match protocol {
        0 => SessionTarget::Ssh(SshSettings {
            connection,
            auth: SshAuth::Password,
            keepalive_seconds: default_ssh_keepalive(),
            startup_command: None,
            jump_hosts: Vec::new(),
            tunnels: Vec::new(),
        }),
        _ => SessionTarget::Rdp(RdpSettings {
            connection,
            domain: (!domain.is_empty()).then(|| domain.to_owned()),
        }),
    };
    Ok((
        Session {
            id: Uuid::new_v4(),
            name,
            credential_id: None,
            named_credential_id: None,
            inherit_credential: false,
            prompt_for_password: false,
            target,
        },
        has_gateway,
    ))
}

fn folder_entries<'a>(entries: &'a mut Vec<Entry>, path: &[String]) -> &'a mut Vec<Entry> {
    let Some((name, rest)) = path.split_first() else {
        return entries;
    };
    let index = entries
        .iter()
        .position(|entry| matches!(entry, Entry::Folder(folder) if &folder.name == name))
        .unwrap_or_else(|| {
            entries.push(Entry::Folder(Folder {
                default_credential_id: None,
                id: Uuid::new_v4(),
                name: name.clone(),
                entries: Vec::new(),
            }));
            entries.len() - 1
        });
    let Entry::Folder(folder) = &mut entries[index] else {
        unreachable!()
    };
    folder_entries(&mut folder.entries, rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("mobaxterm_fixture.mxtsessions");

    fn folder<'a>(entry: &'a Entry, name: &str) -> &'a Folder {
        let Entry::Folder(folder) = entry else {
            panic!("expected folder: {name}")
        };
        assert_eq!(folder.name, name);
        folder
    }

    fn session<'a>(entry: &'a Entry, name: &str) -> &'a Session {
        let Entry::Session(session) = entry else {
            panic!("expected session: {name}")
        };
        assert_eq!(session.name, name);
        assert_eq!(session.credential_id, None);
        session
    }

    #[test]
    fn reads_sanitized_export_and_reports_unsupported_and_invalid_entries() {
        let report = Import::parse(FIXTURE).unwrap();
        assert_eq!(report.sessions, 3);
        assert_eq!(
            report
                .ignored
                .into_iter()
                .map(|entry| (entry.line, entry.reason))
                .collect::<Vec<_>>(),
            [
                (4, IgnoreReason::SshGateway),
                (5, IgnoreReason::Unsupported(8)),
                (11, IgnoreReason::Unsupported(99)),
                (17, IgnoreReason::InvalidDestination),
                (18, IgnoreReason::InvalidEntry),
            ]
        );
        let [ssh, operations] = report.entries.as_slice() else {
            panic!("expected two root entries")
        };
        let ssh = session(ssh, "Servidor de produção");
        let SessionTarget::Ssh(settings) = &ssh.target else {
            panic!("expected SSH")
        };
        assert_eq!(settings.auth, SshAuth::Password);
        assert!(settings.jump_hosts.is_empty());
        assert_eq!(settings.connection.host, "ssh.example.test");
        assert_eq!(settings.connection.port, 22);
        assert_eq!(settings.connection.username.as_deref(), Some("operador"));
        let operations = folder(operations, "Operações");
        let city = folder(&operations.entries[0], "São Paulo");
        let rdp = session(&city.entries[0], "Área de trabalho");
        let SessionTarget::Rdp(settings) = &rdp.target else {
            panic!("expected RDP")
        };
        assert_eq!(settings.domain.as_deref(), Some("EXEMPLO"));
        assert_eq!(settings.connection.username.as_deref(), Some("usuário"));
        assert_eq!(settings.connection.host, "rdp.example.test");
        assert_eq!(settings.connection.port, 3390);
        let duty = folder(&city.entries[1], "Plantão");
        let ssh = session(&duty.entries[0], "SSH = plantão")
            .target
            .connection()
            .unwrap();
        assert_eq!(ssh.host, "2001:db8::5");
        assert_eq!(ssh.port, 2222);
        assert_eq!(ssh.username, None);
        assert!(folder(&city.entries[2], "Vazia").entries.is_empty());
        let toml = crate::Config {
            entries: report.entries,
        }
        .to_toml()
        .unwrap();
        assert!(!toml.contains("IGNORAR_CREDENCIAL_FICTICIA"));
        assert!(!toml.contains("compression ="));
        assert!(!toml.contains("remote_monitor ="));
        assert_eq!(
            crate::Config::from_toml(&toml).unwrap().to_toml().unwrap(),
            toml
        );
    }

    #[test]
    fn loads_windows_exports_and_rejects_files_without_bookmarks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("export.mxtsessions");
        std::fs::write(
            &path,
            b"[Bookmarks]\r\nSubRep=Opera\xe7\xf5es\r\nConex\xe3o=#109#0%ssh.example.test%%",
        )
        .unwrap();
        let report = Import::load(&path).unwrap();
        let operations = folder(&report.entries[0], "Operações");
        assert_eq!(
            session(&operations.entries[0], "Conexão")
                .target
                .connection()
                .unwrap()
                .port,
            22
        );
        let text = [0xff, 0xfe]
            .into_iter()
            .chain(FIXTURE.encode_utf16().flat_map(u16::to_le_bytes))
            .collect::<Vec<_>>();
        std::fs::write(&path, text).unwrap();
        assert_eq!(Import::load(&path).unwrap().sessions, 3);
        assert!(matches!(
            Import::parse("[Other]\nExample=data"),
            Err(ImportError::NoBookmarks)
        ));
    }
}
