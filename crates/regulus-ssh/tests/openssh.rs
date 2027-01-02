#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use regulus_core::{ConnectionSettings, SshAuth, SshSettings, SshTunnel, SshTunnelKind};
use regulus_ssh::files::{Command as FileCommand, Error as FileError, Protocol, Response};
use regulus_ssh::{
    Connection, Endpoint, Event, KnownHosts, Size, SshClient, SshError, SshOptions, Trust,
};
use zeroize::Zeroizing;

const PASSPHRASE: &str = "regulus-integration-test-key";

struct Sshd(Child);

impl Drop for Sshd {
    fn drop(&mut self) {
        // sudo and timeout forward SIGTERM to sshd; SIGKILL would leave it running.
        let _ = Command::new("kill")
            .args(["-TERM", &self.0.id().to_string()])
            .status();
        let _ = self.0.wait();
    }
}

fn make_key(path: &Path, passphrase: &str) {
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", passphrase, "-f"])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

fn username() -> String {
    let output = Command::new("id").arg("-un").output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn start_server(
    dir: &Path,
    username: &str,
    next_hop: Option<u16>,
    tunnels: bool,
    sftp_args: Option<&str>,
) -> (Sshd, u16) {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let forwarding = match (next_hop, tunnels) {
        (Some(port), _) => vec![
            "-o".into(),
            "AllowTcpForwarding=local".into(),
            "-o".into(),
            format!("PermitOpen=127.0.0.1:{port}"),
        ],
        (None, true) => vec!["-o".to_owned(), "AllowTcpForwarding=yes".into()],
        (None, false) => vec!["-o".to_owned(), "DisableForwarding=yes".into()],
    };
    let mut server = Sshd(
        Command::new("sudo")
            .args(["-n", "--", "/usr/bin/timeout", "45s", "/usr/sbin/sshd"])
            .args(["-D", "-e", "-f", "/dev/null", "-p", &port.to_string()])
            .arg("-h")
            .arg(dir.join("host"))
            .args(
                dir.join("host_rsa")
                    .is_file()
                    .then(|| ["-h".into(), dir.join("host_rsa").into_os_string()])
                    .into_iter()
                    .flatten(),
            )
            .arg("-o")
            .arg("ListenAddress=127.0.0.1")
            .arg("-o")
            .arg(format!("PidFile={}", dir.join("sshd.pid").display()))
            .arg("-o")
            .arg(format!(
                "AuthorizedKeysFile={}",
                dir.join("user.pub").display()
            ))
            .arg("-o")
            .arg(format!("AllowUsers={username}"))
            .args([
                "-o",
                "StrictModes=no",
                "-o",
                "UsePAM=yes",
                "-o",
                "PasswordAuthentication=no",
                "-o",
                "KbdInteractiveAuthentication=no",
                "-o",
                "PermitRootLogin=no",
                "-o",
                "AllowAgentForwarding=no",
                "-o",
                "GatewayPorts=no",
                "-o",
                "LogLevel=VERBOSE",
            ])
            .args(sftp_args.into_iter().flat_map(|args| {
                [
                    "-o".to_owned(),
                    format!("Subsystem=sftp internal-sftp{args}"),
                ]
            }))
            .args(forwarding)
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "fixture sshd exited"
        );
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return (server, port);
        }
        assert!(
            Instant::now() < deadline,
            "fixture sshd did not open its loopback socket"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[track_caller]
fn next(connection: &mut Connection) -> Event {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match connection.events.try_recv() {
            Ok(event) => return event,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
            Err(error) => panic!("event channel closed: {error}"),
        }
        assert!(Instant::now() < deadline, "SSH event timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_line(connection: &mut Connection, needle: &str) {
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        match connection.events.try_recv() {
            Ok(Event::Output(bytes)) => {
                output.extend(bytes);
                let text = String::from_utf8_lossy(&output).replace('\r', "");
                if text.lines().any(|line| line == needle) {
                    return;
                }
            }
            Ok(Event::Closed(result)) => {
                panic!("shell closed before producing {needle:?}: {result:?}")
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                thread::sleep(Duration::from_millis(10))
            }
            _ => panic!("unexpected SSH event while reading shell output"),
        }
    }
    panic!(
        "missing {needle:?} in {:?}",
        String::from_utf8_lossy(&output)
    );
}

#[track_caller]
fn file_result(mut request: regulus_ssh::files::Request) -> Result<Response, FileError> {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match request.result.try_recv() {
            Ok(result) => return result,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(error) => panic!("file result channel closed: {error}"),
        }
        assert!(Instant::now() < deadline, "file operation timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

fn exercise_file_channels(root: &Path, connection: &mut Connection) {
    const PROTOCOLS: &[Protocol] = &[
        Protocol::Sftp,
        #[cfg(feature = "scp")]
        Protocol::Scp,
    ];

    let request = |command| file_result(connection.files.request(command).unwrap());
    let parent = root.join("remote").display().to_string();
    request(FileCommand::MakeDir(parent.clone())).unwrap();
    let remote = format!("{parent}/arquivo '1'");
    let source = root.join("source");
    let data = (0..=255_u8).cycle().take(131_074).collect::<Vec<_>>();
    fs::write(&source, &data).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
    for &protocol in PROTOCOLS {
        let upload = || FileCommand::Upload {
            protocol,
            local: source.clone(),
            remote: remote.clone(),
            overwrite: false,
        };
        request(upload()).unwrap();
        assert_eq!(
            fs::metadata(&remote).unwrap().permissions().mode() & 0o777,
            0o600
        );
        if protocol == Protocol::Sftp {
            assert!(request(upload()).is_err(), "SFTP upload must not overwrite");
        }
        let Response::Directory(listing) = request(FileCommand::List(parent.clone())).unwrap()
        else {
            panic!("expected remote listing");
        };
        assert_eq!(listing.path, parent);
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "arquivo '1'");
        assert_eq!(listing.entries[0].size, Some(data.len() as u64));
        assert!(listing.entries[0].modified.is_some());

        let local = root.join("download");
        let download = || FileCommand::Download {
            protocol,
            remote: remote.clone(),
            local: local.clone(),
            overwrite: false,
        };
        let mut cancelled = connection.files.request(download()).unwrap();
        cancelled.cancel();
        assert!(matches!(file_result(cancelled), Err(FileError::Cancelled)));
        assert!(!local.exists());
        let transfer = connection.files.request(download()).unwrap();
        let progress = transfer.progress.clone();
        file_result(transfer).unwrap();
        assert_eq!(progress.borrow().bytes, data.len() as u64);
        assert_eq!(fs::read(&local).unwrap(), data);
        assert!(request(download()).is_err(), "download must not overwrite");
        assert_eq!(fs::read(&local).unwrap(), data);
        if protocol == Protocol::Sftp {
            fs::write(&remote, b"remote original").unwrap();
            assert!(matches!(
                request(upload()),
                Err(FileError::DestinationExists(_))
            ));
            assert_eq!(fs::read(&remote).unwrap(), b"remote original");
            request(FileCommand::Upload {
                protocol,
                local: source.clone(),
                remote: remote.clone(),
                overwrite: true,
            })
            .unwrap();
            assert_eq!(fs::read(&remote).unwrap(), data);
            fs::write(&local, b"local original").unwrap();
            assert!(matches!(
                request(download()),
                Err(FileError::DestinationExists(_))
            ));
            assert_eq!(fs::read(&local).unwrap(), b"local original");
            request(FileCommand::Download {
                protocol,
                local: local.clone(),
                remote: remote.clone(),
                overwrite: true,
            })
            .unwrap();
            assert_eq!(fs::read(&local).unwrap(), data);
        }
        fs::remove_file(local).unwrap();

        let renamed = format!("{parent}/renamed");
        request(FileCommand::Rename {
            from: remote.clone(),
            to: renamed.clone(),
        })
        .unwrap();
        assert!(!Path::new(&remote).exists());
        request(FileCommand::Remove {
            path: renamed,
            directory: false,
        })
        .unwrap();
    }
    #[cfg(feature = "scp")]
    {
        fs::create_dir(&remote).unwrap();
        let nested = Path::new(&remote).join("arquivo '1'");
        fs::write(&nested, b"keep this file").unwrap();
        let nested_upload = FileCommand::Upload {
            protocol: Protocol::Scp,
            local: source,
            remote: remote.clone(),
            overwrite: false,
        };
        assert!(request(nested_upload).is_err());
        assert_eq!(fs::read(nested).unwrap(), b"keep this file");
        fs::remove_dir_all(remote).unwrap();
    }

    let fifo = format!("{parent}/fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    assert!(matches!(
        request(FileCommand::Download {
            protocol: Protocol::Sftp,
            remote: fifo.clone(),
            local: root.join("fifo-download"),
            overwrite: false,
        }),
        Err(FileError::InvalidPath)
    ));
    assert!(matches!(
        request(FileCommand::List(parent.clone())),
        Ok(Response::Directory(_))
    ));
    fs::remove_file(fifo).unwrap();

    let virtual_file = "/proc/version";
    assert_eq!(fs::metadata(virtual_file).unwrap().len(), 0);
    let local = root.join("proc-version");
    request(FileCommand::Download {
        protocol: Protocol::Sftp,
        remote: virtual_file.into(),
        local: local.clone(),
        overwrite: false,
    })
    .unwrap();
    assert_eq!(fs::read(local).unwrap(), fs::read(virtual_file).unwrap());

    request(FileCommand::Remove {
        path: parent.clone(),
        directory: true,
    })
    .unwrap();
    assert!(!Path::new(&parent).exists());
    assert!(connection.input(b"printf '\\nregulus-%s\\n' files-done\r".to_vec()));
    wait_for_line(connection, "regulus-files-done");
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_encrypted_key_shell_resize_and_host_key_verification() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    make_key(&root.join("host"), "");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "rsa", "-b", "2048", "-N", "", "-f"])
            .arg(root.join("host_rsa"))
            .status()
            .unwrap()
            .success()
    );
    make_key(&root.join("user"), PASSPHRASE);
    let user = username();
    assert_ne!(user, "root", "run the test as a non-root login user");
    let (_server, port) = start_server(root, &user, None, false, Some(""));
    let client = SshClient::new().unwrap();
    let paths = KnownHosts {
        openssh: None,
        regulus: root.join("known_hosts"),
    };
    let settings = SshSettings {
        connection: ConnectionSettings {
            host: "127.0.0.1".into(),
            port,
            username: Some(user),
        },
        auth: SshAuth::Key {
            key_path: root.join("user"),
        },
        keepalive_seconds: 30,
        startup_command: None,
        jump_hosts: Vec::new(),
        tunnels: Vec::new(),
    };
    let connect = || {
        client.connect(
            settings.clone(),
            SshOptions {
                compression: true,
                remote_monitor: true,
            },
            None,
            paths.clone(),
            Size::default(),
            || {},
        )
    };
    let mut connection = connect();
    match next(&mut connection) {
        Event::VerifyHost {
            host,
            fingerprint,
            reply,
        } => {
            assert_eq!(host, format!("[127.0.0.1]:{port}"));
            assert!(fingerprint.starts_with("SHA256:"));
            assert!(reply.send(Trust::Once).is_ok());
        }
        Event::Closed(result) => panic!("connection closed before verification: {result:?}"),
        _ => panic!("expected unknown host verification"),
    }
    match next(&mut connection) {
        Event::Passphrase { reply, .. } => {
            assert!(reply.send(Some(Zeroizing::new(PASSPHRASE.into()))).is_ok())
        }
        _ => panic!("expected encrypted key prompt"),
    }
    loop {
        match next(&mut connection) {
            Event::Connected { compressed } => {
                assert!(compressed, "expected delayed compression with OpenSSH");
                break;
            }
            Event::Output(_) => {}
            Event::Closed(result) => panic!("failed opening shell: {result:?}"),
            _ => panic!("unexpected SSH prompt opening shell"),
        }
    }
    assert!(
        !paths.regulus.exists(),
        "accept once must not persist the key"
    );
    wait_for_monitor(&mut connection);
    assert!(connection.input(b"printf '\\nregulus-%s\\n' sshd\r".to_vec()));
    wait_for_line(&mut connection, "regulus-sshd");
    connection.resize(Size {
        cols: 91,
        rows: 37,
        width: 0,
        height: 0,
    });
    assert!(connection.input(b"i=0; while [ \"$(stty size)\" != \"37 91\" ] && [ \"$i\" -lt 25 ]; do i=$((i+1)); sleep .1; done; printf '\\n'; stty size\r".to_vec()));
    wait_for_line(&mut connection, "37 91");
    exercise_file_channels(root, &mut connection);
    drop(connection);

    let mut reconnect = connect();
    match next(&mut reconnect) {
        Event::VerifyHost { reply, .. } => assert!(reply.send(Trust::Always).is_ok()),
        _ => panic!("accept once must not trust a new connection"),
    }
    assert!(matches!(next(&mut reconnect), Event::Passphrase { .. }));
    assert!(paths.regulus.is_file());
    drop(reconnect);
    let mut trusted = connect();
    assert!(matches!(next(&mut trusted), Event::Passphrase { .. }));
    drop(trusted);

    let rsa_key = fs::read_to_string(root.join("host_rsa.pub")).unwrap();
    fs::write(&paths.regulus, format!("[127.0.0.1]:{port} {rsa_key}")).unwrap();
    assert!(
        matches!(next(&mut connect()), Event::Passphrase { .. }),
        "a pinned RSA key must win over unpinned Ed25519"
    );

    let wrong_key = fs::read_to_string(root.join("user.pub")).unwrap();
    fs::write(&paths.regulus, format!("[127.0.0.1]:{port} {wrong_key}")).unwrap();
    assert!(matches!(
        next(&mut connect()),
        Event::Closed(Err(SshError::HostChanged(_)))
    ));
}

fn wait_for_monitor(connection: &mut Connection) {
    loop {
        match next(connection) {
            Event::Monitor(Some(sample)) => {
                assert!(sample.uptime.is_some());
                assert!(sample.memory.is_some());
                break;
            }
            Event::Output(_) => {}
            _ => panic!("expected Linux metrics while the shell is open"),
        }
    }
}

fn jump_fixture(dir: &Path, username: &str, next_hop: Option<u16>) -> (Sshd, Endpoint) {
    sftp_fixture(dir, username, next_hop, Some(""))
}

fn sftp_fixture(
    dir: &Path,
    username: &str,
    next_hop: Option<u16>,
    sftp_args: Option<&str>,
) -> (Sshd, Endpoint) {
    make_key(&dir.join("host"), "");
    make_key(&dir.join("user"), PASSPHRASE);
    let (server, port) = start_server(dir, username, next_hop, false, sftp_args);
    let endpoint = Endpoint {
        shared_key: None,
        prompt_for_password: false,
        settings: SshSettings {
            connection: ConnectionSettings {
                host: "127.0.0.1".into(),
                port,
                username: Some(username.into()),
            },
            auth: SshAuth::Key {
                key_path: dir.join("user"),
            },
            keepalive_seconds: 30,
            startup_command: None,
            jump_hosts: Vec::new(),
            tunnels: Vec::new(),
        },
        password: None,
    };
    (server, endpoint)
}

fn accept_jump(connection: &mut Connection, port: u16) {
    let expected = format!("[127.0.0.1]:{port}");
    match next(connection) {
        Event::VerifyHost { host, reply, .. } => {
            assert_eq!(host, expected);
            assert!(reply.send(Trust::Always).is_ok());
        }
        Event::Closed(result) => {
            panic!("connection closed before verifying {expected}: {result:?}")
        }
        _ => panic!("expected verification for {expected}"),
    }
    match next(connection) {
        Event::Passphrase { host, reply } => {
            assert_eq!(host, expected);
            assert!(reply.send(Some(Zeroizing::new(PASSPHRASE.into()))).is_ok());
        }
        Event::Closed(result) => {
            panic!("connection closed before authenticating {expected}: {result:?}")
        }
        _ => panic!("expected passphrase for {expected}"),
    }
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_runs_startup_command_on_every_connection_and_keeps_shell_open() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, mut destination) = jump_fixture(dir.path(), &username(), None);
    destination.settings.startup_command = Some("printf '\\nregulus-%s\\n' startup".into());
    let paths = KnownHosts {
        openssh: None,
        regulus: dir.path().join("known_hosts"),
    };
    let client = SshClient::new().unwrap();
    for _ in 0..2 {
        let mut connection = client.connect(
            destination.settings.clone(),
            SshOptions::default(),
            None,
            paths.clone(),
            Size::default(),
            || {},
        );
        match next(&mut connection) {
            Event::VerifyHost { reply, .. } => assert!(reply.send(Trust::Once).is_ok()),
            _ => panic!("expected host verification"),
        }
        match next(&mut connection) {
            Event::Passphrase { reply, .. } => {
                assert!(reply.send(Some(Zeroizing::new(PASSPHRASE.into()))).is_ok());
            }
            _ => panic!("expected encrypted key prompt"),
        }
        loop {
            match next(&mut connection) {
                Event::Connected { .. } => break,
                Event::Output(_) => {}
                Event::Closed(result) => panic!("failed opening shell: {result:?}"),
                _ => panic!("unexpected event opening shell"),
            }
        }
        wait_for_line(&mut connection, "regulus-startup");
        assert!(connection.input(b"printf '\\nregulus-%s\\n' interactive\r".to_vec()));
        wait_for_line(&mut connection, "regulus-interactive");
    }
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_sftp_uploads_to_two_destinations_independently() {
    let writable = tempfile::tempdir().unwrap();
    let readonly = tempfile::tempdir().unwrap();
    let (_writable_server, writable_host) =
        sftp_fixture(writable.path(), &username(), None, Some(""));
    let (_readonly_server, readonly_host) =
        sftp_fixture(readonly.path(), &username(), None, Some(" -R"));
    let disabled = tempfile::tempdir().unwrap();
    let (_disabled_server, disabled_host) = sftp_fixture(disabled.path(), &username(), None, None);
    let client = SshClient::new().unwrap();
    let connect = |endpoint: Endpoint, root: &Path| {
        let mut connection = client.connect(
            endpoint.settings,
            SshOptions::default(),
            None,
            KnownHosts {
                openssh: None,
                regulus: root.join("known_hosts"),
            },
            Size::default(),
            || {},
        );
        loop {
            match next(&mut connection) {
                Event::VerifyHost { reply, .. } => assert!(reply.send(Trust::Always).is_ok()),
                Event::Passphrase { reply, .. } => {
                    assert!(reply.send(Some(Zeroizing::new(PASSPHRASE.into()))).is_ok())
                }
                Event::Connected { .. } => return connection,
                Event::Closed(result) => panic!("SSH connection failed: {result:?}"),
                Event::Output(_) => {}
                _ => panic!("unexpected SSH event"),
            }
        }
    };
    let good = connect(writable_host, writable.path());
    let bad = connect(readonly_host, readonly.path());
    let source = writable.path().join("source");
    let good_target = writable.path().join("target");
    let bad_target = readonly.path().join("target");
    fs::write(&source, b"multi-transfer").unwrap();
    let upload = |target: &Path| {
        FileCommand::Upload {
            protocol: Protocol::Sftp,
            local: source.clone(),
            remote: target.display().to_string(),
            overwrite: false,
        }
        .resumable()
    };
    let failing = bad.files.request(upload(&bad_target)).unwrap();
    let successful = good.files.request(upload(&good_target)).unwrap();
    let good_progress = successful.progress.clone();
    let bad_progress = failing.progress.clone();
    assert!(file_result(failing).is_err());
    assert!(matches!(file_result(successful), Ok(Response::Done)));
    assert_eq!(good_progress.borrow().bytes, 14);
    assert_eq!(bad_progress.borrow().bytes, 0);
    assert_eq!(fs::read(good_target).unwrap(), b"multi-transfer");
    assert!(!bad_target.exists());

    let mut no_sftp = connect(disabled_host, disabled.path());
    let refused_target = disabled.path().join("target");
    let refused = no_sftp.files.request(upload(&refused_target)).unwrap();
    let error = file_result(refused).err().expect("SFTP must be refused");
    assert!(no_sftp.input(b"printf '\\nregulus-%s\\n' shell-still-open\r".to_vec()));
    wait_for_line(&mut no_sftp, "regulus-shell-still-open");
    assert!(
        !regulus_ssh::files::is_connection_error(&error),
        "{error:?}"
    );
    assert!(!refused_target.exists());
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_recursive_sftp_and_resume_after_disconnect() {
    use regulus_ssh::files::Resume;
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_server, endpoint) =
        sftp_fixture(root, &username(), None, Some(" -u 027 -P setstat,fsetstat"));
    let client = SshClient::new().unwrap();
    let connect = |endpoint: &Endpoint| {
        let port = endpoint.settings.connection.port;
        let mut connection = client.connect(
            endpoint.settings.clone(),
            SshOptions::default(),
            None,
            KnownHosts {
                openssh: None,
                regulus: root.join("known_hosts"),
            },
            Size::default(),
            || {},
        );
        loop {
            match next(&mut connection) {
                Event::VerifyHost { reply, .. } => assert!(reply.send(Trust::Always).is_ok()),
                Event::Passphrase { reply, .. } => {
                    assert!(reply.send(Some(Zeroizing::new(PASSPHRASE.into()))).is_ok())
                }
                Event::Connected { .. } => break,
                Event::Closed(result) => panic!("connection to {port} failed: {result:?}"),
                Event::Output(_) => {}
                _ => panic!("unexpected SSH event"),
            }
        }
        connection
    };
    let request =
        |connection: &Connection, command| file_result(connection.files.request(command).unwrap());
    let mut connection = connect(&endpoint);
    let source = root.join("source");
    let remote = root.join("remote");
    let local = root.join("local");
    fs::create_dir_all(source.join("nested/empty")).unwrap();
    fs::write(source.join("nested/file"), b"contents").unwrap();
    fs::set_permissions(
        source.join("nested/file"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(source.join("collision"), b"file").unwrap();
    fs::write(source.join("denied"), b"secret").unwrap();
    fs::set_permissions(source.join("denied"), fs::Permissions::from_mode(0o000)).unwrap();
    symlink("nested", source.join("source-link")).unwrap();
    fs::create_dir_all(remote.join("collision")).unwrap();
    let folder = |local, remote: &Path, upload| FileCommand::SftpFolder {
        local,
        remote: remote.display().to_string(),
        upload,
    };
    let Response::Folder(items) =
        request(&connection, folder(source.clone(), &remote, true)).unwrap()
    else {
        panic!("expected folder plan");
    };
    for (name, item) in items {
        if name == "source-link" {
            assert!(matches!(item, Err(FileError::SkippedLink)));
        } else if name == "collision" {
            assert!(matches!(
                request(&connection, item.unwrap()),
                Err(FileError::InvalidPath)
            ));
        } else if name == "denied" {
            assert!(
                matches!(request(&connection, item.unwrap()), Err(FileError::Io(e)) if e.kind() == std::io::ErrorKind::PermissionDenied)
            );
        } else {
            let command = item.unwrap();
            request(&connection, command.clone()).unwrap();
            assert!(matches!(
                request(&connection, command.clone()),
                Err(FileError::DestinationExists(_))
            ));
            let FileCommand::SftpTransfer {
                local,
                remote,
                upload,
                resume,
                ..
            } = command
            else {
                panic!("expected file transfer");
            };
            assert_eq!(
                fs::metadata(&remote).unwrap().permissions().mode() & 0o777,
                0o640
            );
            fs::set_permissions(&remote, fs::Permissions::from_mode(0o600)).unwrap();
            request(
                &connection,
                FileCommand::SftpTransfer {
                    local,
                    remote: remote.clone(),
                    upload,
                    resume,
                    overwrite: true,
                },
            )
            .unwrap();
            assert_eq!(
                fs::metadata(remote).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
    }
    assert!(!remote.join("source-link").exists());
    assert!(remote.join("nested/empty").is_dir());
    assert_eq!(
        fs::metadata(remote.join("nested"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    symlink("nested", remote.join("remote-link")).unwrap();
    fs::create_dir(&local).unwrap();
    symlink(source.join("nested"), local.join("collision")).unwrap();
    let Response::Folder(items) =
        request(&connection, folder(local.clone(), &remote, false)).unwrap()
    else {
        panic!("expected folder plan");
    };
    for (name, item) in items {
        if name == "remote-link" {
            assert!(matches!(item, Err(FileError::SkippedLink)));
        } else if name == "collision" {
            assert!(matches!(item, Err(FileError::InvalidPath)));
        } else {
            request(&connection, item.unwrap()).unwrap();
        }
    }
    assert!(local.join("nested/empty").is_dir());
    assert_eq!(fs::read(local.join("nested/file")).unwrap(), b"contents");
    assert!(!local.join("remote-link").exists());

    let large = root.join("large");
    let size = 16 * 1024 * 1024;
    fs::File::create(&large).unwrap().set_len(size).unwrap();
    for (upload, change, expected) in [
        (false, false, "Retomado"),
        (false, true, "Reiniciado"),
        (true, true, "Reiniciado"),
        (true, false, "Retomado"),
    ] {
        let read_only = upload && !change;
        if read_only {
            fs::set_permissions(&large, fs::Permissions::from_mode(0o400)).unwrap();
        }
        let target = if upload {
            remote.join("large")
        } else {
            local.join("large")
        };
        let source_remote = large.display().to_string();
        let resume = Resume::default();
        let command = FileCommand::SftpTransfer {
            local: if upload {
                large.clone()
            } else {
                target.clone()
            },
            remote: if upload {
                target.display().to_string()
            } else {
                source_remote
            },
            upload,
            overwrite: false,
            resume: resume.clone(),
        };
        let mut request_active = connection.files.request(command.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let checkpoint = loop {
            let bytes = request_active.progress.borrow().bytes;
            if bytes > 0 {
                assert!(bytes < size, "must interrupt during the copy");
                break bytes;
            }
            assert!(Instant::now() < deadline, "transfer did not start");
            thread::sleep(Duration::from_millis(1));
        };
        drop(connection);
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match request_active.result.try_recv() {
                Ok(Err(_)) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => break,
                Ok(Ok(_)) => panic!("interrupted transfer completed"),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "interrupted request did not close"
                    );
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
        assert!(
            !target.exists(),
            "interrupted transfer published its partial"
        );
        if change {
            fs::OpenOptions::new()
                .append(true)
                .open(&large)
                .unwrap()
                .write_all(b"changed")
                .unwrap();
        }
        if read_only {
            let partial = fs::read_dir(&remote)
                .unwrap()
                .filter_map(|entry| {
                    let entry = entry.unwrap();
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".regulus-")
                        .then_some(entry.path())
                })
                .next()
                .expect("remote partial");
            let metadata = fs::metadata(&partial).unwrap();
            assert!(metadata.len() >= checkpoint);
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
            // Drop any unacknowledged tail to exercise the exact-offset resume path.
            fs::OpenOptions::new()
                .write(true)
                .open(partial)
                .unwrap()
                .set_len(checkpoint)
                .unwrap();
        }
        connection = connect(&endpoint);
        request(&connection, command).unwrap();
        assert_eq!(resume.status(), Some(expected));
        assert_eq!(fs::read(&target).unwrap(), fs::read(&large).unwrap());
        if read_only {
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_file(target).unwrap();
    }
    let target = local.join("cancelled");
    let mut active = connection
        .files
        .request(
            FileCommand::Download {
                protocol: Protocol::Sftp,
                remote: large.display().to_string(),
                local: target.clone(),
                overwrite: false,
            }
            .resumable(),
        )
        .unwrap();
    active.cancel();
    assert!(matches!(file_result(active), Err(FileError::Cancelled)));
    assert!(!target.exists());

    let private_server_dir = tempfile::tempdir().unwrap();
    let (_private_server, private_endpoint) = sftp_fixture(
        private_server_dir.path(),
        &username(),
        None,
        Some(" -u 022 -P setstat,fsetstat"),
    );
    let private_source = source.join("private");
    let private_target = remote.join("private");
    fs::write(&private_source, b"private").unwrap();
    fs::set_permissions(&private_source, fs::Permissions::from_mode(0o600)).unwrap();
    request(
        &connect(&private_endpoint),
        FileCommand::SftpTransfer {
            local: private_source,
            remote: private_target.display().to_string(),
            upload: true,
            overwrite: false,
            resume: Resume::default(),
        },
    )
    .unwrap();
    assert_eq!(
        fs::metadata(private_target).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_authenticates_with_shared_key_without_the_original_file() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, mut endpoint) = jump_fixture(dir.path(), &username(), None);
    let path = dir.path().join("user");
    endpoint.shared_key = Some(regulus_ssh::SharedKey {
        private_key: Zeroizing::new(fs::read_to_string(&path).unwrap()),
        passphrase: Some(Zeroizing::new(PASSPHRASE.into())),
    });
    fs::remove_file(path).unwrap();
    endpoint.settings.auth = SshAuth::Password;
    let client = SshClient::new().unwrap();
    let mut connection = client.connect_via(
        endpoint,
        Vec::new(),
        SshOptions::default(),
        KnownHosts {
            openssh: None,
            regulus: dir.path().join("known_hosts"),
        },
        Size::default(),
        || {},
    );
    match next(&mut connection) {
        Event::VerifyHost { reply, .. } => assert!(reply.send(Trust::Once).is_ok()),
        _ => panic!("expected host verification"),
    }
    loop {
        match next(&mut connection) {
            Event::Connected { .. } => break,
            Event::Output(_) => {}
            Event::Closed(result) => panic!("failed opening shell: {result:?}"),
            _ => panic!("unexpected prompt for a key already held in memory"),
        }
    }
    assert!(connection.input(b"printf '\\nregulus-%s\\n' shared-key\r".to_vec()));
    wait_for_line(&mut connection, "regulus-shared-key");
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_connects_through_two_jump_hosts() {
    let username = username();
    let (first, middle, target, client_dir) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (_target, destination) = jump_fixture(target.path(), &username, None);
    let target_port = destination.settings.connection.port;
    let (_middle, second) = jump_fixture(middle.path(), &username, Some(target_port));
    let middle_port = second.settings.connection.port;
    let (_first, first) = jump_fixture(first.path(), &username, Some(middle_port));
    let first_port = first.settings.connection.port;
    let paths = KnownHosts {
        openssh: None,
        regulus: client_dir.path().join("known_hosts"),
    };
    let client = SshClient::new().unwrap();
    let mut connection = client.connect_via(
        destination,
        vec![first, second],
        SshOptions {
            remote_monitor: true,
            ..Default::default()
        },
        paths.clone(),
        Size::default(),
        || {},
    );
    for port in [first_port, middle_port, target_port] {
        accept_jump(&mut connection, port);
    }
    loop {
        match next(&mut connection) {
            Event::Connected { compressed } => {
                assert!(!compressed);
                break;
            }
            Event::Output(_) => {}
            Event::Closed(result) => panic!("failed opening shell: {result:?}"),
            _ => panic!("unexpected event before shell opened"),
        }
    }
    wait_for_monitor(&mut connection);
    assert!(matches!(
        file_result(
            connection
                .files
                .request(FileCommand::List(".".into()))
                .unwrap()
        ),
        Ok(Response::Directory(_))
    ));
    assert!(connection.input(b"printf '\\nregulus-%s\\n' jump-chain\r".to_vec()));
    wait_for_line(&mut connection, "regulus-jump-chain");
    assert_eq!(
        fs::read_to_string(paths.regulus).unwrap().lines().count(),
        3
    );
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_rejects_changed_key_on_intermediate_jump() {
    let username = username();
    let (first, middle, target, client_dir) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (_target, destination) = jump_fixture(target.path(), &username, None);
    let (_middle, second) = jump_fixture(
        middle.path(),
        &username,
        Some(destination.settings.connection.port),
    );
    let middle_port = second.settings.connection.port;
    let (_first, first_hop) = jump_fixture(first.path(), &username, Some(middle_port));
    let first_port = first_hop.settings.connection.port;
    let paths = KnownHosts {
        openssh: None,
        regulus: client_dir.path().join("known_hosts"),
    };
    let wrong_key = fs::read_to_string(first.path().join("host.pub")).unwrap();
    let token = format!("[127.0.0.1]:{middle_port}");
    fs::write(&paths.regulus, format!("{token} {wrong_key}")).unwrap();
    let client = SshClient::new().unwrap();
    let mut connection = client.connect_via(
        destination,
        vec![first_hop, second],
        SshOptions::default(),
        paths,
        Size::default(),
        || {},
    );
    accept_jump(&mut connection, first_port);
    match next(&mut connection) {
        Event::Closed(Err(SshError::Jump { source, .. })) => {
            assert!(matches!(*source, SshError::HostChanged(host) if host == token));
        }
        Event::Closed(result) => panic!("expected intermediate host key rejection, got {result:?}"),
        _ => panic!("intermediate key mismatch must stop before authentication"),
    }
}

fn loopback_socket() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

fn tcp_client(port: u16) -> TcpStream {
    let stream =
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(3))
            .unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
}

fn echo(stream: &mut TcpStream) {
    for message in [b"regulus", b"tunnels"] {
        stream.write_all(message).unwrap();
        let mut response = [0; 7];
        stream.read_exact(&mut response).unwrap();
        assert_eq!(&response, message);
    }
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_tunnels_forward_local_remote_and_socks5_until_disconnect() {
    check_tunnels(false);
}

#[test]
#[ignore = "requires openssh-server, ssh-keygen and permission to launch the fixture with sudo -n"]
fn localhost_tunnels_forward_local_remote_and_socks5_through_a_jump() {
    check_tunnels(true);
}

fn check_tunnels(via_jump: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    make_key(&root.join("host"), "");
    make_key(&root.join("host_rsa"), "");
    make_key(&root.join("user"), "");
    let user = username();
    let (_server, ssh_port) = start_server(root, &user, None, true, Some(""));
    let jump_dir = via_jump.then(|| tempfile::tempdir().unwrap());
    let (jump_server, jumps) = match &jump_dir {
        Some(dir) => {
            let (server, endpoint) = jump_fixture(dir.path(), &user, Some(ssh_port));
            (Some(server), vec![endpoint])
        }
        None => (None, Vec::new()),
    };
    let jump_port = jumps.first().map(|jump| jump.settings.connection.port);
    let _jump_server = jump_server;
    let destination = loopback_socket();
    let target = destination.local_addr().unwrap().port();
    destination.set_nonblocking(true).unwrap();
    let echo_task = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        for index in 0..3 {
            let mut stream = loop {
                match destination.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "no connection reached the echo server"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("echo accept: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            for _ in 0..2 {
                let mut message = [0; 7];
                stream.read_exact(&mut message).unwrap();
                stream.write_all(&message).unwrap();
            }
            if index == 2 {
                assert_eq!(
                    stream.read(&mut [0]).unwrap(),
                    0,
                    "disconnect must close the open tunnel"
                );
            }
        }
    });
    let occupied = loopback_socket();
    let occupied_port = occupied.local_addr().unwrap().port();
    let reserved = [loopback_socket(), loopback_socket(), loopback_socket()];
    let [local, remote, socks] = reserved
        .each_ref()
        .map(|socket| socket.local_addr().unwrap().port());
    let host = || "127.0.0.1".to_owned();
    let rules = [
        (
            local,
            SshTunnelKind::Local {
                host: host(),
                port: target,
            },
        ),
        (
            remote,
            SshTunnelKind::Remote {
                host: host(),
                port: target,
            },
        ),
        (socks, SshTunnelKind::Dynamic),
        (occupied_port, SshTunnelKind::Dynamic),
        (
            occupied_port,
            SshTunnelKind::Remote {
                host: host(),
                port: target,
            },
        ),
    ];
    let client = SshClient::new().unwrap();
    drop(reserved);
    let mut connection = client.connect_via(
        Endpoint {
            shared_key: None,
            prompt_for_password: false,
            settings: SshSettings {
                connection: ConnectionSettings {
                    host: host(),
                    port: ssh_port,
                    username: Some(user),
                },
                auth: SshAuth::Key {
                    key_path: root.join("user"),
                },
                keepalive_seconds: 30,
                startup_command: None,
                jump_hosts: Vec::new(),
                tunnels: rules
                    .into_iter()
                    .map(|(listen_port, kind)| SshTunnel { listen_port, kind })
                    .collect(),
            },
            password: None,
        },
        jumps,
        SshOptions {
            compression: true,
            remote_monitor: via_jump,
        },
        KnownHosts {
            openssh: None,
            regulus: root.join("known_hosts"),
        },
        Size::default(),
        || {},
    );
    if let Some(port) = jump_port {
        accept_jump(&mut connection, port);
    }
    let mut statuses = [false; 5];
    let mut monitor_ready = !via_jump;
    while !monitor_ready || statuses.iter().any(|seen| !seen) {
        match next(&mut connection) {
            Event::VerifyHost { reply, .. } => reply.send(Trust::Once).ok().unwrap(),
            Event::Connected { compressed } => assert!(compressed),
            Event::Output(_) => {}
            Event::Monitor(Some(sample)) if via_jump => {
                assert!(sample.uptime.is_some());
                assert!(sample.memory.is_some());
                monitor_ready = true;
            }
            Event::Tunnel {
                index,
                error,
                reported_port,
            } => {
                assert_eq!(
                    reported_port, None,
                    "fixed-port OpenSSH reply has no port payload"
                );
                match index {
                    0..=2 => assert!(error.is_none(), "{error:?}"),
                    3 => assert!(error.unwrap().contains("em uso")),
                    4 => assert!(error.unwrap().contains("ocupada")),
                    _ => panic!("unexpected tunnel index: {index}"),
                }
                statuses[index] = true;
            }
            Event::Closed(result) => panic!("session closed during tunnel setup: {result:?}"),
            _ => panic!("unexpected SSH event"),
        }
    }
    echo(&mut tcp_client(local));
    echo(&mut tcp_client(remote));

    let mut rejected = tcp_client(socks);
    rejected.write_all(&[5, 1, 2]).unwrap();
    let mut method = [0; 2];
    rejected.read_exact(&mut method).unwrap();
    assert_eq!(method, [5, 0xff]);
    let mut unsupported = tcp_client(socks);
    unsupported.write_all(&[5, 1, 0, 5, 3, 0, 1]).unwrap();
    unsupported.read_exact(&mut method).unwrap();
    assert_eq!(method, [5, 0]);
    let mut response = [0; 10];
    unsupported.read_exact(&mut response).unwrap();
    assert_eq!(response[1], 7);

    let mut proxy = tcp_client(socks);
    let mut request = vec![5, 1, 0, 5, 1, 0, 3, 9];
    request.extend(b"127.0.0.1");
    request.extend(target.to_be_bytes());
    proxy.write_all(&request).unwrap();
    proxy.read_exact(&mut method).unwrap();
    assert_eq!(method, [5, 0]);
    proxy.read_exact(&mut response).unwrap();
    assert_eq!(response[1], 0);
    echo(&mut proxy);

    assert!(connection.input(b"printf '\\nregulus-%s\\n' tunnels-alive\r".to_vec()));
    wait_for_line(&mut connection, "regulus-tunnels-alive");
    drop(connection);
    assert_eq!(proxy.read(&mut [0]).unwrap(), 0);
    echo_task.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    for port in [local, remote, socks] {
        loop {
            match TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => break,
                Err(error) => panic!("unexpected error checking closed port {port}: {error}"),
                Ok(_) => assert!(Instant::now() < deadline, "port {port} remained open"),
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}
