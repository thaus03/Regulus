use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use eframe::egui::{self, ViewportCommand};

const POLL_INTERVAL: Duration = Duration::from_millis(150);
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_EXPIRY: Duration = Duration::from_secs(30);
const REQUEST_PREFIX: &str = "focus-";

pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    pub fn acquire(config_dir: &Path) -> io::Result<Option<Self>> {
        let file = open_lock(config_dir)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

#[cfg(not(unix))]
fn open_lock(config_dir: &Path) -> io::Result<File> {
    fs::create_dir_all(config_dir)?;
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(config_dir.join("instance.lock"))
}

#[cfg(unix)]
fn open_lock(config_dir: &Path) -> io::Result<File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    use rustix::fs::{self as unix_fs, AtFlags, FileType, Mode, OFlags};

    const LOCK_NAME: &str = "instance.lock";
    let original = match fs::symlink_metadata(config_dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(config_dir)?;
            fs::symlink_metadata(config_dir)?
        }
        Err(error) => return Err(error),
    };
    if !original.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "A configuração do Regulus precisa estar em um diretório real, sem link simbólico.",
        ));
    }
    require_owner(original.uid(), "O diretório de configuração")?;

    let directory = File::from(unix_fs::open(
        config_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    let metadata = directory.metadata()?;
    if (metadata.dev(), metadata.ino()) != (original.dev(), original.ino()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "O diretório de configuração do Regulus mudou durante a abertura.",
        ));
    }
    require_owner(metadata.uid(), "O diretório de configuração")?;
    if metadata.mode() & 0o7777 != 0o700 {
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    }

    let lock_mode = Mode::RUSR | Mode::WUSR;
    match unix_fs::statat(&directory, LOCK_NAME, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(metadata) => {
            require_lock_file(
                metadata.st_uid,
                FileType::from_raw_mode(metadata.st_mode) == FileType::RegularFile,
            )?;
            if metadata.st_mode & 0o7777 != 0o600 {
                // Only the owner can change entries in this already-private directory.
                unix_fs::chmodat(&directory, LOCK_NAME, lock_mode, AtFlags::empty())?;
            }
        }
        Err(rustix::io::Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }

    let file = File::from(unix_fs::openat(
        &directory,
        LOCK_NAME,
        OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        lock_mode,
    )?);
    let metadata = file.metadata()?;
    require_lock_file(metadata.uid(), metadata.is_file())?;
    if metadata.mode() & 0o7777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[cfg(unix)]
fn require_owner(uid: u32, description: &str) -> io::Result<()> {
    if uid != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{description} pertence a outro usuário."),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn require_lock_file(uid: u32, is_file: bool) -> io::Result<()> {
    require_owner(uid, "O arquivo de bloqueio do Regulus")?;
    if !is_file {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "O caminho do bloqueio do Regulus não é um arquivo regular.",
        ));
    }
    Ok(())
}

pub fn request_activation(config_dir: &Path) -> io::Result<bool> {
    let request = create_request(&config_dir.join("activation"))?;
    let deadline = Instant::now() + ACTIVATION_TIMEOUT;
    loop {
        if !request.try_exists()? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn create_request(directory: &Path) -> io::Result<tempfile::TempPath> {
    fs::create_dir_all(directory)?;
    Ok(tempfile::Builder::new()
        .prefix(REQUEST_PREFIX)
        .tempfile_in(directory)?
        .into_temp_path())
}

pub struct Activation {
    directory: PathBuf,
    stop: Sender<()>,
    watcher: Option<JoinHandle<()>>,
    last_attempt: Option<Instant>,
}

impl Activation {
    pub fn watch(config_dir: &Path, ctx: egui::Context) -> io::Result<Self> {
        let directory = config_dir.join("activation");
        let watched = directory.clone();
        let (stop, rx) = mpsc::channel();
        let watcher = thread::Builder::new()
            .name("regulus-activation".into())
            .spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(POLL_INTERVAL) {
                    if requests(&watched).next().is_some() {
                        ctx.request_repaint();
                    }
                }
            })?;

        Ok(Self {
            directory,
            stop,
            watcher: Some(watcher),
            last_attempt: None,
        })
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        let (focused, minimized) = ctx.input(|input| {
            let viewport = input.viewport();
            (
                viewport.focused.unwrap_or(input.focused),
                viewport.minimized,
            )
        });
        if !process_requests(&self.directory, focused && minimized != Some(true)) {
            self.last_attempt = None;
        } else if self
            .last_attempt
            .is_none_or(|last| last.elapsed() >= POLL_INTERVAL)
        {
            self.last_attempt = Some(Instant::now());
            if minimized != Some(false) {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            }
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
    }
}

impl Drop for Activation {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

fn requests(directory: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(REQUEST_PREFIX.as_bytes())
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
}

fn process_requests(directory: &Path, focused: bool) -> bool {
    let mut pending = false;
    for entry in requests(directory) {
        let expired = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= REQUEST_EXPIRY);
        if expired || focused {
            let _ = fs::remove_file(entry.path());
        } else {
            pending = true;
        }
    }
    pending
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicting_lock_is_released_when_owner_drops() {
        let config = tempfile::tempdir().unwrap();
        let owner = InstanceLock::acquire(config.path()).unwrap().unwrap();
        assert!(InstanceLock::acquire(config.path()).unwrap().is_none());
        drop(owner);
        assert!(config.path().join("instance.lock").is_file());
        assert!(InstanceLock::acquire(config.path()).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn unix_permissions_are_private_on_creation_and_repair() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("regulus");
        let lock = config.join("instance.lock");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;

        drop(InstanceLock::acquire(&config).unwrap().unwrap());
        assert_eq!(mode(&config), 0o700);
        assert_eq!(mode(&lock), 0o600);

        fs::set_permissions(&config, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o444)).unwrap();
        drop(InstanceLock::acquire(&config).unwrap().unwrap());
        assert_eq!(mode(&config), 0o700);
        assert_eq!(mode(&lock), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_config_directory_without_changing_target_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("unrelated");
        let config = root.path().join("regulus");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&target, &config).unwrap();

        let result = InstanceLock::acquire(&config);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(!target.join("instance.lock").exists());
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidData));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_lock_without_changing_target_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let config = tempfile::tempdir().unwrap();
        let target = config.path().join("unrelated");
        File::create(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, config.path().join("instance.lock")).unwrap();

        let result = InstanceLock::acquire(config.path());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidData));
    }

    #[test]
    fn activation_is_acknowledged_only_once_focused() {
        let config = tempfile::tempdir().unwrap();
        let directory = config.path().join("activation");
        let first = create_request(&directory).unwrap();
        let second = create_request(&directory).unwrap();
        assert!(process_requests(&directory, false));
        assert!(first.exists() && second.exists());
        assert!(!process_requests(&directory, true));
        assert!(!first.exists() && !second.exists());
    }
}
