use super::*;

fn command(flag: &str, path: &str) -> Result<String> {
    basename(path)?;
    if path.chars().any(char::is_control) {
        return Err(Error::InvalidPath);
    }
    let mut quoted = String::from("'");
    for ch in path.chars() {
        match ch {
            '\'' => quoted.push_str("'\\''"),
            '\\' => quoted.push_str("'\\\\'"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('\'');
    let drive_path = matches!(
        path.as_bytes(),
        [b'/', b'A'..=b'Z' | b'a'..=b'z', b':', b'/', ..]
    );
    Ok(if flag == "-t" || drive_path {
        let normalize = if drive_path {
            r#"case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) set -- "${1#/}";; esac; "#
        } else {
            ""
        };
        let guard = if flag == "-t" {
            r#"test ! -d "$1" && "#
        } else {
            ""
        };
        format!(r#"sh -c '{normalize}{guard}exec scp {flag} -- "$1"' sh {quoted}"#)
    } else {
        format!("scp {flag} -- {quoted}")
    })
}

fn basename(path: &str) -> Result<&str> {
    let name = path.rsplit('/').next().unwrap_or_default();
    valid_name(name).then_some(name).ok_or(Error::InvalidPath)
}

fn header(line: &str, expected: &str) -> Result<u64> {
    let mut fields = line.splitn(3, ' ');
    let mode = fields.next().unwrap_or_default().as_bytes();
    if !matches!(
        mode,
        [b'C', b'0'..=b'7', b'0'..=b'7', b'0'..=b'7', b'0'..=b'7']
    ) {
        return Err(Error::Scp);
    }
    let size = fields.next().ok_or(Error::Scp)?;
    if size.is_empty()
        || !size.bytes().all(|b| b.is_ascii_digit())
        || fields.next() != Some(expected)
    {
        return Err(Error::Scp);
    }
    size.parse().map_err(|_| Error::Scp)
}

async fn ack(stream: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    match stream.read_u8().await? {
        0 => Ok(()),
        _ => Err(Error::Scp),
    }
}

pub(super) async fn upload(
    ssh: &client::Handle<Handler>,
    local: &Path,
    remote: &str,
    progress: &watch::Sender<Progress>,
) -> Result<()> {
    let command = command("-t", remote)?;
    let (input, total, mode) = local_source(local).await?;
    let mut stream = open_channel(ssh, ChannelRequest::Exec(command))
        .await?
        .into_stream();
    tokio::time::timeout(TIMEOUT, async {
        ack(&mut stream).await?;
        let record = format!("C{mode:04o} {total} {}\n", basename(remote)?);
        stream.write_all(record.as_bytes()).await?;
        ack(&mut stream).await
    })
    .await??;
    copy(input, &mut stream, Some(total), progress, Some(TIMEOUT)).await?;
    tokio::time::timeout(TIMEOUT, async {
        stream.write_u8(0).await?;
        ack(&mut stream).await
    })
    .await?
}

pub(super) async fn download(
    ssh: &client::Handle<Handler>,
    remote: &str,
    local: &Path,
    progress: &watch::Sender<Progress>,
) -> Result<()> {
    let mut stream = open_channel(ssh, ChannelRequest::Exec(command("-f", remote)?))
        .await?
        .into_stream();
    let total = tokio::time::timeout(TIMEOUT, async {
        stream.write_u8(0).await?;
        let mut line = Vec::new();
        for _ in 0..4096 {
            let byte = stream.read_u8().await?;
            if byte == b'\n' {
                let line = std::str::from_utf8(&line).map_err(|_| Error::Scp)?;
                return header(line, basename(remote)?);
            }
            line.push(byte);
        }
        Err(Error::Scp)
    })
    .await??;
    let (mut output, temp) = local_destination(local).await?;
    tokio::time::timeout(TIMEOUT, stream.write_u8(0)).await??;
    copy(
        &mut stream,
        &mut output,
        Some(total),
        progress,
        Some(TIMEOUT),
    )
    .await?;
    tokio::time::timeout(TIMEOUT, async {
        ack(&mut stream).await?;
        stream.write_u8(0).await?;
        Ok::<_, Error>(())
    })
    .await??;
    publish(output, temp, local, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scp_normalizes_sftp_drive_paths_only_on_windows_shells() {
        let path = "/C:/Users/QA/a 'test'";
        let normalize = r#"case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) set -- "${1#/}";; esac; "#;
        let quoted = r#"'/C:/Users/QA/a '\''test'\'''"#;
        assert_eq!(
            command("-t", path).unwrap(),
            format!(r#"sh -c '{normalize}test ! -d "$1" && exec scp -t -- "$1"' sh {quoted}"#),
        );
        assert_eq!(
            command("-f", path).unwrap(),
            format!(r#"sh -c '{normalize}exec scp -f -- "$1"' sh {quoted}"#),
        );
        assert!(command("-f", "/d:/test").unwrap().contains(normalize));
        assert_eq!(
            command("-f", "/c/Users/QA/file").unwrap(),
            "scp -f -- '/c/Users/QA/file'"
        );
        assert_eq!(command("-f", "/CD:/file").unwrap(), "scp -f -- '/CD:/file'");
    }

    #[test]
    fn scp_quotes_remote_paths_and_validates_the_record() {
        assert_eq!(
            command("-f", "/tmp/test '$name").unwrap(),
            "scp -f -- '/tmp/test '\\''$name'"
        );
        assert!(command("-t", "/tmp/new\nname").is_err());
        assert_eq!(
            command("-t", r"/tmp/test '\$name").unwrap(),
            r#"sh -c 'test ! -d "$1" && exec scp -t -- "$1"' sh '/tmp/test '\'''\\'$name'"#
        );
        assert_eq!(header("C0644 10 file name", "file name").unwrap(), 10);
        for line in [
            "D0644 1 file",
            "C08a4 1 file",
            "C0644 +1 file",
            "C0644 1 ../file",
            "C0644 1 other",
        ] {
            assert!(header(line, "file").is_err());
        }
    }
}
