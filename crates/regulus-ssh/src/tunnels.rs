use std::{
    collections::{HashMap, HashSet},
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
    sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinSet,
    time::timeout,
};

use crate::{Event, Events, Handler};

pub(super) const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;
pub const REMOTE_BIND: &str = "127.0.0.1";
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECTION_LIMIT: usize = 64;
type Destination = (String, u16);
type Forwarding = (Channel<client::Msg>, Destination, OwnedSemaphorePermit);
type Session = Arc<client::Handle<Handler>>;

#[derive(Clone)]
pub(super) struct RemoteRoutes {
    destinations: Arc<Mutex<HashMap<u32, (usize, Destination)>>>,
    permits: Arc<Semaphore>,
    limit_status: Arc<LimitStatus>,
    pub(super) incoming: mpsc::Sender<Forwarding>,
}

#[derive(Default)]
struct LimitStatus {
    reported: Mutex<HashSet<usize>>,
    pending: Mutex<HashSet<usize>>,
    wake: Notify,
}

impl RemoteRoutes {
    pub(super) fn admit(
        &self,
        port: u32,
    ) -> Option<Result<(Destination, OwnedSemaphorePermit), ()>> {
        let (index, destination) = self.destinations.lock().unwrap().get(&port).cloned()?;
        Some(match Arc::clone(&self.permits).try_acquire_owned() {
            Ok(permit) => Ok((destination, permit)),
            Err(_) => {
                if self.limit_status.reported.lock().unwrap().insert(index) {
                    self.limit_status.pending.lock().unwrap().insert(index);
                    self.limit_status.wake.notify_one();
                }
                Err(())
            }
        })
    }
}

pub(super) fn remote_routes() -> (RemoteRoutes, mpsc::Receiver<Forwarding>) {
    let (incoming, receiver) = mpsc::channel(CONNECTION_LIMIT);
    (
        RemoteRoutes {
            destinations: Arc::default(),
            permits: Arc::new(Semaphore::new(CONNECTION_LIMIT)),
            limit_status: Arc::default(),
            incoming,
        },
        receiver,
    )
}

pub(super) async fn serve(
    session: Session,
    rules: Vec<SshTunnel>,
    routes: RemoteRoutes,
    mut incoming: mpsc::Receiver<Forwarding>,
    events: &Events,
) {
    let RemoteRoutes {
        destinations,
        limit_status,
        ..
    } = routes;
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
                    Ok(reported_port) => {
                        destinations
                            .lock()
                            .unwrap()
                            .insert(port, (index, (host, target_port)));
                        Ok((reported_port != 0).then_some(reported_port))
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
                                reported_port: None,
                            })
                            .await;
                    });
                    Ok(None)
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                    Err("Porta local já está em uso.".into())
                }
                Err(error) => Err(format!("Não foi possível abrir a porta local: {error}")),
            }
        };
        let (reported_port, error) = match result {
            Ok(port) => (port, None),
            Err(error) => (None, Some(error)),
        };
        if events
            .send(Event::Tunnel {
                index,
                error,
                reported_port,
            })
            .await
            .is_err()
        {
            return;
        }
    }
    loop {
        tokio::select! {
            received = incoming.recv() => {
                let Some((channel, (host, port), permit)) = received else { break };
                clients.spawn(async move {
                    let _permit = permit;
                    if let Ok(Ok(mut local)) = timeout(OPEN_TIMEOUT, TcpStream::connect((host.as_str(), port))).await {
                        let _ = copy_bidirectional(&mut local, &mut channel.into_stream()).await;
                    } else {
                        let _ = channel.close().await;
                    }
                });
            }
            () = limit_status.wake.notified() => {
                let pending = std::mem::take(&mut *limit_status.pending.lock().unwrap());
                for index in pending {
                    let error = Some("Túnel ativo; conexão recusada porque o limite de conexões remotas foi atingido.".into());
                    if events.send(Event::Tunnel { index, error, reported_port: None }).await.is_err() {
                        return;
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_admission_reserves_capacity_before_enqueuing_and_reports_the_rule() {
        let (routes, _incoming) = remote_routes();
        routes
            .destinations
            .lock()
            .unwrap()
            .insert(9000, (3, ("127.0.0.1".into(), 9001)));
        assert!(routes.admit(9001).is_none());
        let mut jobs = (0..CONNECTION_LIMIT)
            .map(|_| routes.admit(9000).unwrap().unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(routes.admit(9000), Some(Err(()))));
        assert_eq!(
            *routes.limit_status.pending.lock().unwrap(),
            HashSet::from([3])
        );
        jobs.pop();
        assert!(matches!(routes.admit(9000), Some(Ok(_))));
    }
}
