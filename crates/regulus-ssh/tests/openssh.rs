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
use regulus_ssh::{Connection, Event, KnownHosts, Size, SshClient, SshError, Trust};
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

fn start_server(dir: &Path, username: &str, forwarding: bool) -> (Sshd, u16) {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let mut server = Sshd(
        Command::new("sudo")
            .args(["-n", "--", "/usr/bin/timeout", "45s", "/usr/sbin/sshd"])
            .args(["-D", "-e", "-f", "/dev/null", "-p", &port.to_string()])
            .arg("-h")
            .arg(dir.join("host"))
            .arg("-h")
            .arg(dir.join("host_rsa"))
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
                if forwarding {
                    "DisableForwarding=no"
                } else {
                    "DisableForwarding=yes"
                },
                "-o",
                "GatewayPorts=no",
                "-o",
                "LogLevel=VERBOSE",
                "-o",
                "Subsystem=sftp internal-sftp",
            ])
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
    let (_server, port) = start_server(root, &user, false);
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
        tunnels: Vec::new(),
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
        Event::Passphrase(reply) => {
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
    assert!(matches!(next(&mut reconnect), Event::Passphrase(_)));
    assert!(paths.regulus.is_file());
    drop(reconnect);
    let mut trusted = connect();
    assert!(matches!(next(&mut trusted), Event::Passphrase(_)));
    drop(trusted);

    let rsa_key = fs::read_to_string(root.join("host_rsa.pub")).unwrap();
    fs::write(&paths.regulus, format!("[127.0.0.1]:{port} {rsa_key}")).unwrap();
    assert!(
        matches!(next(&mut connect()), Event::Passphrase(_)),
        "a pinned RSA key must win over unpinned Ed25519"
    );

    let wrong_key = fs::read_to_string(root.join("user.pub")).unwrap();
    fs::write(&paths.regulus, format!("[127.0.0.1]:{port} {wrong_key}")).unwrap();
    assert!(matches!(
        next(&mut connect()),
        Event::Closed(Err(SshError::HostChanged(_)))
    ));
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
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    make_key(&root.join("host"), "");
    make_key(&root.join("host_rsa"), "");
    make_key(&root.join("user"), "");
    let user = username();
    let (_server, ssh_port) = start_server(root, &user, true);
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
    let mut connection = client.connect(
        SshSettings {
            connection: ConnectionSettings {
                host: host(),
                port: ssh_port,
                username: Some(user),
            },
            auth: SshAuth::Key {
                key_path: root.join("user"),
            },
            keepalive_seconds: 30,
            tunnels: rules
                .into_iter()
                .map(|(listen_port, kind)| SshTunnel { listen_port, kind })
                .collect(),
        },
        None,
        KnownHosts {
            openssh: None,
            regulus: root.join("known_hosts"),
        },
        Size::default(),
        || {},
    );
    let mut statuses = [false; 5];
    loop {
        match next(&mut connection) {
            Event::VerifyHost { reply, .. } => reply.send(Trust::Once).ok().unwrap(),
            Event::Connected | Event::Output(_) => {}
            Event::Tunnel { index, error } => {
                match index {
                    0..=2 => assert!(error.is_none(), "{error:?}"),
                    3 => assert!(error.unwrap().contains("em uso")),
                    4 => assert!(error.unwrap().contains("ocupada")),
                    _ => panic!("unexpected tunnel index: {index}"),
                }
                statuses[index] = true;
                if statuses.iter().all(|seen| *seen) {
                    break;
                }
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
