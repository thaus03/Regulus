#![cfg(target_os = "linux")]

use std::{
    fs,
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use regulus_core::{ConnectionSettings, SshAuth, SshSettings};
use regulus_ssh::files::{Command as FileCommand, Error as FileError, Protocol, Response};
use regulus_ssh::{Connection, Endpoint, Event, KnownHosts, Size, SshClient, SshError, Trust};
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

fn start_server(dir: &Path, username: &str, next_hop: Option<u16>) -> (Sshd, u16) {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let forwarding = next_hop.map_or_else(
        || vec!["-o".to_owned(), "DisableForwarding=yes".into()],
        |port| {
            vec![
                "-o".into(),
                "AllowTcpForwarding=local".into(),
                "-o".into(),
                format!("PermitOpen=127.0.0.1:{port}"),
            ]
        },
    );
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
                "LogLevel=VERBOSE",
                "-o",
                "Subsystem=sftp internal-sftp",
            ])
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
    let (_server, port) = start_server(root, &user, None);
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
        remote_monitor: true,
        jump_hosts: Vec::new(),
    };
    let connect = || {
        client.connect(
            settings.clone(),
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
            Event::Connected => break,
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
    make_key(&dir.join("host"), "");
    make_key(&dir.join("user"), PASSPHRASE);
    let (server, port) = start_server(dir, username, next_hop);
    let endpoint = Endpoint {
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
            jump_hosts: Vec::new(),
            remote_monitor: false,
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
fn localhost_connects_through_two_jump_hosts() {
    let username = username();
    let (first, middle, target, client_dir) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (_target, mut destination) = jump_fixture(target.path(), &username, None);
    destination.settings.remote_monitor = true;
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
        paths.clone(),
        Size::default(),
        || {},
    );
    for port in [first_port, middle_port, target_port] {
        accept_jump(&mut connection, port);
    }
    loop {
        match next(&mut connection) {
            Event::Connected => break,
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
