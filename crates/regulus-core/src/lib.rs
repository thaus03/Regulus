pub mod mobaxterm;
mod model;
mod storage;

pub use model::*;
pub use storage::{ConfigError, config_dir, write_atomic};
pub use uuid::Uuid;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_toml_has_no_sessions() {
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn local_wsl_session_round_trips_without_network_settings() {
        let target = SessionTarget::Wsl(WslSettings {
            distro: "Ubuntu-24.04".into(),
            username: None,
            directory: Some("/home/ana/meus projetos".into()),
        });
        assert!(target.connection().is_none());
        let config = Config {
            entries: vec![Entry::Session(Session {
                id: Uuid::new_v4(),
                name: "Ubuntu".into(),
                credential_id: None,
                named_credential_id: None,
                inherit_credential: false,
                prompt_for_password: false,
                target,
            })],
        };
        let encoded = config.to_toml().unwrap();
        assert!(encoded.contains("protocol = \"wsl\""));
        assert_eq!(Config::from_toml(&encoded).unwrap(), config);
    }

    #[test]
    fn ssh_and_rdp_sessions_round_trip() {
        let config = Config {
            entries: vec![Entry::Folder(Folder {
                default_credential_id: None,
                id: Uuid::new_v4(),
                name: "Infra".into(),
                entries: vec![
                    Entry::Session(Session {
                        id: Uuid::new_v4(),
                        name: "Servidor".into(),
                        credential_id: Some(Uuid::new_v4()),
                        named_credential_id: None,
                        inherit_credential: false,
                        prompt_for_password: false,
                        target: SessionTarget::Ssh(SshSettings {
                            connection: ConnectionSettings {
                                host: "ssh.example.test".into(),
                                port: 22,
                                username: Some("admin".into()),
                            },
                            auth: SshAuth::Key {
                                key_path: "/home/example/.ssh/id_ed25519".into(),
                            },
                            keepalive_seconds: 45,
                            compression: true,
                            startup_command: Some("tmux attach || tmux".into()),
                            remote_monitor: true,
                            jump_hosts: Vec::new(),
                            tunnels: vec![
                                SshTunnel {
                                    listen_port: 8111,
                                    kind: SshTunnelKind::Dynamic,
                                },
                                SshTunnel {
                                    listen_port: 8112,
                                    kind: SshTunnelKind::Local {
                                        host: "localhost".into(),
                                        port: 80,
                                    },
                                },
                                SshTunnel {
                                    listen_port: 8113,
                                    kind: SshTunnelKind::Remote {
                                        host: "localhost".into(),
                                        port: 443,
                                    },
                                },
                            ],
                        }),
                    }),
                    Entry::Folder(Folder {
                        default_credential_id: None,
                        id: Uuid::new_v4(),
                        name: "Remotos".into(),
                        entries: vec![Entry::Session(Session {
                            id: Uuid::new_v4(),
                            name: "Desktop".into(),
                            credential_id: None,
                            named_credential_id: None,
                            inherit_credential: false,
                            prompt_for_password: false,
                            target: SessionTarget::Rdp(RdpSettings {
                                connection: ConnectionSettings {
                                    host: "rdp.example.test".into(),
                                    port: 3389,
                                    username: Some("example".into()),
                                },
                                domain: Some("ACME".into()),
                            }),
                        })],
                    }),
                ],
            })],
        };

        let encoded = config.to_toml().unwrap();
        assert_eq!(Config::from_toml(&encoded).unwrap(), config);
        let legacy = Config::from_toml(
            &encoded
                .lines()
                .filter(|line| {
                    !line.starts_with("startup_command") && !line.starts_with("compression")
                })
                .collect::<Vec<_>>()
                .join("\n")
                .replace("remote_monitor = true", ""),
        )
        .unwrap();
        let Entry::Folder(folder) = &legacy.entries[0] else {
            panic!("expected folder")
        };
        let Entry::Session(session) = &folder.entries[0] else {
            panic!("expected session")
        };
        let SessionTarget::Ssh(settings) = &session.target else {
            panic!("expected SSH")
        };
        assert!(!settings.remote_monitor);
        assert!(!settings.compression);
        assert!(settings.startup_command.is_none());

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test/config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        Config::default().save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }

    #[test]
    fn resolves_ordered_nested_jumps_and_rejects_bad_references() {
        fn ssh(name: &str, jump_hosts: Vec<Uuid>) -> Session {
            Session {
                id: Uuid::new_v4(),
                name: name.into(),
                credential_id: None,
                named_credential_id: None,
                inherit_credential: false,
                prompt_for_password: false,
                target: SessionTarget::Ssh(SshSettings {
                    connection: ConnectionSettings {
                        host: format!("{name}.example.test"),
                        port: 22,
                        username: None,
                    },
                    auth: SshAuth::Agent,
                    keepalive_seconds: default_ssh_keepalive(),
                    compression: false,
                    startup_command: None,
                    jump_hosts,
                    remote_monitor: false,
                    tunnels: Vec::new(),
                }),
            }
        }
        let first = ssh("first", vec![]);
        let nested = ssh("nested", vec![]);
        let second = ssh("second", vec![nested.id]);
        let target = ssh("target", vec![first.id, second.id]);
        let config = Config {
            entries: vec![
                Entry::Folder(Folder {
                    default_credential_id: None,
                    id: Uuid::new_v4(),
                    name: "Infra".into(),
                    entries: vec![
                        Entry::Session(first.clone()),
                        Entry::Session(nested.clone()),
                    ],
                }),
                Entry::Session(second.clone()),
                Entry::Session(target.clone()),
            ],
        };
        let serialized = config.to_toml().unwrap();
        assert_eq!(Config::from_toml(&serialized).unwrap(), config);
        assert_eq!(
            resolve_jump_hosts(&config.entries, &target)
                .unwrap()
                .into_iter()
                .map(|session| session.id)
                .collect::<Vec<_>>(),
            [first.id, nested.id, second.id]
        );
        let cycle = ssh("cycle", vec![target.id]);
        let mut destination = target.clone();
        let SessionTarget::Ssh(settings) = &mut destination.target else {
            unreachable!()
        };
        settings.jump_hosts = vec![cycle.id];
        assert_eq!(
            resolve_jump_hosts(&[Entry::Session(cycle)], &destination),
            Err(JumpError::Cycle {
                id: target.id,
                name: target.name.clone()
            })
        );
        let missing = Uuid::new_v4();
        assert_eq!(
            resolve_jump_hosts(&[], &ssh("missing", vec![missing])),
            Err(JumpError::Invalid(missing))
        );
        let mut rdp = first.clone();
        rdp.target = SessionTarget::Rdp(RdpSettings {
            connection: rdp.target.connection().unwrap().clone(),
            domain: None,
        });
        assert_eq!(
            resolve_jump_hosts(&[Entry::Session(rdp)], &ssh("non-ssh", vec![first.id])),
            Err(JumpError::Invalid(first.id))
        );
        assert_eq!(
            resolve_jump_hosts(&config.entries, &ssh("repeat", vec![first.id, first.id])),
            Err(JumpError::Repeated {
                id: first.id,
                name: first.name
            })
        );
    }
}
