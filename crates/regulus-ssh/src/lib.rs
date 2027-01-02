pub mod files;
mod known_hosts;
pub mod monitor;
mod tunnels;

use std::{
    borrow::Cow,
    io,
    net::{Shutdown, TcpStream},
    sync::Arc,
    time::Duration,
};

pub use known_hosts::KnownHosts;
use known_hosts::{Verdict, host_token};
use regulus_core::{SshAuth, SshSettings};
use russh::{
    Channel, ChannelMsg, Disconnect, Names, client, compression,
    keys::{
        self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate,
        agent::client::{AgentClient, AgentStream},
    },
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    runtime::Runtime,
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};
pub use tunnels::REMOTE_BIND as REMOTE_FORWARD_BIND_ADDRESS;
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    #[error("Informe o usuário da sessão SSH.")]
    MissingUser,
    #[error("O nome do servidor SSH é inválido.")]
    InvalidHost,
    #[error("A sessão SSH não tem uma senha disponível no cofre.")]
    MissingPassword,
    #[error("Chave privada SSH inválida ou passphrase incorreta.")]
    InvalidSharedKey,
    #[error("O servidor recusou a autenticação SSH.")]
    Authentication,
    #[error("Tempo limite durante o handshake SSH.")]
    HandshakeTimeout,
    #[error("A chave do servidor {0} mudou ou foi revogada. Conexão bloqueada.")]
    HostChanged(String),
    #[error("A chave do servidor não foi aceita ou a conexão foi cancelada.")]
    Cancelled,
    #[error("O servidor recusou a abertura do terminal ({0}).")]
    Terminal(&'static str),
    #[error("Falha no SSH: {0}")]
    Ssh(#[from] russh::Error),
    #[error("Falha na chave ou agente SSH: {0}")]
    Key(#[from] keys::Error),
    #[error("Falha na autenticação pelo agente SSH: {0}")]
    Agent(#[from] russh::AgentAuthError),
    #[error("Certificados de host SSH ainda não são suportados. Conexão bloqueada.")]
    HostCertificate,
    #[error("Falha de E/S no SSH: {0}")]
    Io(#[from] io::Error),
    #[error("Salto SSH {host}: {source}")]
    Jump { host: String, source: Box<SshError> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u32,
    pub rows: u32,
    pub width: u32,
    pub height: u32,
}

impl Default for Size {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            width: 0,
            height: 0,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Trust {
    Reject,
    Once,
    Always,
}

pub enum Event {
    VerifyHost {
        host: String,
        fingerprint: String,
        reply: oneshot::Sender<Trust>,
    },
    Passphrase {
        host: String,
        reply: oneshot::Sender<Option<Zeroizing<String>>>,
    },
    Password {
        host: String,
        username: String,
        reply: oneshot::Sender<Option<Zeroizing<String>>>,
    },
    Connected {
        compressed: bool,
    },
    Monitor(Option<monitor::Sample>),
    Tunnel {
        index: usize,
        error: Option<String>,
        reported_port: Option<u32>,
    },
    Output(Vec<u8>),
    Closed(Result<Option<u32>, SshError>),
}

#[derive(Clone)]
struct Events {
    sender: mpsc::Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Events {
    async fn send(&self, event: Event) -> Result<(), SshError> {
        self.sender
            .send(event)
            .await
            .map_err(|_| SshError::Cancelled)?;
        (self.wake)();
        Ok(())
    }
}

pub struct SshClient(Runtime);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SshOptions {
    pub compression: bool,
    pub remote_monitor: bool,
}

pub struct Endpoint {
    pub settings: SshSettings,
    pub password: Option<Zeroizing<String>>,
    pub shared_key: Option<SharedKey>,
    pub prompt_for_password: bool,
}

pub struct SharedKey {
    pub private_key: Zeroizing<String>,
    pub passphrase: Option<Zeroizing<String>>,
}

impl SharedKey {
    fn decode(&self) -> Result<keys::PrivateKey, SshError> {
        keys::decode_secret_key(
            self.private_key.trim(),
            self.passphrase.as_ref().map(|secret| secret.as_str()),
        )
        .map_err(|_| SshError::InvalidSharedKey)
    }

    pub fn validate(&self) -> Result<(), SshError> {
        self.decode().map(drop)
    }
}

impl SshClient {
    pub fn new() -> io::Result<Self> {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map(Self)
    }

    pub fn connect(
        &self,
        settings: SshSettings,
        options: SshOptions,
        password: Option<Zeroizing<String>>,
        known_hosts: KnownHosts,
        size: Size,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Connection {
        self.connect_via(
            Endpoint {
                settings,
                password,
                shared_key: None,
                prompt_for_password: false,
            },
            Vec::new(),
            options,
            known_hosts,
            size,
            wake,
        )
    }

    pub fn connect_via(
        &self,
        destination: Endpoint,
        jumps: Vec<Endpoint>,
        options: SshOptions,
        known_hosts: KnownHosts,
        size: Size,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Connection {
        let (output, events) = mpsc::channel(64);
        let (input, commands) = mpsc::channel(64);
        let (resize, sizes) = watch::channel(size);
        let (files, file_commands) = files::client();
        let events_out = Events {
            sender: output,
            wake: Arc::new(wake),
        };
        let task = self.0.spawn(async move {
            let result = run(
                (destination, jumps),
                options,
                known_hosts,
                &events_out,
                commands,
                sizes,
                file_commands,
            )
            .await;
            let _ = events_out.send(Event::Closed(result)).await;
        });
        Connection {
            events,
            files,
            input,
            resize,
            task,
        }
    }
}

pub struct Connection {
    pub events: mpsc::Receiver<Event>,
    pub files: files::Client,
    input: mpsc::Sender<Vec<u8>>,
    resize: watch::Sender<Size>,
    task: JoinHandle<()>,
}

impl Connection {
    pub fn input(&self, data: Vec<u8>) -> bool {
        self.input.try_send(data).is_ok()
    }

    pub fn resize(&self, size: Size) {
        self.resize.send_if_modified(|old| {
            if *old == size {
                return false;
            }
            *old = size;
            true
        });
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Handler {
    host: String,
    paths: KnownHosts,
    events: Events,
    awaiting_trust: watch::Sender<bool>,
    routes: tunnels::RemoteRoutes,
    compressed: watch::Sender<bool>,
}

impl client::Handler for Handler {
    type Error = SshError;

    async fn kex_done(
        &mut self,
        _: Option<&[u8]>,
        names: &Names,
        _: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.compressed.send_replace(
            names.client_compression.is_deferred() || names.server_compression.is_deferred(),
        );
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if connected_address == tunnels::REMOTE_BIND {
            match self.routes.admit(connected_port) {
                Some(Ok((destination, permit))) => {
                    if let Ok(slot) = self.routes.incoming.try_reserve() {
                        reply.accept().await;
                        slot.send((channel, destination, permit));
                    }
                }
                Some(Err(())) => {
                    reply
                        .reject(russh::ChannelOpenFailure::ResourceShortage)
                        .await
                }
                None => {}
            }
        }
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Err(SshError::HostCertificate);
        };
        match self.paths.check(&self.host, key)? {
            Verdict::Trusted => return Ok(true),
            Verdict::Changed => return Err(SshError::HostChanged(self.host.clone())),
            Verdict::Unknown => {}
        }
        let (reply, answer) = oneshot::channel();
        self.awaiting_trust.send_replace(true);
        self.events
            .send(Event::VerifyHost {
                host: self.host.clone(),
                fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
                reply,
            })
            .await?;
        let decision = answer.await.unwrap_or(Trust::Reject);
        self.awaiting_trust.send_replace(false);
        match decision {
            Trust::Reject => Err(SshError::Cancelled),
            Trust::Once => match self.paths.check(&self.host, key)? {
                Verdict::Changed => Err(SshError::HostChanged(self.host.clone())),
                _ => Ok(true),
            },
            Trust::Always => match self.paths.save(&self.host, key)? {
                Verdict::Changed => Err(SshError::HostChanged(self.host.clone())),
                _ => Ok(true),
            },
        }
    }
}

struct RootTransport(TcpStream);

impl Drop for RootTransport {
    fn drop(&mut self) {
        // russh runs separate session tasks, including during key exchange.
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

async fn timed_handshake(
    stream: tokio::net::TcpStream,
    config: client::Config,
    handler: Handler,
    awaiting_trust: watch::Receiver<bool>,
    limit: Duration,
) -> Result<(client::Handle<Handler>, RootTransport), SshError> {
    let socket = stream.into_std()?;
    let root = RootTransport(socket.try_clone()?);
    let stream = tokio::net::TcpStream::from_std(socket)?;
    let session = exchange(stream, config, handler, awaiting_trust, limit).await?;
    Ok((session, root))
}

async fn exchange(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    config: client::Config,
    handler: Handler,
    mut awaiting_trust: watch::Receiver<bool>,
    limit: Duration,
) -> Result<client::Handle<Handler>, SshError> {
    let handshake = client::connect_stream(Arc::new(config), stream, handler);
    tokio::pin!(handshake);
    loop {
        let waiting = *awaiting_trust.borrow_and_update();
        tokio::select! {
            biased;
            result = &mut handshake => break result,
            updated = awaiting_trust.changed() => {
                if updated.is_err() {
                    break handshake.await;
                }
            }
            () = tokio::time::sleep(limit), if !waiting => return Err(SshError::HandshakeTimeout),
        }
    }
}

fn credentials(settings: &SshSettings, has_password: bool) -> Result<(), SshError> {
    if settings
        .connection
        .username
        .as_deref()
        .is_none_or(str::is_empty)
    {
        return Err(SshError::MissingUser);
    }
    if matches!(settings.auth, SshAuth::Password) && !has_password {
        return Err(SshError::MissingPassword);
    }
    Ok(())
}

async fn authenticate_agent<S: AgentStream + Unpin + Send>(
    session: &mut client::Handle<Handler>,
    username: &str,
    mut agent: AgentClient<S>,
) -> Result<bool, SshError> {
    let hash = session.best_supported_rsa_hash().await?.flatten();
    for identity in agent.request_identities().await? {
        if session
            .authenticate_publickey_with(
                username,
                identity.public_key().into_owned(),
                hash,
                &mut agent,
            )
            .await?
            .success()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn authenticate(
    session: &mut client::Handle<Handler>,
    host: &str,
    username: &str,
    auth: SshAuth,
    password: Option<Zeroizing<String>>,
    shared_key: Option<SharedKey>,
    events: &Events,
) -> Result<(), SshError> {
    let accepted = if let Some(shared_key) = shared_key {
        let key = shared_key.decode()?;
        drop(shared_key);
        authenticate_key(session, username, key).await?
    } else {
        match auth {
            SshAuth::Password => {
                let password = password.ok_or(SshError::MissingPassword)?;
                session
                    .authenticate_password(username, password.as_str())
                    .await?
                    .success()
            }
            SshAuth::Key { key_path } => {
                let key = match keys::load_secret_key(&key_path, None) {
                    Ok(key) => key,
                    Err(keys::Error::KeyIsEncrypted) => {
                        let (reply, receiver) = oneshot::channel();
                        events
                            .send(Event::Passphrase {
                                host: host.into(),
                                reply,
                            })
                            .await?;
                        let passphrase =
                            receiver.await.ok().flatten().ok_or(SshError::Cancelled)?;
                        keys::load_secret_key(&key_path, Some(passphrase.as_str()))?
                    }
                    Err(error) => return Err(error.into()),
                };
                authenticate_key(session, username, key).await?
            }
            SshAuth::Agent => {
                #[cfg(unix)]
                {
                    authenticate_agent(session, username, AgentClient::connect_env().await?).await?
                }
                #[cfg(windows)]
                {
                    let socket = std::env::var_os("SSH_AUTH_SOCK")
                        .unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".into());
                    match AgentClient::connect_named_pipe(socket).await {
                        Ok(agent) => authenticate_agent(session, username, agent).await?,
                        Err(_) => {
                            authenticate_agent(
                                session,
                                username,
                                AgentClient::connect_pageant().await?,
                            )
                            .await?
                        }
                    }
                }
                #[cfg(not(any(unix, windows)))]
                {
                    false
                }
            }
        }
    };
    if accepted {
        Ok(())
    } else {
        Err(SshError::Authentication)
    }
}

async fn authenticate_key(
    session: &mut client::Handle<Handler>,
    username: &str,
    key: keys::PrivateKey,
) -> Result<bool, SshError> {
    let hash = session.best_supported_rsa_hash().await?.flatten();
    Ok(session
        .authenticate_publickey(username, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
        .await?
        .success())
}

async fn await_terminal_request(
    channel: &mut Channel<client::Msg>,
    description: &'static str,
    events: &Events,
) -> Result<(), SshError> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                events.send(Event::Output(data.to_vec())).await?;
            }
            Some(ChannelMsg::Failure | ChannelMsg::Close | ChannelMsg::Eof) | None => {
                return Err(SshError::Terminal(description));
            }
            _ => {}
        }
    }
}

fn compression_preferences(enabled: bool) -> Cow<'static, [compression::Name]> {
    if enabled {
        Cow::Borrowed(&[compression::ZLIB_LEGACY, compression::NONE])
    } else {
        Cow::Borrowed(&[compression::NONE])
    }
}

async fn open_endpoint(
    Endpoint {
        settings,
        mut password,
        shared_key,
        prompt_for_password,
    }: Endpoint,
    compress: bool,
    upstream: Option<&client::Handle<Handler>>,
    routes: tunnels::RemoteRoutes,
    paths: &KnownHosts,
    events: &Events,
) -> Result<(client::Handle<Handler>, Option<RootTransport>, bool), SshError> {
    let limit = Duration::from_secs(15);
    credentials(
        &settings,
        shared_key.is_some()
            || prompt_for_password
            || password.as_ref().is_some_and(|secret| !secret.is_empty()),
    )?;
    let address = settings.connection;
    let host = host_token(&address.host, address.port)?;
    let mut config = client::Config {
        keepalive_interval: (settings.keepalive_seconds != 0)
            .then(|| Duration::from_secs(u64::from(settings.keepalive_seconds))),
        ..Default::default()
    };
    config.preferred.compression = compression_preferences(compress);
    paths.prioritize(&host, &mut config.preferred)?;
    let (awaiting_trust, trust_state) = watch::channel(false);
    let (compressed, compression_state) = watch::channel(false);
    let handler = Handler {
        host: host.clone(),
        paths: paths.clone(),
        events: events.clone(),
        awaiting_trust,
        routes,
        compressed,
    };
    let (mut session, root) = if let Some(upstream) = upstream {
        let channel = tokio::time::timeout(
            limit,
            upstream.channel_open_direct_tcpip(
                address.host.as_str(),
                u32::from(address.port),
                "127.0.0.1",
                0,
            ),
        )
        .await
        .map_err(|_| SshError::HandshakeTimeout)??;
        (
            exchange(channel.into_stream(), config, handler, trust_state, limit).await?,
            None,
        )
    } else {
        let stream = tokio::time::timeout(
            limit,
            tokio::net::TcpStream::connect((address.host.as_str(), address.port)),
        )
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "Tempo limite para conectar ao servidor SSH.",
            )
        })??;
        let (session, root) = timed_handshake(stream, config, handler, trust_state, limit).await?;
        (session, Some(root))
    };
    let username = address.username.ok_or(SshError::MissingUser)?;
    if shared_key.is_none() && prompt_for_password && matches!(settings.auth, SshAuth::Password) {
        let (reply, receiver) = oneshot::channel();
        events
            .send(Event::Password {
                host: host.clone(),
                username: username.clone(),
                reply,
            })
            .await?;
        password = receiver
            .await
            .ok()
            .flatten()
            .filter(|secret| !secret.is_empty());
    }
    authenticate(
        &mut session,
        &host,
        &username,
        settings.auth,
        password,
        shared_key,
        events,
    )
    .await?;
    let compressed = *compression_state.borrow();
    Ok((session, root, compressed))
}

async fn run(
    (mut destination, jumps): (Endpoint, Vec<Endpoint>),
    options: SshOptions,
    paths: KnownHosts,
    events: &Events,
    mut input: mpsc::Receiver<Vec<u8>>,
    mut sizes: watch::Receiver<Size>,
    files: files::Commands,
) -> Result<Option<u32>, SshError> {
    let startup_command = destination.settings.startup_command.take();
    let (routes, incoming) = tunnels::remote_routes();
    let tunnel_rules = std::mem::take(&mut destination.settings.tunnels);
    let mut chain = Vec::with_capacity(jumps.len());
    let mut root = None;
    for hop in jumps {
        let address = &hop.settings.connection;
        let host = format!("{}:{}", address.host, address.port);
        let (session, transport, _) = open_endpoint(
            hop,
            options.compression,
            chain.last(),
            tunnels::remote_routes().0,
            &paths,
            events,
        )
        .await
        .map_err(|source| SshError::Jump {
            host,
            source: Box::new(source),
        })?;
        chain.push(session);
        if let Some(transport) = transport {
            root = Some(transport);
        }
    }
    let (session, destination_transport, compressed) = open_endpoint(
        destination,
        options.compression,
        chain.last(),
        routes.clone(),
        &paths,
        events,
    )
    .await?;
    let _transport = root.or(destination_transport);

    let mut channel = session.channel_open_session().await?;
    let size = *sizes.borrow_and_update();
    channel
        .request_pty(
            true,
            "xterm-256color",
            size.cols,
            size.rows,
            size.width,
            size.height,
            &[],
        )
        .await?;
    await_terminal_request(&mut channel, "PTY", events).await?;
    channel.request_shell(true).await?;
    await_terminal_request(&mut channel, "shell", events).await?;
    if let Some(command) = startup_command.filter(|command| !command.trim().is_empty()) {
        let mut input = command.into_bytes();
        input.push(b'\r');
        channel.data_bytes(input).await?;
    }
    events.send(Event::Connected { compressed }).await?;
    let session = Arc::new(session);
    let mut exit = None;
    let (mut read, write) = channel.split();
    let receiver = async {
        loop {
            match read.wait().await {
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    events.send(Event::Output(data.to_vec())).await?;
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => exit = Some(exit_status),
                Some(ChannelMsg::Close) | None => return Ok(exit),
                _ => {}
            }
        }
    };
    let sender = async {
        loop {
            tokio::select! {
                data = input.recv() => match data {
                    Some(data) => write.data_bytes(data).await?,
                    None => return Ok(None),
                },
                size = sizes.changed() => {
                    if size.is_err() { return Ok(None); }
                    let size = *sizes.borrow_and_update();
                    write.window_change(size.cols, size.rows, size.width, size.height).await?;
                }
            }
        }
    };
    let shell = async {
        tokio::select! { result = receiver => result, result = sender => result }
    };
    let result = tokio::select! {
        result = shell => result,
        () = files::serve(&session, files) => Ok(None),
        () = monitor::poll(&session, events), if options.remote_monitor => Ok(None),
        () = tunnels::serve(Arc::clone(&session), tunnel_rules, routes, incoming, events) => Ok(None),
    };
    let _ = session
        .disconnect(Disconnect::ByApplication, "", "en")
        .await;
    for jump in chain.iter().rev() {
        let _ = jump.disconnect(Disconnect::ByApplication, "", "en").await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_only_offers_delayed_zlib_when_enabled() {
        assert!(
            compression_preferences(false)
                .iter()
                .eq([&compression::NONE])
        );
        assert!(
            compression_preferences(true)
                .iter()
                .eq([&compression::ZLIB_LEGACY, &compression::NONE])
        );
    }
    use regulus_core::ConnectionSettings;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn timeout_after_banner_closes_the_peer_socket() {
        let client = SshClient::new().unwrap();
        client.0.block_on(async {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let tcp = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (mut peer, _) = listener.accept().await.unwrap();
            peer.write_all(b"SSH-2.0-silent-kex\r\n").await.unwrap();

            let dir = tempfile::tempdir().unwrap();
            let (sender, _events) = mpsc::channel(1);
            let (awaiting_trust, trust_state) = watch::channel(false);
            let handler = Handler {
                routes: tunnels::remote_routes().0,
                host: "localhost".into(),
                paths: KnownHosts {
                    openssh: None,
                    regulus: dir.path().join("known_hosts"),
                },
                events: Events {
                    sender,
                    wake: Arc::new(|| {}),
                },
                awaiting_trust,
                compressed: watch::channel(false).0,
            };
            let result = timed_handshake(
                tcp,
                client::Config::default(),
                handler,
                trust_state,
                Duration::from_millis(100),
            )
            .await;
            assert!(matches!(result, Err(SshError::HandshakeTimeout)));

            let mut bytes = Vec::new();
            let closure =
                tokio::time::timeout(Duration::from_millis(500), peer.read_to_end(&mut bytes))
                    .await;
            let banner_end = bytes
                .iter()
                .position(|&b| b == b'\n')
                .expect("client banner");
            assert!(
                bytes.len() > banner_end + 1,
                "client began binary key exchange"
            );
            match closure {
                Ok(Ok(_)) => {}
                Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionReset => {}
                other => panic!("peer socket remained open after timeout: {other:?}"),
            }
        });
    }

    #[test]
    fn tcp_listener_that_never_sends_ssh_banner_times_out() {
        let client = SshClient::new().unwrap();
        client.0.block_on(async {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let tcp = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (_silent_peer, _) = listener.accept().await.unwrap();
            let dir = tempfile::tempdir().unwrap();
            let (sender, _events) = mpsc::channel(1);
            let (awaiting_trust, trust_state) = watch::channel(false);
            let handler = Handler {
                routes: tunnels::remote_routes().0,
                host: "localhost".into(),
                paths: KnownHosts {
                    openssh: None,
                    regulus: dir.path().join("known_hosts"),
                },
                events: Events {
                    sender,
                    wake: Arc::new(|| {}),
                },
                awaiting_trust,
                compressed: watch::channel(false).0,
            };
            let result = timed_handshake(
                tcp,
                client::Config::default(),
                handler,
                trust_state,
                Duration::from_millis(50),
            )
            .await;
            assert!(matches!(result, Err(SshError::HandshakeTimeout)));
        });
    }

    #[test]
    fn authentication_requires_username_and_only_password_mode_requires_vault_secret() {
        let mut settings = SshSettings {
            connection: ConnectionSettings {
                host: "localhost".into(),
                port: 22,
                username: None,
            },
            auth: SshAuth::Password,
            keepalive_seconds: 30,
            startup_command: None,
            jump_hosts: Vec::new(),
            tunnels: Vec::new(),
        };
        assert!(matches!(
            credentials(&settings, false),
            Err(SshError::MissingUser)
        ));
        settings.connection.username = Some("tester".into());
        assert!(matches!(
            credentials(&settings, false),
            Err(SshError::MissingPassword)
        ));
        assert!(credentials(&settings, true).is_ok());
        settings.auth = SshAuth::Key {
            key_path: "id_ed25519".into(),
        };
        assert!(credentials(&settings, false).is_ok());
        settings.auth = SshAuth::Agent;
        assert!(credentials(&settings, false).is_ok());
    }
}
