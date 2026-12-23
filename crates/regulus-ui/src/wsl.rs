use regulus_core::WslSettings;

#[cfg(windows)]
#[path = "wsl_windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::{Connection, Discovery, Event};

fn parse_distros(bytes: &[u8]) -> Result<Vec<String>, &'static str> {
    const INVALID_LIST: &str = "O WSL não retornou uma lista UTF-8 ou UTF-16LE válida.";
    let wide_output;
    let output = match std::str::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => text,
        _ => {
            let (pairs, remainder) = bytes.as_chunks::<2>();
            if !remainder.is_empty() {
                return Err(INVALID_LIST);
            }
            let wide: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
            wide_output = String::from_utf16(&wide).map_err(|_| INVALID_LIST)?;
            &wide_output
        }
    };
    Ok(output
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|name| valid_distro(name))
        .map(str::to_owned)
        .collect())
}

fn valid_distro(name: &str) -> bool {
    !name.trim().is_empty() && !name.starts_with('-') && !name.chars().any(char::is_control)
}

pub fn arguments<'a>(
    settings: &'a WslSettings,
    distros: &[String],
) -> Result<Vec<&'a str>, &'static str> {
    if !valid_distro(&settings.distro) || !distros.contains(&settings.distro) {
        return Err("Selecione uma distribuição WSL instalada.");
    }
    let mut args = vec!["--distribution", &settings.distro];
    if let Some(user) = &settings.username {
        if user.is_empty()
            || user.starts_with('-')
            || !user
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-' | b'.' | b'$'))
        {
            return Err("Informe um usuário Linux válido.");
        }
        args.extend(["--user", user]);
    }
    if let Some(directory) = &settings.directory
        && (!(directory.starts_with('/') || directory == "~")
            || directory.chars().any(char::is_control))
    {
        return Err("Use um diretório absoluto do Linux ou ~.");
    }
    args.extend(["--cd", settings.directory.as_deref().unwrap_or("~")]);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_wsl_quiet_output_in_utf16() {
        for output in [
            "Ubuntu-24.04\r\nDistribuição local\r\n\r\n",
            "\u{feff}Ubuntu-24.04\r\nDistribuição local\r\n\r\n",
        ] {
            let output: Vec<_> = output.encode_utf16().flat_map(u16::to_le_bytes).collect();
            assert_eq!(
                parse_distros(&output).unwrap(),
                ["Ubuntu-24.04", "Distribuição local"]
            );
        }
        assert!(parse_distros(&[0xff]).is_err());
    }

    #[test]
    fn decodes_wsl_quiet_output_in_utf8() {
        for output in [
            "Ubuntu-24.04\r\nDistribuição local\r\n\r\n",
            "\u{feff}Ubuntu-24.04\r\nDistribuição local\r\n\r\n",
        ] {
            assert_eq!(
                parse_distros(output.as_bytes()).unwrap(),
                ["Ubuntu-24.04", "Distribuição local"]
            );
        }
    }

    #[test]
    fn validates_installed_distribution_and_separates_each_argument() {
        let mut settings = WslSettings {
            distro: "Distribuição local".into(),
            username: Some("ana".into()),
            directory: Some("/home/ana/meus projetos".into()),
        };
        let installed = [settings.distro.clone()];
        assert_eq!(
            arguments(&settings, &installed).unwrap(),
            [
                "--distribution",
                "Distribuição local",
                "--user",
                "ana",
                "--cd",
                "/home/ana/meus projetos"
            ]
        );
        assert!(arguments(&settings, &[]).is_err());
        settings.username = Some("--exec".into());
        assert!(arguments(&settings, &installed).is_err());
        settings.username = None;
        settings.directory = Some("relative".into());
        assert!(arguments(&settings, &installed).is_err());
        settings.directory = None;
        assert_eq!(
            arguments(&settings, &installed).unwrap(),
            ["--distribution", "Distribuição local", "--cd", "~"]
        );
    }
}
