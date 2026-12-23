mod recursive;
#[cfg(feature = "scp")]
mod scp;
pub use recursive::Resume;

use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use russh::{Channel, ChannelMsg, client};
use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, FileType, OpenFlags, StatusCode},
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot, watch},
};

use crate::Handler;

const TIMEOUT: Duration = Duration::from_secs(15);

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("A sessão SSH não está disponível ou está ocupada.")]
    Unavailable,
    #[error("Transferência cancelada.")]
    Cancelled,
    #[error("Caminho ou tipo de arquivo não suportado.")]
    InvalidPath,
    #[error("Link simbólico ignorado.")]
    SkippedLink,
    #[error("O servidor recusou ou encerrou o canal de arquivos.")]
    Channel,
    #[error("O servidor recusou o subsistema SFTP.")]
    SftpRejected,
    #[error("Tempo limite na operação de arquivos.")]
    Timeout(#[from] tokio::time::error::Elapsed),
    #[error("Falha de E/S: {0}")]
    Io(#[from] io::Error),
    #[error("Falha no SSH: {0}")]
    Ssh(#[from] russh::Error),
    #[error("Falha no SFTP: {0}")]
    Sftp(#[from] russh_sftp::client::error::Error),
    #[cfg(feature = "scp")]
    #[error("Resposta SCP inválida ou transferência recusada.")]
    Scp,
    #[error("{0} O arquivo remoto incompleto pode precisar de remoção manual: {1}")]
    PartialUpload(Box<Error>, String),
    #[error("O destino já existe: {0}")]
    DestinationExists(String),
    #[error("O arquivo de destino já existe e o servidor recusou a sobrescrita via SFTP: {0}")]
    OverwriteRefused(String),
    #[error("O servidor não oferece substituição atômica via SFTP.")]
    OverwriteUnsupported,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Sftp,
    #[cfg(feature = "scp")]
    Scp,
}

pub struct Entry {
    pub name: String,
    pub kind: FileType,
    pub size: Option<u64>,
    pub modified: Option<u32>,
}

pub struct Directory {
    pub path: String,
    pub entries: Vec<Entry>,
}

#[derive(Clone)]
pub enum Command {
    SftpTransfer {
        local: PathBuf,
        remote: String,
        upload: bool,
        overwrite: bool,
        resume: Resume,
    },
    SftpFolder {
        local: PathBuf,
        remote: String,
        upload: bool,
    },
    List(String),
    MakeDir(String),
    Rename {
        from: String,
        to: String,
    },
    Remove {
        path: String,
        directory: bool,
    },
    Upload {
        protocol: Protocol,
        local: PathBuf,
        remote: String,
        overwrite: bool,
    },
    Download {
        protocol: Protocol,
        remote: String,
        local: PathBuf,
        overwrite: bool,
    },
}

pub enum Response {
    Directory(Directory),
    Folder(Vec<(String, Result<Command>)>),
    Done,
}

impl Command {
    pub fn can_resume(&self) -> bool {
        matches!(self, Self::SftpTransfer { .. } | Self::SftpFolder { .. })
    }

    pub fn resumable(self) -> Self {
        let (local, remote, upload, overwrite) = match self {
            Self::Upload {
                protocol: Protocol::Sftp,
                local,
                remote,
                overwrite,
            } => (local, remote, true, overwrite),
            Self::Download {
                protocol: Protocol::Sftp,
                local,
                remote,
                overwrite,
            } => (local, remote, false, overwrite),
            _ => return self,
        };
        Self::SftpTransfer {
            local,
            remote,
            upload,
            overwrite,
            resume: Resume::default(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Progress {
    pub bytes: u64,
    pub total: Option<u64>,
}

pub struct Request {
    pub result: oneshot::Receiver<Result<Response>>,
    pub progress: watch::Receiver<Progress>,
    cancel: Option<oneshot::Sender<()>>,
}

impl Request {
    pub fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

pub struct Client(mpsc::Sender<Job>);
pub(crate) struct Commands(mpsc::Receiver<Job>);

struct Job {
    command: Command,
    result: oneshot::Sender<Result<Response>>,
    progress: watch::Sender<Progress>,
    cancel: oneshot::Receiver<()>,
}

pub(crate) fn client() -> (Client, Commands) {
    let (send, recv) = mpsc::channel(16);
    (Client(send), Commands(recv))
}

impl Client {
    pub fn request(&self, command: Command) -> Result<Request> {
        let (result_tx, result) = oneshot::channel();
        let (progress_tx, progress) = watch::channel(Progress::default());
        let (cancel_tx, cancel) = oneshot::channel();
        self.0
            .try_send(Job {
                command,
                result: result_tx,
                progress: progress_tx,
                cancel,
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Request {
            result,
            progress,
            cancel: Some(cancel_tx),
        })
    }
}

pub(crate) async fn serve(ssh: &client::Handle<Handler>, mut commands: Commands) {
    let mut sftp = None;
    while let Some(Job {
        command,
        result,
        progress,
        mut cancel,
    }) = commands.0.recv().await
    {
        if !result.is_closed() {
            let response = execute(ssh, &mut sftp, command, &progress, &mut cancel).await;
            reset_stale_session(&mut sftp, &response);
            let _ = result.send(response);
        }
    }
    if let Some(session) = sftp {
        let _ = session.close().await;
    }
}

fn reset_stale_session(session: &mut Option<SftpSession>, result: &Result<Response>) {
    if result.as_ref().is_err_and(is_connection_error) {
        *session = None;
    }
}

pub fn is_connection_error(error: &Error) -> bool {
    fn sftp_error(error: &Error) -> Option<&SftpError> {
        match error {
            Error::Sftp(error) => Some(error),
            Error::Io(error) => error.get_ref()?.downcast_ref(),
            Error::PartialUpload(error, _) => sftp_error(error),
            _ => None,
        }
    }
    matches!(
        error,
        Error::Unavailable | Error::Channel | Error::Timeout(_) | Error::Ssh(_)
    ) || matches!(error, Error::Io(error) if matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::NotConnected))
        || match sftp_error(error) {
            Some(SftpError::Timeout | SftpError::UnexpectedBehavior(_)) => true,
            Some(SftpError::Status(status)) => matches!(
                status.status_code,
                StatusCode::NoConnection | StatusCode::ConnectionLost
            ),
            _ => false,
        }
}

enum ChannelRequest {
    Sftp,
    #[cfg(feature = "scp")]
    Exec(String),
}

async fn open_channel(
    ssh: &client::Handle<Handler>,
    request: ChannelRequest,
) -> Result<Channel<client::Msg>> {
    let mut channel = tokio::time::timeout(TIMEOUT, ssh.channel_open_session()).await??;
    let result = tokio::time::timeout(TIMEOUT, async {
        match request {
            ChannelRequest::Sftp => channel.request_subsystem(true, "sftp").await?,
            #[cfg(feature = "scp")]
            ChannelRequest::Exec(ref command) => channel.exec(true, command.as_bytes()).await?,
        }
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Success => return Ok(()),
                ChannelMsg::Failure if matches!(request, ChannelRequest::Sftp) => {
                    return Err(Error::SftpRejected);
                }
                ChannelMsg::Failure | ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Err(Error::Channel)
    })
    .await;
    if !matches!(&result, Ok(Ok(()))) {
        let _ = tokio::time::timeout(TIMEOUT, channel.close()).await;
    }
    result??;
    Ok(channel)
}

async fn execute(
    ssh: &client::Handle<Handler>,
    sftp: &mut Option<SftpSession>,
    command: Command,
    progress: &watch::Sender<Progress>,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Response> {
    #[cfg(feature = "scp")]
    let command = match command {
        Command::Upload {
            protocol: Protocol::Scp,
            local,
            remote,
            ..
        } => {
            tokio::select! {
                biased;
                _ = cancel => return Err(Error::Cancelled),
                result = scp::upload(ssh, &local, &remote, progress) => result?,
            }
            return Ok(Response::Done);
        }
        Command::Download {
            protocol: Protocol::Scp,
            remote,
            local,
            ..
        } => {
            tokio::select! {
                biased;
                _ = cancel => return Err(Error::Cancelled),
                result = scp::download(ssh, &remote, &local, progress) => result?,
            }
            return Ok(Response::Done);
        }
        command => command,
    };

    if sftp.is_none() {
        *sftp = Some(
            SftpSession::new(open_channel(ssh, ChannelRequest::Sftp).await?.into_stream()).await?,
        );
    }
    let sftp = sftp.as_ref().unwrap();
    match command {
        Command::SftpTransfer {
            local,
            remote,
            upload,
            overwrite,
            resume,
        } => {
            recursive::transfer(
                sftp,
                (&local, &remote),
                upload,
                overwrite,
                &resume,
                progress,
                cancel,
            )
            .await?;
        }
        Command::SftpFolder {
            local,
            remote,
            upload,
        } => {
            return recursive::folder(ssh, sftp, local, remote, upload, cancel)
                .await
                .map(Response::Folder);
        }
        Command::List(path) => {
            let path = sftp.canonicalize(path).await?;
            let mut entries: Vec<_> = sftp
                .read_dir(path.clone())
                .await?
                .filter_map(|entry| {
                    let name = entry.file_name();
                    let metadata = entry.metadata();
                    valid_name(&name).then(|| Entry {
                        name,
                        kind: entry.file_type(),
                        size: metadata.size,
                        modified: metadata.mtime,
                    })
                })
                .collect();
            entries.sort_by(|a, b| {
                b.kind
                    .is_dir()
                    .cmp(&a.kind.is_dir())
                    .then(a.name.cmp(&b.name))
            });
            return Ok(Response::Directory(Directory { path, entries }));
        }
        Command::MakeDir(path) => sftp.create_dir(path).await?,
        Command::Rename { from, to } => sftp.rename(from, to).await?,
        Command::Remove {
            path,
            directory: true,
        } => sftp.remove_dir(path).await?,
        Command::Remove {
            path,
            directory: false,
        } => sftp.remove_file(path).await?,
        Command::Upload {
            local,
            remote,
            overwrite,
            ..
        } => {
            upload(sftp, &local, &remote, overwrite, progress, cancel).await?;
        }
        Command::Download {
            remote,
            local,
            overwrite,
            ..
        } => {
            tokio::select! {
                biased;
                _ = cancel => return Err(Error::Cancelled),
                result = download(sftp, &remote, &local, overwrite, progress) => result?,
            }
        }
    }
    Ok(Response::Done)
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\0'])
}

pub fn remote_child(directory: &str, name: &str) -> Option<String> {
    valid_name(name).then(|| format!("{}/{name}", directory.trim_end_matches('/')))
}

async fn local_source(path: &Path) -> Result<(File, u64, u32)> {
    if !tokio::fs::metadata(path).await?.is_file() {
        return Err(Error::InvalidPath);
    }
    let file = File::open(path).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() {
        return Err(Error::InvalidPath);
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = 0o600;
    Ok((file, metadata.len(), mode))
}

async fn local_destination(path: &Path) -> Result<(File, tempfile::TempPath)> {
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (file, temp) = tempfile::Builder::new()
        .prefix(".regulus-")
        .tempfile_in(dir)?
        .into_parts();
    Ok((File::from_std(file), temp))
}

async fn publish(
    mut file: File,
    temp: tempfile::TempPath,
    path: &Path,
    overwrite: bool,
) -> Result<()> {
    file.flush().await?;
    drop(file);
    if overwrite {
        temp.persist(path).map_err(|e| e.error)?;
    } else {
        temp.persist_noclobber(path).map_err(|e| {
            if e.error.kind() == io::ErrorKind::AlreadyExists {
                Error::DestinationExists(path.display().to_string())
            } else {
                e.error.into()
            }
        })?;
    }
    Ok(())
}

async fn copy(
    input: impl AsyncRead + Unpin,
    output: &mut (impl AsyncWrite + Unpin),
    total: Option<u64>,
    progress: &watch::Sender<Progress>,
    write_timeout: Option<Duration>,
) -> Result<()> {
    let mut input = input.take(total.unwrap_or(u64::MAX));
    let mut bytes = 0;
    let mut buffer = vec![0; 32 * 1024];
    progress.send_replace(Progress { bytes, total });
    loop {
        let len = tokio::time::timeout(TIMEOUT, input.read(&mut buffer)).await??;
        if len == 0 {
            if total.is_some_and(|total| bytes < total) {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            break;
        }
        let write = output.write_all(&buffer[..len]);
        match write_timeout {
            Some(timeout) => tokio::time::timeout(timeout, write).await??,
            None => write.await?,
        }
        bytes += len as u64;
        progress.send_replace(Progress { bytes, total });
    }
    let flush = output.flush();
    match write_timeout {
        Some(timeout) => tokio::time::timeout(timeout, flush).await??,
        None => flush.await?,
    }
    Ok(())
}

async fn upload(
    sftp: &SftpSession,
    local: &Path,
    remote: &str,
    overwrite: bool,
    progress: &watch::Sender<Progress>,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<()> {
    let (input, total, mode) = local_source(local).await?;
    if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return Err(Error::Cancelled);
    }
    let (dir, name) = remote.rsplit_once('/').unwrap_or((".", remote));
    if !valid_name(name) || remote.contains('\0') {
        return Err(Error::InvalidPath);
    }
    if let Some(metadata) = remote_destination(sftp, remote).await? {
        if !metadata.is_regular() {
            return Err(Error::InvalidPath);
        }
        if !overwrite {
            return Err(Error::DestinationExists(remote.into()));
        }
    }
    let temporary = format!("{dir}/.regulus-{}", regulus_core::Uuid::new_v4());
    let mut output = sftp
        .open_with_flags_and_attributes(
            temporary.clone(),
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            FileAttributes {
                permissions: Some(mode),
                ..Default::default()
            },
        )
        .await?;
    let copied = tokio::select! {
        biased;
        _ = &mut *cancel => Err(Error::Cancelled),
        // SFTP already times out each request, including the writes drained by flush.
        result = copy(input, &mut output, Some(total).filter(|&size| size != 0), progress, None) => result,
    };
    let closed = output.shutdown().await.map_err(Error::from);
    drop(output);
    let result = async {
        copied.and(closed)?;
        if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Err(Error::Cancelled);
        }
        if overwrite {
            replace_remote(sftp, &temporary, remote).await?;
        } else if let Err(error) = sftp.rename(temporary.clone(), remote).await {
            if remote_destination(sftp, remote)
                .await
                .is_ok_and(|meta| meta.is_some_and(|meta| meta.is_regular()))
            {
                return Err(Error::DestinationExists(remote.into()));
            }
            return Err(error.into());
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        if sftp.remove_file(temporary.clone()).await.is_err() {
            return Err(Error::PartialUpload(Box::new(error), temporary));
        }
        return Err(error);
    }
    Ok(())
}

async fn replace_remote(sftp: &SftpSession, temporary: &str, remote: &str) -> Result<()> {
    match sftp.posix_rename(temporary, remote).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::OverwriteUnsupported),
        Err(SftpError::Status(status))
            if matches!(
                status.status_code,
                StatusCode::Failure | StatusCode::PermissionDenied
            ) && remote_destination(sftp, remote)
                .await
                .is_ok_and(|meta| meta.is_some_and(|meta| meta.is_regular())) =>
        {
            Err(Error::OverwriteRefused(remote.into()))
        }
        Err(error) => Err(error.into()),
    }
}

async fn remote_destination(sftp: &SftpSession, path: &str) -> Result<Option<FileAttributes>> {
    match sftp.symlink_metadata(path).await {
        Ok(metadata) => Ok(Some(metadata)),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn download(
    sftp: &SftpSession,
    remote: &str,
    local: &Path,
    overwrite: bool,
    progress: &watch::Sender<Progress>,
) -> Result<()> {
    match tokio::fs::symlink_metadata(local).await {
        Ok(metadata) if !metadata.is_file() => return Err(Error::InvalidPath),
        Ok(_) if !overwrite => return Err(Error::DestinationExists(local.display().to_string())),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if !sftp.metadata(remote).await?.is_regular() {
        return Err(Error::InvalidPath);
    }
    let input = sftp.open(remote).await?;
    let attributes = input.metadata().await?;
    if !attributes.is_regular() {
        return Err(Error::InvalidPath);
    }
    let total = attributes.size.filter(|&size| size != 0);
    let (mut output, temp) = local_destination(local).await?;
    copy(input, &mut output, total, progress, Some(TIMEOUT)).await?;
    publish(output, temp, local, overwrite).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };

    #[tokio::test]
    async fn sftp_overwrite_refusal_reports_only_a_verified_existing_file() {
        use russh_sftp::{
            extensions,
            protocol::{Attrs, Packet, SftpString, Version},
            server::{self, Handler},
        };
        use std::collections::HashMap;

        struct RefusingServer(Option<u32>, StatusCode);

        impl Handler for RefusingServer {
            type Error = StatusCode;

            fn unimplemented(&self) -> StatusCode {
                StatusCode::OpUnsupported
            }

            async fn init(
                &mut self,
                _: u32,
                _: HashMap<String, String>,
            ) -> std::result::Result<Version, StatusCode> {
                let mut version = Version::new();
                version
                    .extensions
                    .insert(extensions::POSIX_RENAME.into(), "1".into());
                Ok(version)
            }

            async fn extended(
                &mut self,
                _: u32,
                request: String,
                _: Vec<u8>,
            ) -> std::result::Result<Packet, StatusCode> {
                assert_eq!(request, extensions::POSIX_RENAME);
                Err(self.1)
            }

            async fn lstat(
                &mut self,
                id: u32,
                path: SftpString,
            ) -> std::result::Result<Attrs, StatusCode> {
                assert_eq!(path, SftpString::from("/target.txt"));
                let permissions = self.0.ok_or(StatusCode::NoSuchFile)?;
                Ok(Attrs {
                    id,
                    attrs: FileAttributes {
                        permissions: Some(permissions),
                        ..Default::default()
                    },
                })
            }
        }

        for (permissions, status, refused) in [
            (Some(0o100644), StatusCode::Failure, true),
            (Some(0o100644), StatusCode::PermissionDenied, true),
            (None, StatusCode::Failure, false),
            (Some(0o040755), StatusCode::Failure, false),
            (Some(0o100644), StatusCode::OpUnsupported, false),
        ] {
            let (stream, peer) = tokio::io::duplex(1024);
            tokio::spawn(server::run(peer, RefusingServer(permissions, status)));
            let sftp = SftpSession::new(stream).await.unwrap();
            let error = replace_remote(&sftp, "/.regulus-temp", "/target.txt")
                .await
                .unwrap_err();
            if refused {
                assert_eq!(
                    error.to_string(),
                    "O arquivo de destino já existe e o servidor recusou a sobrescrita via SFTP: /target.txt"
                );
                assert!(matches!(error, Error::OverwriteRefused(path) if path == "/target.txt"));
            } else {
                assert!(
                    matches!(error, Error::Sftp(SftpError::Status(reply)) if reply.status_code == status)
                );
            }
        }
    }

    #[tokio::test]
    async fn a_closed_sftp_stream_invalidates_the_cached_session() {
        let (stream, mut peer) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move {
            let mut init = [0; 9];
            peer.read_exact(&mut init).await.unwrap();
            peer.write_all(b"\0\0\0\x05\x02\0\0\0\x03").await.unwrap();
            peer.flush().await.unwrap();
            // Close after the client asks for the directory.
            peer.read_u32().await.unwrap();
        });
        let mut session = Some(SftpSession::new(stream).await.unwrap());
        let result = session
            .as_ref()
            .unwrap()
            .canonicalize(".")
            .await
            .map(|_| Response::Done)
            .map_err(Error::from);
        assert!(result.is_err());
        reset_stale_session(&mut session, &result);
        assert!(session.is_none());
        server.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn sftp_flush_waits_for_writes_that_keep_making_progress() {
        async fn packet(stream: &mut tokio::io::DuplexStream) -> Vec<u8> {
            let len = stream.read_u32().await.unwrap();
            let mut body = vec![0; len as usize];
            stream.read_exact(&mut body).await.unwrap();
            body
        }

        let (stream, mut peer) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move {
            assert_eq!(packet(&mut peer).await[0], 1);
            peer.write_all(b"\0\0\0\x05\x02\0\0\0\x03").await.unwrap();
            let open = packet(&mut peer).await;
            assert_eq!(open[0], 3);
            peer.write_u32(10).await.unwrap();
            peer.write_u8(102).await.unwrap();
            peer.write_all(&open[1..5]).await.unwrap();
            peer.write_all(b"\0\0\0\x01h").await.unwrap();
            for _ in 0..10 {
                let write = packet(&mut peer).await;
                assert_eq!(write[0], 6);
                tokio::time::sleep(Duration::from_secs(2)).await;
                peer.write_u32(17).await.unwrap();
                peer.write_u8(101).await.unwrap();
                peer.write_all(&write[1..5]).await.unwrap();
                peer.write_all(&[0; 12]).await.unwrap();
            }
        });
        let sftp = SftpSession::new(stream).await.unwrap();
        let mut output = sftp
            .open_with_flags("test", OpenFlags::WRITE)
            .await
            .unwrap();
        let (progress, _) = watch::channel(Progress::default());
        let data = vec![0; 5 * 32 * 1024];
        let start = tokio::time::Instant::now();
        copy(
            data.as_slice(),
            &mut output,
            Some(data.len() as u64),
            &progress,
            None,
        )
        .await
        .unwrap();
        assert!(start.elapsed() >= Duration::from_secs(20));
        server.await.unwrap();
    }

    #[derive(Default)]
    struct FlushCounter {
        writes: usize,
        flushes: usize,
    }

    impl AsyncWrite for FlushCounter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            data: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.writes += 1;
            Poll::Ready(Ok(data.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flushes += 1;
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn copy_flushes_once_after_multiple_writes() {
        let data = vec![0; 64 * 1024];
        let mut output = FlushCounter::default();
        let (progress, _) = watch::channel(Progress::default());
        copy(
            data.as_slice(),
            &mut output,
            Some(data.len() as u64),
            &progress,
            Some(TIMEOUT),
        )
        .await
        .unwrap();
        assert_eq!(output.writes, 2);
        assert_eq!(output.flushes, 1);
    }

    #[test]
    fn remote_paths_do_not_use_local_path_separators() {
        assert_eq!(remote_child("/", "arquivo"), Some("/arquivo".into()));
        assert_eq!(remote_child("/tmp/", "a\\b"), Some("/tmp/a\\b".into()));
        for name in ["", ".", "..", "nested/file", "nul\0"] {
            assert_eq!(remote_child("/tmp", name), None);
        }
    }

    #[tokio::test]
    async fn progress_counts_bytes_and_detects_short_reads() {
        let (progress, state) = watch::channel(Progress::default());
        let mut output = Vec::new();
        copy(
            b"abc".as_slice(),
            &mut output,
            Some(3),
            &progress,
            Some(TIMEOUT),
        )
        .await
        .unwrap();
        assert_eq!(output, b"abc");
        assert_eq!(state.borrow().bytes, 3);
        assert_eq!(state.borrow().total, Some(3));
        assert!(
            matches!(copy(b"x".as_slice(), &mut output, Some(2), &progress, Some(TIMEOUT)).await, Err(Error::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof)
        );
    }
}
