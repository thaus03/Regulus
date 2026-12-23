use super::*;
use russh_sftp::client::RawSftpSession;
use std::{
    path::Component,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncSeekExt;

#[derive(Clone, Default)]
pub struct Resume(Arc<Mutex<Checkpoint>>);

#[derive(Default)]
struct Checkpoint {
    partial: Option<Partial>,
    offset: u64,
    source: Option<Stamp>,
    destination: Option<Observed>,
    status: Option<&'static str>,
}

#[derive(Clone)]
enum Partial {
    Remote(String),
    Local(Arc<tempfile::TempPath>),
}

#[derive(Clone, Copy, PartialEq)]
struct Stamp(u64, SystemTime);

#[derive(Clone, Copy, PartialEq)]
enum Observed {
    Missing,
    File(Option<Stamp>),
}

impl Resume {
    pub fn status(&self) -> Option<&'static str> {
        self.0.lock().unwrap().status
    }
}

fn local_stamp(metadata: &std::fs::Metadata) -> Option<Stamp> {
    Some(Stamp(metadata.len(), metadata.modified().ok()?))
}

fn remote_stamp(metadata: &FileAttributes) -> Option<Stamp> {
    Some(Stamp(
        metadata.size?,
        UNIX_EPOCH + Duration::from_secs(metadata.mtime?.into()),
    ))
}

async fn local_metadata(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn local_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

async fn upload_source(path: &Path) -> Result<(File, std::fs::Metadata, u32)> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() || local_link(&metadata) {
        return Err(Error::InvalidPath);
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        (metadata.permissions().mode() & 0o777) | 0o600
    };
    #[cfg(not(unix))]
    let mode = 0o600;
    Ok((file, metadata, mode))
}

async fn parents(sftp: &SftpSession, local: &Path, remote: &str) -> Result<()> {
    if remote.contains('\0')
        || remote.split('/').any(|s| s == "..")
        || local.components().any(|c| c == Component::ParentDir)
    {
        return Err(Error::InvalidPath);
    }
    let local_parents: Vec<_> = local
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    for parent in local_parents.into_iter().rev() {
        if !local_metadata(parent)
            .await?
            .is_some_and(|m| m.is_dir() && !local_link(&m))
        {
            return Err(Error::InvalidPath);
        }
    }
    let mut path = remote;
    let mut remote_parents = Vec::new();
    while let Some((parent, _)) = path.rsplit_once('/') {
        let parent = if parent.is_empty() { "/" } else { parent };
        remote_parents.push(parent);
        if parent == "/" {
            break;
        }
        path = parent;
    }
    for parent in remote_parents.into_iter().rev() {
        if !remote_destination(sftp, parent)
            .await?
            .is_some_and(|m| m.is_dir() && !m.is_symlink())
        {
            return Err(Error::InvalidPath);
        }
    }
    Ok(())
}

fn cancelled(cancel: &mut oneshot::Receiver<()>) -> Result<()> {
    match cancel.try_recv() {
        Err(oneshot::error::TryRecvError::Empty) => Ok(()),
        _ => Err(Error::Cancelled),
    }
}

async fn discard(sftp: &SftpSession, resume: &Resume) -> Result<()> {
    let partial = resume.0.lock().unwrap().partial.clone();
    if let Some(Partial::Remote(path)) = partial
        && remote_destination(sftp, &path).await?.is_some()
    {
        sftp.remove_file(path).await?;
    }
    let mut state = resume.0.lock().unwrap();
    state.partial = None;
    state.offset = 0;
    Ok(())
}

async fn destination(
    sftp: &SftpSession,
    local: &Path,
    remote: &str,
    upload: bool,
) -> Result<Observed> {
    if upload {
        match remote_destination(sftp, remote).await? {
            None => Ok(Observed::Missing),
            Some(meta) if meta.is_regular() => Ok(Observed::File(remote_stamp(&meta))),
            _ => Err(Error::InvalidPath),
        }
    } else {
        match local_metadata(local).await? {
            None => Ok(Observed::Missing),
            Some(meta) if meta.is_file() && !local_link(&meta) => {
                Ok(Observed::File(local_stamp(&meta)))
            }
            _ => Err(Error::InvalidPath),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn transfer(
    sftp: &SftpSession,
    (local, remote): (&Path, &str),
    upload: bool,
    overwrite: bool,
    resume: &Resume,
    progress: &watch::Sender<Progress>,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<()> {
    cancelled(cancel)?;
    if !remote.rsplit('/').next().is_some_and(valid_name) {
        return Err(Error::InvalidPath);
    }
    let local = local.components().collect::<PathBuf>();
    let local = local.as_path();
    parents(sftp, local, remote).await?;
    let observed = destination(sftp, local, remote, upload).await?;
    let name = || {
        if upload {
            remote.into()
        } else {
            local.display().to_string()
        }
    };
    let (partial, mut offset, previous_source, previous_dest) = {
        let state = resume.0.lock().unwrap();
        (
            state.partial.clone(),
            state.offset,
            state.source,
            state.destination,
        )
    };
    let changed_destination = previous_dest.is_some_and(|old| old != observed);
    if matches!(observed, Observed::File(_)) && (!overwrite || changed_destination) {
        discard(sftp, resume).await?;
        let mut state = resume.0.lock().unwrap();
        state.destination = None;
        if changed_destination {
            state.status = Some("Reiniciado");
        }
        return Err(Error::DestinationExists(name()));
    }

    let (mut input, total, stamp, mode): (Box<dyn Input>, _, _, _) = if upload {
        let meta = local_metadata(local)
            .await?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if local_link(&meta) || !meta.is_file() {
            return Err(Error::InvalidPath);
        }
        let (file, metadata, mode) = upload_source(local).await?;
        (
            Box::new(file),
            Some(metadata.len()),
            local_stamp(&metadata),
            mode,
        )
    } else {
        if !remote_destination(sftp, remote)
            .await?
            .is_some_and(|m| m.is_regular())
        {
            return Err(Error::InvalidPath);
        }
        let file = sftp.open(remote).await?;
        let meta = file.metadata().await?;
        if !meta.is_regular() {
            return Err(Error::InvalidPath);
        }
        (
            Box::new(file),
            meta.size.filter(|&size| size != 0),
            remote_stamp(&meta),
            0,
        )
    };

    let partial = if let Some(partial) = partial {
        let length = match &partial {
            Partial::Remote(path) => remote_destination(sftp, path)
                .await?
                .filter(|m| m.is_regular())
                .and_then(|m| m.size),
            Partial::Local(path) => local_metadata(path.as_ref().as_ref())
                .await?
                .filter(|m| m.is_file() && !local_link(m))
                .map(|m| m.len()),
        };
        if offset != 0
            && length == Some(offset)
            && stamp.is_some()
            && previous_source == stamp
            && previous_dest == Some(observed)
            && observed != Observed::File(None)
            && total.is_some_and(|total| offset <= total)
        {
            resume.0.lock().unwrap().status = Some("Retomado");
            Some(partial)
        } else {
            discard(sftp, resume).await?;
            offset = 0;
            resume.0.lock().unwrap().status = Some("Reiniciado");
            None
        }
    } else {
        None
    };

    let (mut output, partial): (Box<dyn Output>, _) = match partial {
        Some(Partial::Remote(path)) => {
            let file = sftp.open_with_flags(&path, OpenFlags::WRITE).await?;
            (Box::new(file), Partial::Remote(path))
        }
        Some(Partial::Local(path)) => {
            let file = File::options()
                .write(true)
                .open(AsRef::<Path>::as_ref(path.as_ref()))
                .await?;
            (Box::new(file), Partial::Local(path))
        }
        None if upload => {
            let (dir, name) = remote.rsplit_once('/').unwrap_or((".", remote));
            if !valid_name(name) {
                return Err(Error::InvalidPath);
            }
            let path = format!("{dir}/.regulus-{}", regulus_core::Uuid::new_v4());
            let file = sftp
                .open_with_flags_and_attributes(
                    &path,
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                    FileAttributes {
                        permissions: Some(mode),
                        ..Default::default()
                    },
                )
                .await?;
            (Box::new(file), Partial::Remote(path))
        }
        None => {
            let (file, path) = local_destination(local).await?;
            (Box::new(file), Partial::Local(Arc::new(path)))
        }
    };
    {
        let mut state = resume.0.lock().unwrap();
        state.partial = Some(partial.clone());
        state.source = stamp;
        state.destination = Some(observed);
    }
    let result = async {
        const UPLOAD_CHECKPOINT_BYTES: u64 = 8 * 1024 * 1024;
        if offset > 0 {
            input.seek(io::SeekFrom::Start(offset)).await?;
            output.seek(io::SeekFrom::Start(offset)).await?;
        }
        progress.send_replace(Progress {
            bytes: offset,
            total,
        });
        let mut buffer = vec![0; 256 * 1024];
        let mut input = input.take(total.map_or(u64::MAX, |n| n - offset));
        let mut checkpoint = offset;
        loop {
            cancelled(cancel)?;
            let size = tokio::select! {
                biased;
                _ = &mut *cancel => return Err(Error::Cancelled),
                size = tokio::time::timeout(TIMEOUT, input.read(&mut buffer)) => size??,
            };
            if size == 0 {
                break;
            }
            tokio::time::timeout(TIMEOUT, output.write_all(&buffer[..size])).await??;
            offset += size as u64;
            if !upload || offset - checkpoint >= UPLOAD_CHECKPOINT_BYTES {
                tokio::time::timeout(TIMEOUT, output.flush()).await??;
                checkpoint = offset;
                resume.0.lock().unwrap().offset = checkpoint;
            }
            progress.send_replace(Progress {
                bytes: checkpoint,
                total,
            });
        }
        if total.is_some_and(|n| n != offset) {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        if checkpoint != offset || offset == 0 {
            tokio::time::timeout(TIMEOUT, output.flush()).await??;
            resume.0.lock().unwrap().offset = offset;
            progress.send_replace(Progress {
                bytes: offset,
                total,
            });
        }
        output.shutdown().await?;
        Ok(())
    }
    .await;
    drop(output);
    let result = async {
        result?;
        cancelled(cancel)?;
        parents(sftp, local, remote).await?;
        let latest = destination(sftp, local, remote, upload).await?;
        if matches!(latest, Observed::File(_)) && (!overwrite || observed != latest) {
            return Err(Error::DestinationExists(name()));
        }
        cancelled(cancel)?;
        match partial {
            Partial::Remote(path) if overwrite && latest != Observed::Missing => {
                replace_remote(sftp, &path, remote).await?
            }
            Partial::Remote(path) => {
                if let Err(error) = sftp.rename(path, remote).await {
                    if matches!(
                        destination(sftp, local, remote, true).await,
                        Ok(Observed::File(_))
                    ) {
                        return Err(Error::DestinationExists(name()));
                    }
                    return Err(error.into());
                }
            }
            Partial::Local(path) => {
                resume.0.lock().unwrap().partial = None;
                let path = Arc::try_unwrap(path).map_err(|_| Error::Unavailable)?;
                if overwrite && latest != Observed::Missing {
                    path.persist(local).map_err(|e| e.error)?;
                } else {
                    path.persist_noclobber(local).map_err(|e| {
                        if e.error.kind() == io::ErrorKind::AlreadyExists {
                            Error::DestinationExists(name())
                        } else {
                            e.error.into()
                        }
                    })?;
                }
            }
        }
        Ok(())
    }
    .await;
    if result.is_ok() {
        let mut state = resume.0.lock().unwrap();
        *state = Checkpoint {
            status: state.status,
            ..Default::default()
        };
    } else if result
        .as_ref()
        .is_err_and(|error| !super::is_connection_error(error))
    {
        discard(sftp, resume).await?;
        resume.0.lock().unwrap().destination = None;
    }
    result
}

trait Input: AsyncRead + tokio::io::AsyncSeek + Unpin + Send {}
impl<T: AsyncRead + tokio::io::AsyncSeek + Unpin + Send> Input for T {}
trait Output: AsyncWrite + tokio::io::AsyncSeek + Unpin + Send {}
impl<T: AsyncWrite + tokio::io::AsyncSeek + Unpin + Send> Output for T {}

pub(super) async fn folder(
    ssh: &client::Handle<Handler>,
    sftp: &SftpSession,
    local: PathBuf,
    remote: String,
    upload: bool,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Vec<(String, Result<Command>)>> {
    let remote = remote.trim_end_matches('/').to_owned();
    if !remote.rsplit('/').next().is_some_and(valid_name) {
        return Err(Error::InvalidPath);
    }
    let local = local.components().collect::<PathBuf>();
    let local_root = local.clone();
    let remote_root = remote.clone();
    let mkdir = if upload {
        let raw = RawSftpSession::new(open_channel(ssh, ChannelRequest::Sftp).await?.into_stream());
        raw.init().await?;
        Some(raw)
    } else {
        None
    };
    let mut stack = vec![(local, remote, true)];
    let mut items = Vec::new();
    while let Some((local, remote, root)) = stack.pop() {
        cancelled(cancel)?;
        let label = if upload {
            local
                .strip_prefix(&local_root)
                .unwrap_or(&local)
                .display()
                .to_string()
        } else {
            remote
                .strip_prefix(&remote_root)
                .unwrap_or(&remote)
                .trim_start_matches('/')
                .to_owned()
        };
        let result = async {
            parents(sftp, &local, &remote).await?;
            let directory = if upload {
                let meta = local_metadata(&local)
                    .await?
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
                if local_link(&meta) {
                    return Err(Error::SkippedLink);
                }
                if !meta.is_file() && !meta.is_dir() {
                    return Err(Error::InvalidPath);
                }
                meta.is_dir()
            } else {
                let meta = sftp.symlink_metadata(&remote).await?;
                if meta.is_symlink() {
                    return Err(Error::SkippedLink);
                }
                if !meta.is_regular() && !meta.is_dir() {
                    return Err(Error::InvalidPath);
                }
                meta.is_dir()
            };
            if !directory {
                if root {
                    return Err(Error::InvalidPath);
                }
                return Ok(Some(Command::SftpTransfer {
                    local,
                    remote,
                    upload,
                    overwrite: false,
                    resume: Resume::default(),
                }));
            }
            if let Some(raw) = &mkdir {
                match remote_destination(sftp, &remote).await? {
                    Some(m) if m.is_dir() && !m.is_symlink() => {}
                    Some(_) => return Err(Error::InvalidPath),
                    None => {
                        raw.mkdir(
                            &remote,
                            FileAttributes {
                                permissions: Some(0o700),
                                ..Default::default()
                            },
                        )
                        .await?;
                    }
                }
                let mut children = tokio::fs::read_dir(&local).await?;
                while let Some(child) = children.next_entry().await? {
                    let name = child.file_name();
                    if let Some(path) = name.to_str().and_then(|name| remote_child(&remote, name)) {
                        stack.push((child.path(), path, false));
                    } else {
                        items.push((
                            child
                                .path()
                                .strip_prefix(&local_root)
                                .unwrap_or(&child.path())
                                .display()
                                .to_string(),
                            Err(Error::InvalidPath),
                        ));
                    }
                }
            } else {
                match local_metadata(&local).await? {
                    Some(m) if m.is_dir() && !local_link(&m) => {}
                    Some(_) => return Err(Error::InvalidPath),
                    None => {
                        #[cfg(unix)]
                        tokio::fs::DirBuilder::new()
                            .mode(0o700)
                            .create(&local)
                            .await?;
                        #[cfg(not(unix))]
                        tokio::fs::create_dir(&local).await?;
                    }
                }
                for child in sftp.read_dir(&remote).await? {
                    let name = child.file_name();
                    if matches!(name.as_str(), "." | "..") {
                        continue;
                    }
                    if let Some(path) = remote_child(&remote, &name)
                        && !name.contains(['\\', ':'])
                        && matches!(
                            Path::new(&name).components().next(),
                            Some(Component::Normal(_))
                        )
                    {
                        stack.push((local.join(&name), path, false));
                    } else {
                        items.push((
                            format!("{label}/{name}").trim_start_matches('/').to_owned(),
                            Err(Error::InvalidPath),
                        ));
                    }
                }
            }
            Ok(None)
        }
        .await;
        match result {
            Ok(Some(command)) => items.push((label, Ok(command))),
            Ok(None) => {}
            Err(error) if root || super::is_connection_error(&error) => return Err(error),
            Err(error) => items.push((label, Err(error))),
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(items)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use russh_sftp::{
        protocol::{Attrs, Handle, SftpHandle, SftpString, Status},
        server::{self, Handler},
    };

    #[tokio::test]
    async fn upload_open_rejects_a_replacement_symlink() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let target = root.path().join("target");
        std::fs::write(&source, "source").unwrap();
        std::fs::write(&target, "target").unwrap();
        assert!(local_metadata(&source).await.unwrap().unwrap().is_file());
        std::fs::remove_file(&source).unwrap();
        std::os::unix::fs::symlink(&target, &source).unwrap();
        assert!(upload_source(&source).await.is_err());
    }

    #[tokio::test]
    async fn cancellation_during_final_destination_check_discards_the_upload() {
        struct CancellingServer {
            cancel: Option<oneshot::Sender<()>>,
            partial: Option<SftpString>,
            closed: bool,
            removed: Option<oneshot::Sender<()>>,
        }

        impl Handler for CancellingServer {
            type Error = StatusCode;

            fn unimplemented(&self) -> StatusCode {
                StatusCode::OpUnsupported
            }

            async fn lstat(
                &mut self,
                id: u32,
                path: SftpString,
            ) -> std::result::Result<Attrs, StatusCode> {
                if path == "target" {
                    if self.closed {
                        self.cancel.take().unwrap().send(()).unwrap();
                    }
                    return Err(StatusCode::NoSuchFile);
                }
                let permissions = if path == "." {
                    0o040700
                } else {
                    assert_eq!(self.partial.as_ref(), Some(&path));
                    0o100600
                };
                Ok(Attrs {
                    id,
                    attrs: FileAttributes {
                        permissions: Some(permissions),
                        ..Default::default()
                    },
                })
            }

            async fn open(
                &mut self,
                id: u32,
                path: SftpString,
                _: OpenFlags,
                _: FileAttributes,
            ) -> std::result::Result<Handle, StatusCode> {
                self.partial = Some(path);
                Ok(Handle {
                    id,
                    handle: SftpHandle::default(),
                })
            }

            async fn close(
                &mut self,
                id: u32,
                _: SftpHandle,
            ) -> std::result::Result<Status, StatusCode> {
                self.closed = true;
                Ok(ok_status(id))
            }

            async fn remove(
                &mut self,
                id: u32,
                path: SftpString,
            ) -> std::result::Result<Status, StatusCode> {
                assert_eq!(self.partial.take(), Some(path));
                self.removed.take().unwrap().send(()).unwrap();
                Ok(ok_status(id))
            }
        }

        fn ok_status(id: u32) -> Status {
            Status {
                id,
                status_code: StatusCode::Ok,
                error_message: String::new(),
                language_tag: String::new(),
            }
        }

        let source = tempfile::NamedTempFile::new().unwrap();
        let (cancel, mut cancelled) = oneshot::channel();
        let (removed, removal) = oneshot::channel();
        let (stream, peer) = tokio::io::duplex(1024);
        tokio::spawn(server::run(
            peer,
            CancellingServer {
                cancel: Some(cancel),
                partial: None,
                closed: false,
                removed: Some(removed),
            },
        ));
        let sftp = SftpSession::new(stream).await.unwrap();
        let resume = Resume::default();
        let (progress, _) = watch::channel(Progress::default());
        assert!(matches!(
            transfer(
                &sftp,
                (source.path(), "target"),
                true,
                false,
                &resume,
                &progress,
                &mut cancelled
            )
            .await,
            Err(Error::Cancelled)
        ));
        removal.await.unwrap();
        assert!(resume.0.lock().unwrap().partial.is_none());
    }
}
