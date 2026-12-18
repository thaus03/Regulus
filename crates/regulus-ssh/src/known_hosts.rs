use std::{fs, io, path::PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use russh::keys::{Algorithm, PublicKey};
use sha1::Sha1;

#[derive(Clone)]
pub struct KnownHosts {
    pub openssh: Option<PathBuf>,
    pub regulus: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Trusted,
    Unknown,
    Changed,
}

impl KnownHosts {
    fn for_host(
        &self,
        host: &str,
        mut visit: impl FnMut(&str, Option<PublicKey>),
    ) -> io::Result<()> {
        for path in self.openssh.iter().chain(std::iter::once(&self.regulus)) {
            let content = match fs::read_to_string(path) {
                Ok(content) => content,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            for line in content.lines() {
                let mut fields = line.split_whitespace();
                let Some(first) = fields.next() else { continue };
                if first.starts_with('#') {
                    continue;
                }
                let (marker, patterns) = if first.starts_with('@') {
                    (first, fields.next().unwrap_or(""))
                } else {
                    ("", first)
                };
                if !matches_host(host, patterns) {
                    continue;
                }
                let (Some(algorithm), Some(encoded)) = (fields.next(), fields.next()) else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Entrada known_hosts incompleta.",
                    ));
                };
                visit(
                    marker,
                    PublicKey::from_openssh(&format!("{algorithm} {encoded}")).ok(),
                );
            }
        }
        Ok(())
    }

    pub(crate) fn prioritize(
        &self,
        host: &str,
        preferred: &mut russh::Preferred,
    ) -> io::Result<()> {
        let mut known = Vec::new();
        self.for_host(host, |marker, key| {
            if marker.is_empty()
                && let Some(key) = key
            {
                known.push(key.algorithm());
            }
        })?;
        if !known.is_empty() {
            preferred.key.to_mut().sort_by_key(|algorithm| {
                !known.iter().any(|recorded| {
                    recorded == algorithm
                        || matches!(
                            (recorded, algorithm),
                            (Algorithm::Rsa { .. }, Algorithm::Rsa { .. })
                        )
                })
            });
        }
        Ok(())
    }

    pub(crate) fn check(&self, host: &str, key: &PublicKey) -> io::Result<Verdict> {
        let mut matched = false;
        let mut recorded = false;
        let mut revoked = false;
        self.for_host(host, |marker, entry| {
            let same_key = entry.is_some_and(|entry| entry.key_data() == key.key_data());
            match marker {
                "@revoked" => revoked |= same_key,
                "" => {
                    recorded = true;
                    matched |= same_key;
                }
                _ => recorded = true,
            }
        })?;
        Ok(if revoked {
            Verdict::Changed
        } else if matched {
            Verdict::Trusted
        } else if recorded {
            Verdict::Changed
        } else {
            Verdict::Unknown
        })
    }

    pub(crate) fn save(&self, host: &str, key: &PublicKey) -> Result<Verdict, crate::SshError> {
        static SAVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = SAVE
            .lock()
            .map_err(|_| io::Error::other("Não foi possível bloquear known_hosts."))?;
        let verdict = self.check(host, key)?;
        if verdict == Verdict::Unknown {
            let mut contents = match fs::read_to_string(&self.regulus) {
                Ok(contents) => contents,
                Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
                Err(error) => return Err(error.into()),
            };
            if !contents.is_empty() && !contents.ends_with('\n') {
                contents.push('\n');
            }
            let encoded = key.to_openssh().map_err(russh::keys::Error::from)?;
            contents.push_str(&format!("{host} {encoded}\n"));
            regulus_core::write_atomic(&self.regulus, contents.as_bytes(), true)?;
        }
        Ok(verdict)
    }
}

pub(crate) fn host_token(host: &str, port: u16) -> Result<String, crate::SshError> {
    if host.is_empty()
        || host.starts_with(['!', '|', '@', '#'])
        || host.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, ',' | '*' | '?' | '[' | ']')
        })
    {
        return Err(crate::SshError::InvalidHost);
    }
    let host = host.to_ascii_lowercase();
    Ok(if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    })
}

fn matches_host(host: &str, patterns: &str) -> bool {
    let mut matched = false;
    for pattern in patterns.split(',') {
        if let Some(excluded) = pattern.strip_prefix('!') {
            if pattern_matches(host, excluded) {
                return false;
            }
        } else {
            matched |= pattern_matches(host, pattern);
        }
    }
    matched
}

fn pattern_matches(host: &str, pattern: &str) -> bool {
    if let Some(parts) = pattern.strip_prefix("|1|") {
        let Some((salt, digest)) = parts.split_once('|') else {
            return false;
        };
        let (Ok(salt), Ok(digest)) = (STANDARD.decode(salt), STANDARD.decode(digest)) else {
            return false;
        };
        let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(&salt) else {
            return false;
        };
        mac.update(host.as_bytes());
        return mac.verify_slice(&digest).is_ok();
    }
    let host = host.as_bytes();
    let mut previous = vec![false; host.len() + 1];
    previous[0] = true;
    for p in pattern.bytes() {
        let mut next = vec![false; host.len() + 1];
        next[0] = p == b'*' && previous[0];
        for i in 0..host.len() {
            next[i + 1] = if p == b'*' {
                previous[i + 1] || next[i]
            } else {
                previous[i] && (p == b'?' || p.eq_ignore_ascii_case(&host[i]))
            };
        }
        previous = next;
    }
    previous[host.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const OTHER: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB";

    #[test]
    fn records_only_in_regulus_and_detects_key_change() {
        let dir = tempfile::tempdir().unwrap();
        let openssh = dir.path().join("openssh");
        let stores = KnownHosts {
            openssh: Some(openssh.clone()),
            regulus: dir.path().join("regulus"),
        };
        fs::write(
            &openssh,
            format!("*.example.test,!test.example.test {KEY}\n"),
        )
        .unwrap();
        let host = host_token("Host.Example.test", 2222).unwrap();
        let key = PublicKey::from_openssh(KEY).unwrap();
        let other = PublicKey::from_openssh(OTHER).unwrap();
        assert_eq!(
            stores.check("host.example.test", &key).unwrap(),
            Verdict::Trusted
        );
        assert_eq!(
            stores.check("test.example.test", &key).unwrap(),
            Verdict::Unknown
        );
        assert_eq!(stores.check(&host, &key).unwrap(), Verdict::Unknown);
        assert_eq!(stores.save(&host, &key).unwrap(), Verdict::Unknown);
        assert_eq!(stores.save(&host, &other).unwrap(), Verdict::Changed);
        assert_eq!(stores.check(&host, &key).unwrap(), Verdict::Trusted);
        assert_eq!(stores.check(&host, &other).unwrap(), Verdict::Changed);
        assert_eq!(
            fs::read_to_string(&openssh).unwrap(),
            format!("*.example.test,!test.example.test {KEY}\n")
        );
    }

    #[test]
    fn honors_hashed_names_and_revocations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let stores = KnownHosts {
            openssh: Some(path.clone()),
            regulus: dir.path().join("regulus"),
        };
        let key = PublicKey::from_openssh(KEY).unwrap();
        let mut mac = Hmac::<Sha1>::new_from_slice(b"test salt").unwrap();
        mac.update(b"example.test");
        let hashed = format!(
            "|1|{}|{}",
            STANDARD.encode(b"test salt"),
            STANDARD.encode(mac.finalize().into_bytes())
        );
        fs::write(&path, format!("{hashed}\t{KEY}\n")).unwrap();
        assert_eq!(
            stores.check("example.test", &key).unwrap(),
            Verdict::Trusted
        );
        fs::write(
            &path,
            format!("{hashed} {KEY}\n@revoked example.test {KEY}\n"),
        )
        .unwrap();
        assert_eq!(
            stores.check("example.test", &key).unwrap(),
            Verdict::Changed
        );
    }
}
