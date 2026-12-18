use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use crate::Config;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("não foi possível localizar o diretório de configuração")]
    NoConfigDirectory,
    #[error("erro de acesso à configuração: {0}")]
    Io(#[from] io::Error),
    #[error("configuração TOML inválida: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("não foi possível gerar o TOML: {0}")]
    Serialize(#[from] toml::ser::Error),
}

pub fn config_dir() -> Result<PathBuf, ConfigError> {
    directories::ProjectDirs::from("io", "Regulus", "Regulus")
        .map(|dirs| dirs.config_dir().to_owned())
        .ok_or(ConfigError::NoConfigDirectory)
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(contents) => Ok(Self::from_toml(&contents)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        write_atomic(path, self.to_toml()?.as_bytes(), true)?;
        Ok(())
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    if replace {
        temporary.persist(path)?;
    } else {
        temporary.persist_noclobber(path)?;
    }
    Ok(())
}
