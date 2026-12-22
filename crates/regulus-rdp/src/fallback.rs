#[cfg(any(windows, target_os = "linux"))]
use std::process::Command;
#[cfg(target_os = "linux")]
use std::process::Stdio;

use regulus_core::RdpSettings;

use crate::RdpError;

pub(crate) fn endpoint(host: &str, port: u16) -> String {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(any(windows, test))]
fn windows_profile(settings: &RdpSettings) -> String {
    let field = |value: &str| value.replace(['\r', '\n'], "");
    let address = field(&endpoint(
        &settings.connection.host,
        settings.connection.port,
    ));
    let user = field(settings.connection.username.as_deref().unwrap_or_default());
    let domain = field(settings.domain.as_deref().unwrap_or_default());
    let user = if domain.is_empty() {
        user
    } else {
        format!("{domain}\\{user}")
    };
    format!(
        "full address:s:{address}\r\nusername:s:{user}\r\nauthentication level:i:1\r\nenablecredsspsupport:i:1\r\nprompt for credentials:i:1\r\ndisablepasswordsaving:i:1\r\n"
    )
}

#[cfg(any(target_os = "linux", test))]
fn freerdp_args(settings: &RdpSettings) -> Vec<String> {
    let mut args = vec![
        format!(
            "/v:{}",
            endpoint(&settings.connection.host, settings.connection.port)
        ),
        "/sec:nla".into(),
        "/cert:deny".into(),
        "/from-stdin".into(),
    ];
    if let Some(user) = &settings.connection.username {
        args.push(format!("/u:{user}"));
    }
    if let Some(domain) = &settings.domain {
        args.push(format!("/d:{domain}"));
    }
    args
}

pub fn launch_system_client(
    settings: &RdpSettings,
    portable_dir: Option<&std::path::Path>,
) -> Result<(), RdpError> {
    #[cfg(windows)]
    {
        use std::io::Write as _;
        let failed = |_| RdpError::new("Não foi possível preparar o arquivo temporário do mstsc.");
        let mut builder = tempfile::Builder::new();
        builder.suffix(".rdp");
        let mut file = match portable_dir {
            Some(dir) => builder.tempfile_in(dir),
            None => builder.tempfile(),
        }
        .map_err(failed)?;
        let data: Vec<_> = std::iter::once(0xfeff)
            .chain(windows_profile(settings).encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        file.write_all(&data).map_err(failed)?;
        let path = file.into_temp_path();
        let mut child = Command::new("mstsc.exe")
            .arg(&path)
            .spawn()
            .map_err(|_| RdpError::new("Não foi possível abrir o mstsc."))?;
        std::thread::spawn(move || {
            let _ = child.wait();
            drop(path);
        });
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let _ = portable_dir;
        let args = freerdp_args(settings);
        for executable in [
            "xfreerdp",
            "wlfreerdp",
            "sdl-freerdp",
            "xfreerdp3",
            "wlfreerdp3",
            "sdl-freerdp3",
        ] {
            match Command::new(executable)
                .args(&args)
                .stdin(Stdio::inherit())
                .spawn()
            {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(RdpError::new("Não foi possível abrir o FreeRDP.")),
            }
        }
        Err(RdpError::new("Nenhum cliente FreeRDP foi encontrado."))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (settings, portable_dir);
        Err(RdpError::new(
            "Cliente RDP do sistema não disponível nesta plataforma.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regulus_core::ConnectionSettings;

    #[test]
    fn fallback_requires_server_auth_and_never_writes_password_options() {
        let mut settings = RdpSettings {
            connection: ConnectionSettings {
                host: "::1".into(),
                port: 3390,
                username: Some("alice".into()),
            },
            domain: Some("EXAMPLE".into()),
        };
        let args = freerdp_args(&settings);
        assert_eq!(
            args,
            [
                "/v:[::1]:3390",
                "/sec:nla",
                "/cert:deny",
                "/from-stdin",
                "/u:alice",
                "/d:EXAMPLE"
            ]
        );
        settings.connection.username = Some("alice\nauthentication level:i:0".into());
        let profile = windows_profile(&settings);
        assert!(profile.contains("full address:s:[::1]:3390\r\n"));
        assert_eq!(
            profile
                .lines()
                .filter(|line| line.starts_with("authentication level:"))
                .collect::<Vec<_>>(),
            ["authentication level:i:1"]
        );
        assert!(profile.contains("enablecredsspsupport:i:1"));
        assert!(!profile.contains("password 51:"));
    }
}
