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
        fs::create_dir_all(config_dir)?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(config_dir.join("instance.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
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
