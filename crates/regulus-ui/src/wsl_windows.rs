use std::{
    ffi::OsString,
    io::{Read, Write},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use conpty_oxide::{ConPtyBackend, SessionOptions, Size as PtySize, blocking};
use eframe::egui;
use regulus_core::WslSettings;
use regulus_ssh::Size;
use windows_sys::Win32::System::{
    SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
};

fn executable() -> Result<PathBuf, String> {
    let mut buffer = [0; 260];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err("Não foi possível localizar o diretório do sistema do Windows.".into());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..len])).join("wsl.exe"))
}

fn installed(program: &Path) -> Result<Vec<String>, String> {
    let output = Command::new(program)
        .args(["--list", "--quiet"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("Não foi possível executar wsl.exe: {error}"))?;
    if !output.status.success() {
        return Err("Não foi possível listar as distribuições. Verifique se o WSL está instalado e configurado.".into());
    }
    super::parse_distros(&output.stdout).map_err(str::to_owned)
}

type DistroList = Result<Vec<String>, String>;

#[derive(Default)]
pub struct Discovery {
    receiver: Option<mpsc::Receiver<DistroList>>,
    result: Option<DistroList>,
}

impl Discovery {
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Result<&[String], &String>> {
        if self.result.is_none() && self.receiver.is_none() {
            let (tx, rx) = mpsc::channel();
            let ctx = ctx.clone();
            match thread::Builder::new()
                .name("wsl-discovery".into())
                .spawn(move || {
                    let _ = tx.send(executable().and_then(|program| installed(&program)));
                    ctx.request_repaint();
                }) {
                Ok(_) => self.receiver = Some(rx),
                Err(error) => self.result = Some(Err(error.to_string())),
            }
        }
        if let Some(rx) = &self.receiver {
            self.result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Não foi possível listar as distribuições WSL.".into()))
                }
            };
            if self.result.is_some() {
                self.receiver = None;
            }
        }
        self.result.as_ref().map(|result| result.as_deref())
    }

    pub fn installed(&self) -> &[String] {
        self.result
            .as_ref()
            .and_then(|result| result.as_deref().ok())
            .unwrap_or_default()
    }
}

pub enum Event {
    Connected,
    Output(Vec<u8>),
    Closed(String),
}

pub struct Connection {
    pub events: mpsc::Receiver<Event>,
    input: mpsc::SyncSender<Vec<u8>>,
    pending_size: Arc<Mutex<PtySize>>,
    _stop: mpsc::Sender<()>,
}

fn pty_size(size: Size) -> PtySize {
    let dimension = |value: u32| value.clamp(1, u32::from(PtySize::MAX_DIMENSION)) as u16;
    PtySize::try_new(dimension(size.cols), dimension(size.rows)).unwrap()
}

impl Connection {
    #[cfg(test)]
    pub fn for_test(size: Size) -> Self {
        Self {
            events: mpsc::channel().1,
            input: mpsc::sync_channel(1).0,
            pending_size: Arc::new(Mutex::new(pty_size(size))),
            _stop: mpsc::channel().0,
        }
    }

    pub fn open(ctx: &egui::Context, settings: WslSettings, size: Size) -> Result<Self, String> {
        let (outgoing, events) = mpsc::sync_channel(64);
        let (input, incoming) = mpsc::sync_channel(32);
        let (stop, stopped) = mpsc::channel();
        let pending_size = Arc::new(Mutex::new(pty_size(size)));
        let requested_size = Arc::clone(&pending_size);
        let ctx = ctx.clone();
        thread::Builder::new()
            .name("wsl-session".into())
            .spawn(move || {
                let send = |event| {
                    let delivered = outgoing.send(event).is_ok();
                    ctx.request_repaint();
                    delivered
                };
                let result = run(settings, requested_size, incoming, stopped, &send);
                if let Err(error) = result {
                    send(Event::Closed(error));
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            events,
            input,
            pending_size,
            _stop: stop,
        })
    }

    pub fn input(&self, bytes: Vec<u8>) -> bool {
        self.input.try_send(bytes).is_ok()
    }

    pub fn resize(&self, size: Size) {
        *self.pending_size.lock().unwrap() = pty_size(size);
    }
}

fn run(
    settings: WslSettings,
    size: Arc<Mutex<PtySize>>,
    incoming: mpsc::Receiver<Vec<u8>>,
    stopped: mpsc::Receiver<()>,
    send: &(impl Fn(Event) -> bool + Sync),
) -> Result<(), String> {
    let program = executable()?;
    let distros = installed(&program)?;
    let args = super::arguments(&settings, &distros).map_err(str::to_owned)?;
    if stopped.try_recv() == Err(mpsc::TryRecvError::Disconnected) {
        return Ok(());
    }
    let mut applied = *size.lock().unwrap();
    let backend = ConPtyBackend::system().map_err(|error| error.to_string())?;
    let options = SessionOptions::new().size(applied).backend(backend);
    let session = blocking::Command::new(program)
        .args(args)
        .spawn_with(options)
        .map_err(|error| format!("Não foi possível iniciar a sessão WSL: {error}"))?;
    let blocking::SessionParts {
        mut child,
        mut output,
        mut input,
        controller,
        ..
    } = session.into_parts();
    if !send(Event::Connected) {
        return Ok(());
    }
    thread::scope(|scope| {
        scope.spawn(move || {
            for bytes in incoming {
                if input.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        let reader = scope.spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                match output.read(&mut buffer) {
                    Ok(0) => return Ok(()),
                    Ok(len) if !send(Event::Output(buffer[..len].to_vec())) => return Ok(()),
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.to_string()),
                }
            }
        });
        let result = loop {
            if stopped.recv_timeout(Duration::from_millis(20))
                != Err(mpsc::RecvTimeoutError::Timeout)
            {
                break Ok(());
            }
            if reader.is_finished() {
                let status = match child.try_wait() {
                    Ok(status) => status,
                    Err(error) => break Err(error.to_string()),
                };
                let read_result = match reader.join() {
                    Ok(result) => result,
                    Err(_) => break Err("Falha na leitura do terminal WSL.".into()),
                };
                let message = match (status, read_result) {
                    (Some(status), _) => {
                        format!("A sessão WSL encerrou (código {}).", status.code())
                    }
                    (None, Err(error)) => format!("Falha na leitura do terminal WSL: {error}"),
                    (None, Ok(())) => "O terminal WSL foi encerrado.".into(),
                };
                break Err(message);
            }
            let requested = *size.lock().unwrap();
            if requested != applied {
                if let Err(error) = controller.resize(requested) {
                    break Err(format!(
                        "Não foi possível redimensionar o terminal WSL: {error}"
                    ));
                }
                applied = requested;
            }
        };
        if let Err(error) = result {
            send(Event::Closed(error));
        }
        drop(child);
        drop(controller);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_keeps_distro_after_sender_disconnects() {
        let (sender, receiver) = mpsc::channel();
        let distros = vec!["Ubuntu-24.04".to_owned()];
        let mut discovery = Discovery {
            receiver: Some(receiver),
            result: None,
        };
        let ctx = egui::Context::default();
        assert!(discovery.poll(&ctx).is_none());
        sender.send(Ok(distros.clone())).unwrap();
        drop(sender);

        assert_eq!(discovery.poll(&ctx), Some(Ok(distros.as_slice())));
        assert_eq!(discovery.poll(&ctx), Some(Ok(distros.as_slice())));
        assert_eq!(discovery.installed(), distros);
    }
}
