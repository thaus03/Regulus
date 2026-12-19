use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex},
    time::Duration,
};

use regulus_core::{SshTunnel, SshTunnelKind};
use russh::{Channel, client};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
    time::timeout,
};

use crate::{Event, Events, Handler};

pub(super) const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;
pub(super) const REMOTE_BIND: &str = "127.0.0.1";
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECTION_LIMIT: usize = 64;
type Destination = (String, u16);
type Forwarding = (Channel<client::Msg>, Destination);
type Session = Arc<client::Handle<Handler>>;

pub(super) struct RemoteRoutes {
    pub(super) destinations: Arc<Mutex<HashMap<u32, Destination>>>,
    pub(super) incoming: mpsc::Sender<Forwarding>,
}

pub(super) fn remote_routes() -> (RemoteRoutes, mpsc::Receiver<Forwarding>) {
    let (incoming, receiver) = mpsc::channel(CONNECTION_LIMIT);
    (
        RemoteRoutes {
            destinations: Arc::default(),
            incoming,
        },
        receiver,
    )
}

pub(super) async fn serve(
    session: Session,
    rules: Vec<SshTunnel>,
    destinations: Arc<Mutex<HashMap<u32, Destination>>>,
    mut incoming: mpsc::Receiver<Forwarding>,
    events: &Events,
) {
    let mut listeners = JoinSet::new();
    let mut clients = JoinSet::new();
    for (index, rule) in rules.into_iter().enumerate() {
        let port = rule.listen_port;
        let result = if let Err(error) = rule.validate() {
            Err(error.to_owned())
        } else if let SshTunnelKind::Remote {
            host,
            port: target_port,
        } = rule.kind
        {
            let port = u32::from(port);
            if destinations.lock().unwrap().contains_key(&port) {
                Err("Porta remota já usada por outro túnel desta sessão.".into())
            } else {
                match session.tcpip_forward(REMOTE_BIND, port).await {
                    Ok(_) => {
                        destinations
                            .lock()
                            .unwrap()
                            .insert(port, (host, target_port));
                        Ok(())
                    }
                    Err(error) => Err(format!(
                        "O servidor recusou a porta remota (ocupada ou bloqueada): {error}"
                    )),
                }
            }
        } else {
            match TcpListener::bind((LOOPBACK, port)).await {
                Ok(listener) => {
                    let session = Arc::clone(&session);
                    let events = events.clone();
                    listeners.spawn(async move {
                        let error = listen(listener, session, rule.kind).await;
                        let _ = events
                            .send(Event::Tunnel {
                                index,
                                error: Some(error.to_string()),
                            })
                            .await;
                    });
                    Ok(())
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                    Err("Porta local já está em uso.".into())
                }
                Err(error) => Err(format!("Não foi possível abrir a porta local: {error}")),
            }
        };
        if events
            .send(Event::Tunnel {
                index,
                error: result.err(),
            })
            .await
            .is_err()
        {
            return;
        }
    }
    loop {
        tokio::select! {
            received = incoming.recv(), if clients.len() < CONNECTION_LIMIT => {
                let Some((channel, (host, port))) = received else { break };
                clients.spawn(async move {
                    if let Ok(Ok(mut local)) = timeout(OPEN_TIMEOUT, TcpStream::connect((host.as_str(), port))).await {
                        let _ = copy_bidirectional(&mut local, &mut channel.into_stream()).await;
                    } else {
                        let _ = channel.close().await;
                    }
                });
            }
            _ = listeners.join_next(), if !listeners.is_empty() => {}
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
    }
}

async fn listen(listener: TcpListener, session: Session, kind: SshTunnelKind) -> io::Error {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if clients.len() < CONNECTION_LIMIT => {
                let (stream, peer) = match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => return error,
                };
                let session = Arc::clone(&session);
                let kind = kind.clone();
                clients.spawn(async move {
                    let _ = forward(stream, peer, &session, kind).await;
                });
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
    }
}

async fn forward(
    mut stream: TcpStream,
    peer: std::net::SocketAddr,
    session: &client::Handle<Handler>,
    kind: SshTunnelKind,
) -> io::Result<()> {
    let socks = matches!(kind, SshTunnelKind::Dynamic);
    let (host, port) = match kind {
        SshTunnelKind::Local { host, port } => (host, port),
        SshTunnelKind::Dynamic => timeout(OPEN_TIMEOUT, socks_destination(&mut stream)).await??,
        SshTunnelKind::Remote { .. } => unreachable!(),
    };
    let opened = timeout(
        OPEN_TIMEOUT,
        session.channel_open_direct_tcpip(
            host,
            u32::from(port),
            peer.ip().to_string(),
            u32::from(peer.port()),
        ),
    )
    .await;
    let Ok(Ok(channel)) = opened else {
        if socks {
            socks_reply(&mut stream, 0x05).await?;
        }
        return Ok(());
    };
    if socks {
        socks_reply(&mut stream, 0).await?;
    }
    copy_bidirectional(&mut stream, &mut channel.into_stream()).await?;
    Ok(())
}

async fn socks_reply(stream: &mut TcpStream, status: u8) -> io::Result<()> {
    stream.write_all(&[5, status, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

async fn socks_destination(stream: &mut TcpStream) -> io::Result<Destination> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Requisição SOCKS5 inválida.");
    if stream.read_u8().await? != 5 {
        return Err(invalid());
    }
    let count = usize::from(stream.read_u8().await?);
    let mut methods = [0; 255];
    stream.read_exact(&mut methods[..count]).await?;
    if !methods[..count].contains(&0) {
        stream.write_all(&[5, 0xff]).await?;
        return Err(invalid());
    }
    stream.write_all(&[5, 0]).await?;
    let mut request = [0; 4];
    stream.read_exact(&mut request).await?;
    if request[0] != 5 || request[2] != 0 {
        return Err(invalid());
    }
    if request[1] != 1 {
        socks_reply(stream, 0x07).await?;
        return Err(invalid());
    }
    let host = match request[3] {
        1 => {
            let mut addr = [0; 4];
            stream.read_exact(&mut addr).await?;
            Ipv4Addr::from(addr).to_string()
        }
        4 => {
            let mut addr = [0; 16];
            stream.read_exact(&mut addr).await?;
            Ipv6Addr::from(addr).to_string()
        }
        3 => {
            let count = usize::from(stream.read_u8().await?);
            let mut bytes = vec![0; count];
            stream.read_exact(&mut bytes).await?;
            String::from_utf8(bytes).map_err(|_| invalid())?
        }
        _ => {
            socks_reply(stream, 0x08).await?;
            return Err(invalid());
        }
    };
    let port = stream.read_u16().await?;
    if port == 0 || host.is_empty() || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
        socks_reply(stream, 0x04).await?;
        return Err(invalid());
    }
    Ok((host, port))
}
