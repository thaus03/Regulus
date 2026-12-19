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
    fn ssh_and_rdp_sessions_round_trip() {
        let config = Config {
            entries: vec![Entry::Folder(Folder {
                id: Uuid::new_v4(),
                name: "Infra".into(),
                entries: vec![
                    Entry::Session(Session {
                        id: Uuid::new_v4(),
                        name: "Servidor".into(),
                        credential_id: Some(Uuid::new_v4()),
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
                        id: Uuid::new_v4(),
                        name: "Remotos".into(),
                        entries: vec![Entry::Session(Session {
                            id: Uuid::new_v4(),
                            name: "Desktop".into(),
                            credential_id: None,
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

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test/config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        Config::default().save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }
}
