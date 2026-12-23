use argon2::{Argon2, Block, Params};
use chacha20poly1305::{KeyInit, Tag, XChaCha20Poly1305, XNonce, aead::AeadInPlace};
use regulus_core::Uuid;
use zeroize::Zeroizing;

use crate::{Contents, CredentialSecret, NamedCredential, Secrets, Unlocked, VaultError};

const MAGIC: &[u8; 8] = b"REGVAULT";
pub(crate) const V1: u8 = 1;
pub(crate) const V2: u8 = 2;
pub(crate) const V3: u8 = 3;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = 8 + 1 + 3 * 4 + SALT_LEN + NONCE_LEN;

pub(crate) struct Kdf {
    salt: [u8; SALT_LEN],
    memory: u32,
    time: u32,
    lanes: u32,
}

impl Kdf {
    pub(crate) fn new() -> Result<Self, VaultError> {
        Ok(Self {
            salt: random_array()?,
            memory: Params::DEFAULT_M_COST,
            time: Params::DEFAULT_T_COST,
            lanes: Params::DEFAULT_P_COST,
        })
    }

    pub(crate) fn derive(&self, password: &str) -> Result<Zeroizing<[u8; 32]>, VaultError> {
        if !(Params::DEFAULT_M_COST..=65_536).contains(&self.memory)
            || !(Params::DEFAULT_T_COST..=6).contains(&self.time)
            || !(1..=4).contains(&self.lanes)
        {
            return Err(VaultError::InvalidFormat);
        }
        let params = Params::new(self.memory, self.time, self.lanes, Some(32))
            .map_err(|_| VaultError::InvalidFormat)?;
        let mut memory = Zeroizing::new(vec![Block::default(); params.block_count()]);
        let mut key = Zeroizing::new([0; 32]);
        Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
            .hash_password_into_with_memory(
                password.as_bytes(),
                &self.salt,
                &mut *key,
                &mut *memory,
            )
            .map_err(|_| VaultError::KeyDerivation)?;
        Ok(key)
    }

    fn header(&self, nonce: &[u8; NONCE_LEN], version: u8) -> Vec<u8> {
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.push(version);
        for value in [self.memory, self.time, self.lanes] {
            header.extend_from_slice(&value.to_le_bytes());
        }
        header.extend_from_slice(&self.salt);
        header.extend_from_slice(nonce);
        header
    }
}

pub(crate) fn seal(
    kdf: &Kdf,
    key: &[u8; 32],
    contents: &Contents,
    version: u8,
) -> Result<Vec<u8>, VaultError> {
    let nonce = random_array()?;
    let mut output = kdf.header(&nonce, version);
    let mut plaintext = if version == V1 {
        encode_secrets(&contents.private)?
    } else {
        encode_contents(contents, version)?
    };
    let cipher = XChaCha20Poly1305::new(key.into());
    let tag = cipher
        .encrypt_in_place_detached(XNonce::from_slice(&nonce), &output, &mut plaintext)
        .map_err(|_| VaultError::Encryption)?;
    output.extend_from_slice(&plaintext);
    output.extend_from_slice(&tag);
    Ok(output)
}

pub(crate) fn open(bytes: &[u8], password: &str) -> Result<Unlocked, VaultError> {
    if bytes.len() < HEADER_LEN + TAG_LEN
        || &bytes[..8] != MAGIC
        || !matches!(bytes[8], V1 | V2 | V3)
    {
        return Err(VaultError::InvalidFormat);
    }
    let (header, payload) = bytes.split_at(HEADER_LEN);
    let (ciphertext, tag) = payload.split_at(payload.len() - TAG_LEN);
    let kdf = Kdf {
        memory: u32::from_le_bytes(header[9..13].try_into().unwrap()),
        time: u32::from_le_bytes(header[13..17].try_into().unwrap()),
        lanes: u32::from_le_bytes(header[17..21].try_into().unwrap()),
        salt: header[21..37].try_into().unwrap(),
    };
    let key = kdf.derive(password)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let mut plaintext = Zeroizing::new(ciphertext.to_vec());
    cipher
        .decrypt_in_place_detached(
            XNonce::from_slice(&header[37..]),
            header,
            &mut plaintext,
            Tag::from_slice(tag),
        )
        .map_err(|_| VaultError::Authentication)?;
    let version = header[8];
    let contents = if version == V1 {
        Contents {
            private: decode_secrets(&plaintext)?,
            ..Contents::default()
        }
    } else {
        decode_contents(&plaintext, version)?
    };
    Ok(Unlocked {
        kdf,
        key,
        contents,
        version,
    })
}

fn encode_contents(contents: &Contents, version: u8) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let private = encode_secrets(&contents.private)?;
    let length = contents
        .named
        .values()
        .try_fold(
            private
                .len()
                .checked_add(4)
                .ok_or(VaultError::InvalidFormat)?,
            |length, credential| {
                credential_fields(credential, version)
                    .into_iter()
                    .flatten()
                    .try_fold(length.checked_add(16)?, |length, field| {
                        length.checked_add(4)?.checked_add(field.len())
                    })
            },
        )
        .ok_or(VaultError::InvalidFormat)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(length));
    append_field(&mut bytes, &private)?;
    for (id, credential) in &contents.named {
        bytes.extend_from_slice(id.as_bytes());
        for field in credential_fields(credential, version).into_iter().flatten() {
            append_field(&mut bytes, field.as_bytes())?;
        }
    }
    Ok(bytes)
}

fn credential_fields(credential: &NamedCredential, version: u8) -> [Option<&str>; 6] {
    let (tag, secret, passphrase) = match &credential.secret {
        CredentialSecret::Password(password) => ("password", password.as_str(), ""),
        CredentialSecret::SshKey {
            private_key,
            passphrase,
        } => (
            "ssh-key",
            private_key.as_str(),
            passphrase.as_ref().map_or("", |value| value.as_str()),
        ),
    };
    [
        Some(&credential.name),
        Some(&credential.username),
        Some(credential.domain.as_deref().unwrap_or("")),
        (version == V3).then_some(tag),
        Some(secret),
        (version == V3).then_some(passphrase),
    ]
}

fn append_field(bytes: &mut Vec<u8>, field: &[u8]) -> Result<(), VaultError> {
    let size = u32::try_from(field.len()).map_err(|_| VaultError::InvalidFormat)?;
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend_from_slice(field);
    Ok(())
}

fn take_field<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], VaultError> {
    let (size, rest) = bytes
        .split_first_chunk::<4>()
        .ok_or(VaultError::InvalidFormat)?;
    let (field, rest) = rest
        .split_at_checked(u32::from_le_bytes(*size) as usize)
        .ok_or(VaultError::InvalidFormat)?;
    *bytes = rest;
    Ok(field)
}

fn take_text<'a>(bytes: &mut &'a [u8]) -> Result<&'a str, VaultError> {
    std::str::from_utf8(take_field(bytes)?).map_err(|_| VaultError::InvalidFormat)
}

fn decode_contents(mut bytes: &[u8], version: u8) -> Result<Contents, VaultError> {
    let mut contents = Contents {
        private: decode_secrets(take_field(&mut bytes)?)?,
        ..Contents::default()
    };
    while !bytes.is_empty() {
        let (id, rest) = bytes
            .split_first_chunk::<16>()
            .ok_or(VaultError::InvalidFormat)?;
        bytes = rest;
        let name = take_text(&mut bytes)?.to_owned();
        let username = take_text(&mut bytes)?.to_owned();
        let domain = take_text(&mut bytes)?;
        let tag = if version == V3 {
            take_text(&mut bytes)?
        } else {
            "password"
        };
        let material = Zeroizing::new(take_text(&mut bytes)?.to_owned());
        let passphrase = if version == V3 {
            take_text(&mut bytes)?
        } else {
            ""
        };
        let secret = match tag {
            "password" if passphrase.is_empty() => CredentialSecret::Password(material),
            "ssh-key" if domain.is_empty() => CredentialSecret::SshKey {
                private_key: material,
                passphrase: (!passphrase.is_empty()).then(|| Zeroizing::new(passphrase.to_owned())),
            },
            _ => return Err(VaultError::InvalidFormat),
        };
        if contents
            .named
            .insert(
                Uuid::from_bytes(*id),
                NamedCredential {
                    name,
                    username,
                    domain: (!domain.is_empty()).then(|| domain.to_owned()),
                    secret,
                },
            )
            .is_some()
        {
            return Err(VaultError::InvalidFormat);
        }
    }
    Ok(contents)
}

fn encode_secrets(secrets: &Secrets) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let length = secrets
        .values()
        .try_fold(0usize, |total, secret| {
            total.checked_add(20)?.checked_add(secret.len())
        })
        .ok_or(VaultError::InvalidFormat)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(length));
    for (id, secret) in secrets {
        let size = u32::try_from(secret.len()).map_err(|_| VaultError::InvalidFormat)?;
        bytes.extend_from_slice(id.as_bytes());
        bytes.extend_from_slice(&size.to_le_bytes());
        bytes.extend_from_slice(secret.as_bytes());
    }
    Ok(bytes)
}

fn decode_secrets(mut bytes: &[u8]) -> Result<Secrets, VaultError> {
    let mut secrets = Secrets::new();
    while !bytes.is_empty() {
        let (id, rest) = bytes
            .split_first_chunk::<16>()
            .ok_or(VaultError::InvalidFormat)?;
        let (size, rest) = rest
            .split_first_chunk::<4>()
            .ok_or(VaultError::InvalidFormat)?;
        let (secret, rest) = rest
            .split_at_checked(u32::from_le_bytes(*size) as usize)
            .ok_or(VaultError::InvalidFormat)?;
        let secret = std::str::from_utf8(secret).map_err(|_| VaultError::InvalidFormat)?;
        secrets.insert(Uuid::from_bytes(*id), Zeroizing::new(secret.to_owned()));
        bytes = rest;
    }
    Ok(secrets)
}

fn random_array<const N: usize>() -> Result<[u8; N], VaultError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| VaultError::Random)?;
    Ok(bytes)
}
