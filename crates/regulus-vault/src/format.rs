use argon2::{Argon2, Block, Params};
use chacha20poly1305::{KeyInit, Tag, XChaCha20Poly1305, XNonce, aead::AeadInPlace};
use regulus_core::Uuid;
use zeroize::Zeroizing;

use crate::{Secrets, VaultError};

const MAGIC: &[u8; 8] = b"REGVAULT";
const VERSION: u8 = 1;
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

    fn header(&self, nonce: &[u8; NONCE_LEN]) -> Vec<u8> {
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.push(VERSION);
        for value in [self.memory, self.time, self.lanes] {
            header.extend_from_slice(&value.to_le_bytes());
        }
        header.extend_from_slice(&self.salt);
        header.extend_from_slice(nonce);
        header
    }
}

pub(crate) fn seal(kdf: &Kdf, key: &[u8; 32], secrets: &Secrets) -> Result<Vec<u8>, VaultError> {
    let nonce = random_array()?;
    let mut output = kdf.header(&nonce);
    let mut plaintext = encode_secrets(secrets)?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let tag = cipher
        .encrypt_in_place_detached(XNonce::from_slice(&nonce), &output, &mut plaintext)
        .map_err(|_| VaultError::Encryption)?;
    output.extend_from_slice(&plaintext);
    output.extend_from_slice(&tag);
    Ok(output)
}

pub(crate) fn open(
    bytes: &[u8],
    password: &str,
) -> Result<(Kdf, Zeroizing<[u8; 32]>, Secrets), VaultError> {
    if bytes.len() < HEADER_LEN + TAG_LEN || &bytes[..8] != MAGIC || bytes[8] != VERSION {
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
    let secrets = decode_secrets(&plaintext)?;
    Ok((kdf, key, secrets))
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
