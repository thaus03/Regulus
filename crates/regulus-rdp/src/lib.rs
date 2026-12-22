mod clipboard;
mod diagnostic;
mod fallback;
mod trust;

use std::{
    io::Write as _,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};

use clipboard::{Clipboard, ClipboardAction, LocalClipboard, PendingPaste};
pub use fallback::launch_system_client;
pub use ironrdp::input::{MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp::{
    cliprdr::CliprdrClient,
    connector::{
        self, ClientConnector, ClientConnectorState, DesktopSize, Sequence,
        connection_activation::{ConnectionActivationFactory, ConnectionActivationState},
    },
    core::WriteBuf,
    displaycontrol::client::DisplayControlClient,
    dvc::DrdynvcClient,
    graphics::image_processing::PixelFormat,
    input::Database,
    pdu::{
        gcc,
        input::fast_path::{FastPathInputEvent, KeyboardFlags},
        nego::SecurityProtocol,
        rdp::capability_sets::MajorPlatformType,
    },
    session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput, image::DecodedImage},
};
use ironrdp_tokio::{FramedWrite as _, TokioFramed};
use regulus_core::RdpSettings;
use tokio::{
    net::TcpStream,
    sync::{Mutex, mpsc, oneshot, watch},
    time::{Instant, timeout},
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{self, pki_types::ServerName},
};
use trust::{Pins, Verifier, fingerprint};
use x509_cert::der::Decode as _;
use zeroize::Zeroizing;

const NETWORK_TIMEOUT: Duration = Duration::from_secs(20);
const CLIPBOARD_ACK_TIMEOUT: Duration = Duration::from_secs(3);
type Result<T> = std::result::Result<T, RdpError>;
type Transport = TokioFramed<TlsStream<TcpStream>>;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct RdpError {
    message: &'static str,
    details: Option<String>,
}

impl RdpError {
    const fn new(message: &'static str) -> Self {
        Self {
            message,
            details: None,
        }
    }

    fn at(mut self, phase: &str) -> Self {
        self.details = Some(phase.into());
        self
    }

    fn caused_by(self, phase: &str, cause: &(dyn std::error::Error + 'static)) -> Self {
        self.at(&format!("{phase}: {}", diagnostic::cause_chain(cause)))
    }

    pub fn details(&self) -> Option<&str> {
        self.details.as_deref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

impl Size {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width: width.clamp(200, 3840) & !1,
            height: height.clamp(200, 2160),
        }
    }
}

pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
}

pub enum Trust {
    Once,
    Always,
}

pub enum Event {
    Certificate {
        endpoint: String,
        fingerprint: String,
        reply: oneshot::Sender<Trust>,
    },
    Connected,
    ResizeUnsupported,
    ClipboardOffered {
        has_formats: bool,
    },
    Clipboard(String),
    ClipboardUnavailable(&'static str),
    Closed(Option<RdpError>),
}

pub enum Command {
    Input(Vec<Operation>),
    SynchronizeKeyboard(KeyboardLocks),
    ReleaseInput,
    Resize(Size),
    Clipboard(String),
    Paste(String, PasteModifiers),
    PasteRemote(PasteModifiers),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PasteModifiers {
    pub shift: bool,
    pub alt: bool,
    pub right_alt: bool,
}

#[derive(Clone, Copy)]
pub enum ClipboardShortcut {
    Copy,
    Cut,
    Paste,
}

impl ClipboardShortcut {
    pub fn scancode(self, keyboard_layout: u32) -> Scancode {
        Scancode::from_u16(match (self, keyboard_layout) {
            (Self::Copy, 0x0001_0409) => 0x17,
            (Self::Cut, 0x0001_0409) => 0x30,
            (Self::Paste, 0x0001_0409) => 0x34,
            (Self::Copy, _) => 0x2e,
            (Self::Cut, _) => 0x2d,
            (Self::Paste, _) => 0x2f,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardLocks {
    pub scroll: bool,
    pub num: bool,
    pub caps: bool,
    pub kana: bool,
}

pub struct Connection {
    pub events: mpsc::UnboundedReceiver<Event>,
    pub frames: watch::Receiver<Option<Arc<Frame>>>,
    commands: mpsc::Sender<Command>,
    _cancel: oneshot::Sender<()>,
    approval: Arc<CertificateApproval>,
}

#[derive(Default)]
struct CertificateApproval {
    endpoint: String,
    fingerprint: OnceLock<String>,
}

impl CertificateApproval {
    fn for_endpoint(endpoint: String, previous: Option<&Arc<Self>>) -> Arc<Self> {
        match previous {
            Some(approval) if approval.endpoint == endpoint => Arc::clone(approval),
            _ => Arc::new(Self {
                endpoint,
                ..Self::default()
            }),
        }
    }

    fn effective_pin(&self, saved: Option<String>) -> Result<Option<String>> {
        let temporary = self.fingerprint.get();
        if let (Some(saved), Some(temporary)) = (&saved, temporary)
            && saved != temporary
        {
            return Err(
                RdpError::new("O certificado RDP mudou. A conexão foi bloqueada.")
                    .at("Confiança do certificado"),
            );
        }
        Ok(saved.or_else(|| temporary.cloned()))
    }
}

impl Connection {
    pub fn send(&self, command: Command) -> bool {
        send_command(&self.commands, command)
    }
}

fn send_command(commands: &mpsc::Sender<Command>, command: Command) -> bool {
    // Keep room for input transitions while a clipboard paste pauses the receiver.
    if commands.capacity() <= commands.max_capacity() / 2
        && matches!(&command, Command::Input(ops) if ops.iter().all(|op| matches!(op, Operation::MouseMove(_))))
    {
        return !commands.is_closed();
    }
    commands.try_send(command).is_ok()
}

pub struct RdpClient {
    pins: Arc<Mutex<Pins>>,
}

impl RdpClient {
    pub fn new(directory: &Path) -> Self {
        Self {
            pins: Arc::new(Mutex::new(Pins::new(directory))),
        }
    }

    pub fn connect(
        &self,
        settings: RdpSettings,
        password: Zeroizing<String>,
        size: Size,
        keyboard_layout: u32,
        resize_from: Option<&Connection>,
        wake: impl Fn() + Send + 'static,
    ) -> std::io::Result<Connection> {
        let (commands, rx) = mpsc::channel(128);
        let (tx, events) = mpsc::unbounded_channel();
        let (frames_tx, frames) = watch::channel(None);
        let approval = CertificateApproval::for_endpoint(
            fallback::endpoint(
                rdp_host(&settings.connection.host),
                settings.connection.port,
            )
            .to_ascii_lowercase(),
            resize_from.map(|connection| &connection.approval),
        );
        let trust = (Arc::clone(&self.pins), Arc::clone(&approval));
        let (cancel_tx, cancel_rx) = oneshot::channel();
        std::thread::Builder::new()
            .name("regulus-rdp".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    close(
                        &tx,
                        &wake,
                        Err(RdpError::new("Não foi possível inicializar o runtime RDP.")
                            .at("Inicialização do cliente")),
                    );
                    return;
                };
                let session = async {
                    let (framed, result) =
                        establish(settings, password, size, keyboard_layout, trust, &tx, &wake)
                            .await?;
                    notify(&tx, &wake, Event::Connected);
                    run(framed, result, rx, &tx, &frames_tx, &wake, keyboard_layout).await
                };
                runtime.block_on(async {
                    tokio::select! {
                        _ = cancel_rx => {},
                        result = session => close(&tx, &wake, result),
                    }
                });
            })?;
        Ok(Connection {
            events,
            frames,
            commands,
            _cancel: cancel_tx,
            approval,
        })
    }
}

fn notify(tx: &mpsc::UnboundedSender<Event>, wake: &impl Fn(), event: Event) {
    if tx.send(event).is_ok() {
        wake();
    }
}

fn close(tx: &mpsc::UnboundedSender<Event>, wake: &impl Fn(), result: Result<()>) {
    let error = result.err();
    if let Some(details) = error.as_ref().and_then(RdpError::details) {
        let _ = writeln!(std::io::stderr(), "RDP: {details}");
    }
    notify(tx, wake, Event::Closed(error));
}

#[allow(deprecated)]
fn connector_config(settings: &RdpSettings, size: Size, keyboard_layout: u32) -> connector::Config {
    connector::Config {
        credentials: connector::Credentials::UsernamePassword {
            username: String::new(),
            password: String::new(),
        },
        domain: settings.domain.clone(),
        enable_tls: false,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        keyboard_type: gcc::KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout,
        keyboard_functional_keys_count: 12,
        connection_type: gcc::ConnectionType::Lan,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: DesktopSize {
            width: size.width,
            height: size.height,
        },
        monitor_layout: None,
        bitmap: Some(connector::BitmapConfig {
            lossy_compression: false,
            color_depth: 32,
            codecs: ironrdp::pdu::rdp::capability_sets::client_codecs_capabilities(&[
                "remotefx:on",
            ])
            .expect("built-in RemoteFX codec"),
            drawing_orders: false,
        }),
        client_build: 0,
        client_name: "Regulus".into(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".into(),
        platform: if cfg!(windows) {
            MajorPlatformType::WINDOWS
        } else {
            MajorPlatformType::UNIX
        },
        enable_server_pointer: true,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        redirect_multiple_audio_devices: false,
        audio_playback_mode: None,
        compression_type: None,
        pointer_software_rendering: true,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
        rdp_version: gcc::RdpVersion::V5_PLUS,
        performance_flags: Default::default(),
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        hardware_id: None,
        license_cache: None,
        timezone_info: Default::default(),
        dynamic_time_zone: None,
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: ironrdp::pdu::rdp::capability_sets::RailSupportLevel::empty(),
    }
}

struct NoNetwork;

impl ironrdp_tokio::NetworkClient for NoNetwork {
    async fn send(
        &mut self,
        _: &connector::sspi::generator::NetworkRequest,
    ) -> connector::ConnectorResult<Vec<u8>> {
        Err(connector::general_err!(
            "External authentication requests are not supported"
        ))
    }
}

fn rdp_host(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

async fn establish(
    settings: RdpSettings,
    password: Zeroizing<String>,
    size: Size,
    keyboard_layout: u32,
    (pins, approval): (Arc<Mutex<Pins>>, Arc<CertificateApproval>),
    tx: &mpsc::UnboundedSender<Event>,
    wake: &impl Fn(),
) -> Result<(Transport, connector::ConnectionResult)> {
    let host = rdp_host(&settings.connection.host);
    let port = settings.connection.port;
    let endpoint = &approval.endpoint;
    let pin = pins.lock().await.get(endpoint).map_err(|_| {
        RdpError::new("Não foi possível ler os certificados RDP salvos.")
            .at("Confiança do certificado")
    })?;
    let pin = approval.effective_pin(pin)?;
    let tcp = timeout(NETWORK_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| RdpError::new("Tempo limite ao conectar ao servidor RDP.").at("Conexão TCP"))?
        .map_err(|error| {
            RdpError::new("Não foi possível conectar ao servidor RDP.")
                .caused_by("Conexão TCP", &error)
        })?;
    let local = tcp.local_addr().map_err(|error| {
        RdpError::new("Endereço local RDP indisponível.").caused_by("Conexão TCP", &error)
    })?;
    let config = connector_config(&settings, size, keyboard_layout);
    let mut connector = ClientConnector::new(config.clone(), local);
    connector.attach_static_channel(CliprdrClient::new(Box::new(Clipboard::default())));
    connector.attach_static_channel(
        DrdynvcClient::new().with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new()))),
    );
    let mut framed = TokioFramed::new(tcp);
    let begin = timeout(
        NETWORK_TIMEOUT,
        ironrdp_tokio::connect_begin(&mut framed, &mut connector),
    )
    .await;
    let negotiation_error = || RdpError::new("O servidor não negociou RDP com TLS e NLA/CredSSP.");
    let negotiation_phase = || format!("Negociação RDP / {}", connector.state().name());
    let begin = begin
        .map_err(|_| RdpError::new("Tempo limite na negociação RDP.").at(&negotiation_phase()))?
        .map_err(|error| negotiation_error().caused_by(&negotiation_phase(), &error))?;
    if !matches!(connector.state, ClientConnectorState::EnhancedSecurityUpgrade { selected_protocol, .. }
        if matches!(selected_protocol, SecurityProtocol::HYBRID | SecurityProtocol::HYBRID_EX))
    {
        return Err(negotiation_error().at(&negotiation_phase()));
    }
    let (tcp, leftover) = framed.into_inner();
    if !leftover.is_empty() {
        return Err(
            RdpError::new("Dados inesperados antes da negociação TLS.").at("Negociação RDP")
        );
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = Arc::new(Verifier {
        provider: provider.clone(),
        pin,
        changed: false.into(),
    });
    let tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| RdpError::new("Configuração TLS indisponível.").at("Configuração TLS"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    let server_name = ServerName::try_from(host.to_owned())
        .map_err(|_| RdpError::new("Nome de servidor RDP inválido.").at("Configuração TLS"))?;
    let tls = timeout(
        NETWORK_TIMEOUT,
        TlsConnector::from(Arc::new(tls_config)).connect(server_name, tcp),
    )
    .await
    .map_err(|_| RdpError::new("Tempo limite na negociação TLS.").at("Handshake TLS"))?
    .map_err(|error| {
        if verifier.changed() {
            RdpError::new("O certificado RDP mudou. A conexão foi bloqueada.")
        } else {
            RdpError::new("Falha na verificação TLS do servidor RDP.")
        }
        .caused_by("Handshake TLS", &error)
    })?;
    let cert = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .ok_or_else(|| {
            RdpError::new("O servidor não apresentou um certificado TLS.").at("Certificado TLS")
        })?;
    let fingerprint = fingerprint(cert.as_ref());
    let cert = x509_cert::Certificate::from_der(cert.as_ref())
        .map_err(|_| RdpError::new("Certificado RDP inválido.").at("Certificado TLS"))?;
    let key = cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| RdpError::new("Chave pública TLS inválida.").at("Certificado TLS"))?
        .to_vec();
    let choice = if verifier.pin.is_none() {
        let (reply, choice) = oneshot::channel();
        notify(
            tx,
            wake,
            Event::Certificate {
                endpoint: endpoint.clone(),
                fingerprint: fingerprint.clone(),
                reply,
            },
        );
        Some(choice.await.map_err(|_| {
            RdpError::new("Certificado RDP não aceito.").at("Confiança do certificado")
        })?)
    } else {
        None
    };
    pins.lock()
        .await
        .accept(
            endpoint,
            &fingerprint,
            matches!(choice, Some(Trust::Always)),
        )
        .map_err(|_| {
            RdpError::new("Não foi possível confirmar o certificado RDP. Ele pode ter mudado.")
                .at("Confiança do certificado")
        })?;
    if matches!(choice, Some(Trust::Once)) {
        let _ = approval.fingerprint.set(fingerprint);
    }
    connector.config.credentials = connector::Credentials::UsernamePassword {
        username: settings.connection.username.unwrap_or_default(),
        password: password.as_str().to_owned(),
    };
    drop(password);
    let upgraded = ironrdp_tokio::mark_as_upgraded(begin, &mut connector);
    let initial_state = connector.state().name();
    let finalize_phase = || format!("Finalização RDP / estado inicial: {initial_state}");
    let mut framed = TokioFramed::new(tls);
    let mut result = timeout(
        NETWORK_TIMEOUT,
        ironrdp_tokio::connect_finalize(
            upgraded,
            connector,
            &mut framed,
            &mut NoNetwork,
            host.into(),
            key,
            None,
        ),
    )
    .await
    .map_err(|_| RdpError::new("Tempo limite durante a autenticação RDP.").at(&finalize_phase()))?
    .and_then(connector::ConnectionOutcome::into_connected)
    .map_err(|error| {
        RdpError::new("Falha na autenticação NLA ou na inicialização da sessão RDP.")
            .caused_by(&finalize_phase(), &error)
    })?;
    result.activation_factory =
        ConnectionActivationFactory::new(config, result.io_channel_id, result.user_channel_id);
    Ok((framed, result))
}

const SESSION_ERROR: RdpError = RdpError::new("Falha no protocolo da sessão RDP.");

async fn run(
    mut framed: Transport,
    result: connector::ConnectionResult,
    mut commands: mpsc::Receiver<Command>,
    events: &mpsc::UnboundedSender<Event>,
    frames: &watch::Sender<Option<Arc<Frame>>>,
    wake: &impl Fn(),
    keyboard_layout: u32,
) -> Result<()> {
    let paste_key = ClipboardShortcut::Paste.scancode(keyboard_layout);
    let mut image = new_image(result.desktop_size)?;
    let mut stage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();
    let mut input = Database::new();
    let mut lock_sync = KeyboardLockSync::default();
    let mut clipboard = LocalClipboard::default();
    let mut resize = None;
    let display_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut next_frame = tokio::time::Instant::now();
    let mut dirty = true;
    loop {
        let mut outputs = tokio::select! {
            // Keep input in the command FIFO until the earlier paste is sent or expires.
            command = commands.recv(), if clipboard.pending_paste.is_none() => match command {
                None => return Ok(()),
                Some(Command::Resize(size)) => { resize = Some(size); Vec::new() }
                Some(command @ (Command::Clipboard(_) | Command::Paste(..))) => {
                    let (text, paste) = match command {
                        Command::Clipboard(text) => (text, None),
                        Command::Paste(text, modifiers) => (text, Some(PendingPaste {
                            deadline: Instant::now() + CLIPBOARD_ACK_TIMEOUT,
                            modifiers,
                        })),
                        _ => unreachable!(),
                    };
                    if clipboard.already_accepted(&text) {
                        if let Some(paste) = paste {
                            paste_keys(&mut stage, &mut image, &mut input, paste.modifiers, paste_key)?
                        } else {
                            Vec::new()
                        }
                    } else {
                        if !clipboard.await_existing_offer(&text, paste)
                            && let Some(reason) = set_clipboard(&mut framed, &mut stage, &mut clipboard, text, paste).await?
                        {
                            notify(events, wake, Event::ClipboardUnavailable(reason));
                        }
                        Vec::new()
                    }
                }
                Some(Command::PasteRemote(modifiers)) => paste_keys(&mut stage, &mut image, &mut input, modifiers, paste_key)?,
                Some(Command::Input(operations)) => stage.process_fastpath_input(&mut image, &input.apply(operations)).map_err(|error| SESSION_ERROR.caused_by("Entrada Fast-Path", &error))?,
                Some(Command::SynchronizeKeyboard(locks)) => {
                    let keys = lock_sync.events(&input, locks);
                    stage.process_fastpath_input(&mut image, &keys).map_err(|error| SESSION_ERROR.caused_by("Sincronização do teclado", &error))?
                }
                Some(Command::ReleaseInput) => {
                    lock_sync.reset();
                    stage.process_fastpath_input(&mut image, &input.release_all()).map_err(|error| SESSION_ERROR.caused_by("Liberação de teclas", &error))?
                }
            },
            packet = framed.read_pdu() => {
                let (action, data) = packet.map_err(|error| RdpError::new("O servidor RDP fechou a conexão.").caused_by("Leitura de PDU", &error))?;
                stage.process(&mut image, action, &data, framed.last_read_at()).map_err(|error| SESSION_ERROR.caused_by("Processamento de PDU na sessão ativa", &error))?
            }
            () = tokio::time::sleep_until(clipboard.pending_paste.map_or_else(Instant::now, |paste| paste.deadline)), if clipboard.pending_paste.is_some() => {
                clipboard.pending_paste = None;
                notify(events, wake, Event::ClipboardUnavailable(clipboard::ACK_TIMEOUT));
                Vec::new()
            }
            () = tokio::time::sleep_until(display_deadline), if resize.is_some() && stage.display_control_capabilities().is_none() => Vec::new(),
            () = tokio::time::sleep_until(next_frame), if dirty => {
                frames.send_replace(Some(Arc::new(Frame { width: image.width(), height: image.height(), rgba: image.data().to_vec() })));
                next_frame = tokio::time::Instant::now() + Duration::from_millis(33);
                dirty = false;
                wake();
                Vec::new()
            }
        };
        for output in outputs.drain(..) {
            match output {
                ActiveStageOutput::ResponseFrame(bytes) => write(&mut framed, &bytes).await?,
                ActiveStageOutput::GraphicsUpdate(_) => dirty = true,
                ActiveStageOutput::Terminate(_) => return Ok(()),
                ActiveStageOutput::DeactivateAll => {
                    image = timeout(
                        NETWORK_TIMEOUT,
                        reactivate(&mut framed, &mut stage, &result.activation_factory),
                    )
                    .await
                    .map_err(|_| SESSION_ERROR.at("Reativação: tempo limite"))??;
                    dirty = true;
                }
                _ => {}
            }
        }
        dirty |= stage.take_graphics_output_reset().is_some();
        if let Some(size) = resize {
            if size.width == image.width() && size.height == image.height() {
                resize = None;
            } else if let Some(Ok(bytes)) =
                stage.encode_resize(u32::from(size.width), u32::from(size.height), None, None)
            {
                write(&mut framed, &bytes).await?;
                resize = None;
            } else if tokio::time::Instant::now() >= display_deadline {
                notify(events, wake, Event::ResizeUnsupported);
                resize = None;
            }
        }
        if let Some(modifiers) =
            drain_clipboard(&mut framed, &mut stage, &mut clipboard, events, wake).await?
        {
            for output in paste_keys(&mut stage, &mut image, &mut input, modifiers, paste_key)? {
                if let ActiveStageOutput::ResponseFrame(bytes) = output {
                    write(&mut framed, &bytes).await?;
                }
            }
        }
    }
}

#[derive(Default)]
struct KeyboardLockSync(Option<KeyboardLocks>);

impl KeyboardLockSync {
    fn reset(&mut self) {
        self.0 = None;
    }

    fn events(&mut self, input: &Database, locks: KeyboardLocks) -> Vec<FastPathInputEvent> {
        synchronize_keyboard(input, self.0.replace(locks), locks)
    }
}

fn synchronize_keyboard(
    input: &Database,
    previous: Option<KeyboardLocks>,
    locks: KeyboardLocks,
) -> Vec<FastPathInputEvent> {
    let toggles = previous.into_iter().flat_map(|previous| {
        [
            (previous.caps != locks.caps, 0x3a),
            (previous.num != locks.num, 0x45),
            (previous.scroll != locks.scroll, 0x46),
        ]
        .into_iter()
        .filter(|&(changed, _)| changed)
        .flat_map(|(_, code)| {
            [KeyboardFlags::empty(), KeyboardFlags::RELEASE]
                .map(|flags| FastPathInputEvent::KeyboardEvent(flags, code))
        })
    });
    // Like FreeRDP's X11 Caps Lock path, send the key before the authoritative sync.
    let sync = ironrdp::input::synchronize_event(locks.scroll, locks.num, locks.caps, locks.kana);
    toggles
        .chain(std::iter::once(sync))
        .chain(
            [0x1d, 0xe01d, 0x2a, 0x36, 0x38, 0xe038]
                .map(Scancode::from_u16)
                .into_iter()
                .filter(|&key| input.is_key_pressed(key))
                .map(|key| {
                    let (extended, code) = key.as_u8();
                    let mut flags = KeyboardFlags::empty();
                    flags.set(KeyboardFlags::EXTENDED, extended);
                    FastPathInputEvent::KeyboardEvent(flags, code)
                }),
        )
        .collect()
}

fn paste_keys(
    stage: &mut ActiveStage,
    image: &mut DecodedImage,
    input: &mut Database,
    modifiers: PasteModifiers,
    key: Scancode,
) -> Result<Vec<ActiveStageOutput>> {
    stage
        .process_fastpath_input(image, paste_key_events(input, modifiers, key).as_ref())
        .map_err(|error| SESSION_ERROR.caused_by("Colar: entrada Fast-Path", &error))
}

fn paste_key_events(
    input: &mut Database,
    modifiers: PasteModifiers,
    key: Scancode,
) -> impl AsRef<[FastPathInputEvent]> + use<> {
    let left_shift_held = input.is_key_pressed(Scancode::from_u16(0x2a));
    let right_shift_held = input.is_key_pressed(Scancode::from_u16(0x36));
    let changes = [
        (0x1d, true),
        (
            0x2a,
            modifiers.shift && (left_shift_held || !right_shift_held),
        ),
        (0x36, modifiers.shift && right_shift_held),
        (0x38, modifiers.alt && !modifiers.right_alt),
        (0xe038, modifiers.right_alt),
    ]
    .map(|(code, wanted)| {
        let key = Scancode::from_u16(code);
        (key, wanted, input.is_key_pressed(key))
    });
    let transition = |(key, before, after)| {
        (before != after).then_some(if after {
            Operation::KeyPressed(key)
        } else {
            Operation::KeyReleased(key)
        })
    };
    input.apply(
        changes
            .into_iter()
            .filter_map(|(key, wanted, held)| transition((key, held, wanted)))
            .chain([Operation::KeyPressed(key), Operation::KeyReleased(key)])
            .chain(changes.into_iter().rev().filter_map(transition)),
    )
}

fn new_image(size: DesktopSize) -> Result<DecodedImage> {
    if size.width == 0 || size.height == 0 || size.width > 8192 || size.height > 4320 {
        return Err(RdpError::new("Resolução RDP inválida.").at("Inicialização da imagem"));
    }
    Ok(DecodedImage::new(
        PixelFormat::RgbA32,
        size.width,
        size.height,
    ))
}

async fn write(framed: &mut Transport, frame: &[u8]) -> Result<()> {
    timeout(NETWORK_TIMEOUT, framed.write_all(frame))
        .await
        .map_err(|_| SESSION_ERROR.at("Envio de PDU: tempo limite"))?
        .map_err(|error| SESSION_ERROR.caused_by("Envio de PDU", &error))
}

async fn reactivate(
    framed: &mut Transport,
    stage: &mut ActiveStage,
    factory: &ConnectionActivationFactory,
) -> Result<DecodedImage> {
    let mut activation = factory.create();
    let mut buf = WriteBuf::new();
    while !activation.state().is_terminal() {
        let state = activation.state().name();
        ironrdp_tokio::single_sequence_step(framed, &mut activation, &mut buf)
            .await
            .map_err(|error| SESSION_ERROR.caused_by(&format!("Reativação / {state}"), &error))?;
    }
    let ConnectionActivationState::Finalized {
        desktop_size,
        share_id,
        static_channel_chunk_size,
        enable_server_pointer,
        pointer_software_rendering,
        ..
    } = activation.connection_activation_state()
    else {
        return Err(SESSION_ERROR.at("Reativação: estado final inesperado"));
    };
    if !stage.reactivate(
        factory.io_channel_id(),
        factory.user_channel_id(),
        share_id,
        enable_server_pointer,
        pointer_software_rendering,
        static_channel_chunk_size,
    ) {
        return Err(SESSION_ERROR.at("Reativação da sessão ativa"));
    }
    new_image(desktop_size)
}

async fn set_clipboard(
    framed: &mut Transport,
    stage: &mut ActiveStage,
    clipboard: &mut LocalClipboard,
    text: String,
    paste: Option<PendingPaste>,
) -> Result<Option<&'static str>> {
    let channel = stage
        .get_svc_processor_mut::<CliprdrClient>()
        .filter(|channel| channel.is_ready());
    if let Some(reason) = clipboard::unavailable_reason(channel.is_some(), &text) {
        return Ok(Some(reason));
    }
    let messages = channel
        .ok_or_else(|| SESSION_ERROR.at("Área de transferência: canal indisponível"))?
        .initiate_copy(&clipboard::FORMATS)
        .map_err(|error| {
            SESSION_ERROR.caused_by("Área de transferência: anunciar formatos", &error)
        })?;
    write(
        framed,
        &stage
            .process_svc_processor_messages(messages)
            .map_err(|error| {
                SESSION_ERROR.caused_by("Área de transferência: canal virtual", &error)
            })?,
    )
    .await?;
    clipboard.advertised(Some(text), paste);
    Ok(None)
}

async fn drain_clipboard(
    framed: &mut Transport,
    stage: &mut ActiveStage,
    local: &mut LocalClipboard,
    events: &mpsc::UnboundedSender<Event>,
    wake: &impl Fn(),
) -> Result<Option<PasteModifiers>> {
    use ironrdp::cliprdr::pdu::{FileContentsResponse, FormatDataResponse};
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else {
        return Ok(None);
    };
    let Some(backend) = channel.downcast_backend_mut::<Clipboard>() else {
        return Ok(None);
    };
    let mut paste = None;
    for action in std::mem::take(&mut backend.actions) {
        let channel = stage
            .get_svc_processor_mut::<CliprdrClient>()
            .ok_or_else(|| SESSION_ERROR.at("Área de transferência: canal indisponível"))?;
        let messages = match action {
            ClipboardAction::Advertise => {
                local.advertised(None, None);
                channel.initiate_copy(&[])
            }
            ClipboardAction::Acknowledged(accepted) => {
                if let Some(acknowledged) = local.acknowledge(accepted) {
                    paste = acknowledged.ok();
                    if acknowledged.is_err() {
                        notify(
                            events,
                            wake,
                            Event::ClipboardUnavailable(clipboard::REJECTED),
                        );
                    }
                }
                continue;
            }
            ClipboardAction::RemoteOffer {
                has_formats,
                has_text,
            } => {
                if has_formats {
                    paste = None;
                }
                notify(events, wake, Event::ClipboardOffered { has_formats });
                if !local.remote_offer(has_formats, has_text && channel.is_ready()) {
                    continue;
                }
                channel.initiate_paste(clipboard::TEXT)
            }
            ClipboardAction::Provide(format) => channel.submit_format_data(
                local
                    .text
                    .as_deref()
                    .filter(|_| format == clipboard::TEXT)
                    .map_or_else(
                        FormatDataResponse::new_error,
                        FormatDataResponse::new_unicode_string,
                    ),
            ),
            ClipboardAction::DenyFile(stream_id) => {
                channel.submit_file_contents(FileContentsResponse::new_error(stream_id))
            }
            ClipboardAction::Receive(text) => {
                let (text, request_latest) = local.remote_response(text);
                if let Some(text) = text {
                    notify(events, wake, Event::Clipboard(text));
                }
                if !request_latest {
                    continue;
                }
                channel.initiate_paste(clipboard::TEXT)
            }
        }
        .map_err(|error| {
            SESSION_ERROR.caused_by("Área de transferência: processar ação", &error)
        })?;
        write(
            framed,
            &stage
                .process_svc_processor_messages(messages)
                .map_err(|error| {
                    SESSION_ERROR.caused_by("Área de transferência: canal virtual", &error)
                })?,
        )
        .await?;
    }
    Ok(paste)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_rustls::rustls::{
        client::danger::ServerCertVerifier,
        pki_types::{CertificateDer, UnixTime},
    };

    #[test]
    fn closed_event_preserves_redacted_diagnostic_and_user_message() {
        let inner = connector::ConnectorError::new(
            "sensitive context",
            connector::ConnectorErrorKind::Reason("sensitive reason".into()),
        )
        .with_source(std::io::Error::other("sensitive I/O cause"));
        let outer = ironrdp::session::SessionError::new(
            "sensitive session context",
            ironrdp::session::SessionErrorKind::Custom,
        )
        .with_source(inner);
        let (tx, mut events) = mpsc::unbounded_channel();
        close(
            &tx,
            &|| {},
            Err(SESSION_ERROR.caused_by("Processamento de PDU", &outer)),
        );
        let Event::Closed(Some(error)) = events.try_recv().unwrap() else {
            panic!("expected closed event with an error");
        };
        assert_eq!(error.to_string(), "Falha no protocolo da sessão RDP.");
        let details = error.details().unwrap();
        assert!(details.starts_with("Processamento de PDU: IronRDP session: Custom"));
        assert!(details.contains(" → IronRDP connector: Reason"));
        assert!(details.ends_with(" → I/O: Other"));
        assert!(!details.contains("sensitive"));
    }

    #[test]
    fn resize_reuses_only_the_same_endpoints_temporary_certificate() {
        let dir = tempfile::tempdir().unwrap();
        let pins = Pins::new(dir.path());
        let endpoint = "server:3389";
        let original = fingerprint(b"original");
        let first = CertificateApproval::for_endpoint(endpoint.into(), None);
        pins.accept(endpoint, &original, false).unwrap();
        first.fingerprint.set(original.clone()).unwrap();

        let resized = CertificateApproval::for_endpoint(endpoint.into(), Some(&first));
        let verifier = Verifier {
            provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            pin: resized.effective_pin(pins.get(endpoint).unwrap()).unwrap(),
            changed: false.into(),
        };
        let name = ServerName::try_from("server").unwrap();
        let verify = |cert: &[u8]| {
            verifier.verify_server_cert(
                &CertificateDer::from(cert),
                &[],
                &name,
                &[],
                UnixTime::now(),
            )
        };
        assert!(verify(b"original").is_ok());
        assert!(verify(b"changed").is_err());
        assert!(verifier.changed());
        assert_eq!(pins.get(endpoint).unwrap(), None);
        assert!(!dir.path().join("rdp-certs.toml").exists());

        let other = CertificateApproval::for_endpoint("server:3390".into(), Some(&first));
        assert_eq!(other.effective_pin(None).unwrap(), None);
        let independent = CertificateApproval::for_endpoint(endpoint.into(), None);
        assert_eq!(independent.effective_pin(None).unwrap(), None);
        assert_eq!(
            resized.effective_pin(Some(original.clone())).unwrap(),
            Some(original)
        );

        let saved = fingerprint(b"changed");
        pins.accept(endpoint, &saved, true).unwrap();
        assert!(resized.effective_pin(pins.get(endpoint).unwrap()).is_err());
        assert_eq!(pins.get(endpoint).unwrap(), Some(saved));
    }

    #[test]
    fn paste_special_sends_ctrl_alt_v() {
        use FastPathInputEvent::KeyboardEvent;

        let mut input = Database::new();
        let modifiers = PasteModifiers {
            alt: true,
            ..PasteModifiers::default()
        };
        let events = paste_key_events(
            &mut input,
            modifiers,
            ClipboardShortcut::Paste.scancode(0x0409),
        );
        assert_eq!(
            events.as_ref(),
            [
                KeyboardEvent(KeyboardFlags::empty(), 0x1d),
                KeyboardEvent(KeyboardFlags::empty(), 0x38),
                KeyboardEvent(KeyboardFlags::empty(), 0x2f),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x2f),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x38),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x1d),
            ]
        );
    }

    #[test]
    fn paste_keeps_requested_shift_and_restores_other_modifiers() {
        use FastPathInputEvent::KeyboardEvent;

        let mut input = Database::new();
        let [ctrl, shift, alt] = [0x1d, 0x2a, 0x38].map(Scancode::from_u16);
        input.apply([ctrl, alt].map(Operation::KeyPressed));
        let modifiers = PasteModifiers {
            shift: true,
            ..PasteModifiers::default()
        };
        let events = paste_key_events(
            &mut input,
            modifiers,
            ClipboardShortcut::Paste.scancode(0x0409),
        );
        assert_eq!(
            events.as_ref(),
            [
                KeyboardEvent(KeyboardFlags::empty(), 0x2a),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x38),
                KeyboardEvent(KeyboardFlags::empty(), 0x2f),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x2f),
                KeyboardEvent(KeyboardFlags::empty(), 0x38),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x2a),
            ]
        );
        assert!(input.is_key_pressed(ctrl));
        assert!(input.is_key_pressed(alt));
        assert!(!input.is_key_pressed(shift));
    }

    #[test]
    fn dvorak_paste_sends_ctrl_with_the_physical_period_key() {
        use FastPathInputEvent::KeyboardEvent;

        let mut input = Database::new();
        let events = paste_key_events(
            &mut input,
            PasteModifiers::default(),
            ClipboardShortcut::Paste.scancode(0x0001_0409),
        );
        assert_eq!(
            events.as_ref(),
            [
                KeyboardEvent(KeyboardFlags::empty(), 0x1d),
                KeyboardEvent(KeyboardFlags::empty(), 0x34),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x34),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x1d),
            ]
        );
    }

    #[test]
    fn paste_releases_and_restores_right_shift_only_for_a_plain_paste() {
        use FastPathInputEvent::KeyboardEvent;

        let mut input = Database::new();
        let [ctrl, left_shift, right_shift, key] = [0x1d, 0x2a, 0x36, 0x2f].map(Scancode::from_u16);
        input.apply([Operation::KeyPressed(right_shift)]);
        for shift in [false, true] {
            let events = paste_key_events(
                &mut input,
                PasteModifiers {
                    shift,
                    ..PasteModifiers::default()
                },
                key,
            );
            let mut expected = vec![KeyboardEvent(KeyboardFlags::empty(), 0x1d)];
            if !shift {
                expected.push(KeyboardEvent(KeyboardFlags::RELEASE, 0x36));
            }
            expected.extend([
                KeyboardEvent(KeyboardFlags::empty(), 0x2f),
                KeyboardEvent(KeyboardFlags::RELEASE, 0x2f),
            ]);
            if !shift {
                expected.push(KeyboardEvent(KeyboardFlags::empty(), 0x36));
            }
            expected.push(KeyboardEvent(KeyboardFlags::RELEASE, 0x1d));
            assert_eq!(events.as_ref(), expected);
            assert!(input.is_key_pressed(right_shift));
            assert!(!input.is_key_pressed(left_shift));
            assert!(!input.is_key_pressed(ctrl));
        }
    }

    #[test]
    fn keyboard_sync_replays_held_modifiers_as_key_downs() {
        use ironrdp::pdu::input::fast_path::SynchronizeFlags;

        let mut input = Database::new();
        let locks = KeyboardLocks {
            scroll: false,
            num: false,
            caps: true,
            kana: false,
        };
        let [ctrl, shift, right_alt, letter] = [0x1d, 0x2a, 0xe038, 0x1e].map(Scancode::from_u16);
        input.apply([ctrl, shift, right_alt, letter].map(Operation::KeyPressed));
        assert_eq!(
            synchronize_keyboard(&input, None, locks),
            [
                FastPathInputEvent::SyncEvent(SynchronizeFlags::CAPS_LOCK),
                FastPathInputEvent::KeyboardEvent(KeyboardFlags::empty(), 0x1d),
                FastPathInputEvent::KeyboardEvent(KeyboardFlags::empty(), 0x2a),
                FastPathInputEvent::KeyboardEvent(KeyboardFlags::EXTENDED, 0x38),
            ]
        );
        let released = input.apply([Operation::KeyReleased(right_alt)]);
        assert_eq!(
            released.as_slice(),
            [FastPathInputEvent::KeyboardEvent(
                KeyboardFlags::EXTENDED | KeyboardFlags::RELEASE,
                0x38,
            )]
        );
    }

    #[test]
    fn changed_locks_send_scancodes_before_sync() {
        use FastPathInputEvent::{KeyboardEvent, SyncEvent};
        use ironrdp::pdu::input::fast_path::SynchronizeFlags;

        let input = Database::new();
        let off = KeyboardLocks {
            scroll: false,
            num: false,
            caps: false,
            kana: false,
        };
        let on = KeyboardLocks {
            scroll: true,
            num: true,
            caps: true,
            kana: false,
        };
        let on_flags = SynchronizeFlags::CAPS_LOCK
            | SynchronizeFlags::NUM_LOCK
            | SynchronizeFlags::SCROLL_LOCK;
        for (previous, current, flags) in
            [(off, on, on_flags), (on, off, SynchronizeFlags::empty())]
        {
            assert_eq!(
                synchronize_keyboard(&input, Some(previous), current),
                [
                    KeyboardEvent(KeyboardFlags::empty(), 0x3a),
                    KeyboardEvent(KeyboardFlags::RELEASE, 0x3a),
                    KeyboardEvent(KeyboardFlags::empty(), 0x45),
                    KeyboardEvent(KeyboardFlags::RELEASE, 0x45),
                    KeyboardEvent(KeyboardFlags::empty(), 0x46),
                    KeyboardEvent(KeyboardFlags::RELEASE, 0x46),
                    SyncEvent(flags),
                ]
            );
        }
        for previous in [None, Some(on)] {
            assert_eq!(
                synchronize_keyboard(&input, previous, on),
                [SyncEvent(on_flags)]
            );
        }
    }

    #[test]
    fn refocus_synchronizes_without_replaying_an_unfocused_lock_change() {
        use ironrdp::pdu::input::fast_path::SynchronizeFlags;

        let input = Database::new();
        let mut sync = KeyboardLockSync::default();
        let off = KeyboardLocks {
            scroll: false,
            num: false,
            caps: false,
            kana: false,
        };
        let caps = KeyboardLocks { caps: true, ..off };
        assert_eq!(
            sync.events(&input, off),
            [FastPathInputEvent::SyncEvent(SynchronizeFlags::empty())]
        );
        sync.reset();
        assert_eq!(
            sync.events(&input, caps),
            [FastPathInputEvent::SyncEvent(SynchronizeFlags::CAPS_LOCK)]
        );
        assert_eq!(
            sync.events(&input, off),
            [
                FastPathInputEvent::KeyboardEvent(KeyboardFlags::empty(), 0x3a),
                FastPathInputEvent::KeyboardEvent(KeyboardFlags::RELEASE, 0x3a),
                FastPathInputEvent::SyncEvent(SynchronizeFlags::empty()),
            ]
        );
    }

    #[test]
    fn pointer_motion_keeps_queue_space_for_input_during_paste_wait() {
        let (tx, mut rx) = mpsc::channel(4);
        let motion = || Operation::MouseMove(MousePosition { x: 10, y: 20 });
        for _ in 0..128 {
            assert!(send_command(&tx, Command::Input(vec![motion()])));
        }
        let key = Scancode::from_u16(0x1d);
        assert!(send_command(
            &tx,
            Command::Input(vec![motion(), Operation::KeyReleased(key)])
        ));
        assert!(send_command(&tx, Command::ReleaseInput));
        for _ in 0..2 {
            assert!(
                matches!(rx.try_recv(), Ok(Command::Input(ops)) if matches!(ops.as_slice(), [Operation::MouseMove(_)]))
            );
        }
        assert!(
            matches!(rx.try_recv(), Ok(Command::Input(ops)) if matches!(ops.as_slice(), [Operation::MouseMove(_), Operation::KeyReleased(released)] if *released == key))
        );
        assert!(matches!(rx.try_recv(), Ok(Command::ReleaseInput)));
        drop(rx);
        assert!(!send_command(&tx, Command::Input(vec![motion()])));
    }
}

#[cfg(test)]
mod smoke {
    use super::*;
    use regulus_core::ConnectionSettings;

    #[test]
    #[ignore = "requires a loopback FreeRDP shadow server with NLA"]
    fn loopback_tls_nla() {
        let dir = tempfile::tempdir().unwrap();
        let client = RdpClient::new(dir.path());
        let password_file = std::env::var_os("REGULUS_RDP_SMOKE_PASSWORD_FILE").unwrap();
        let password = Zeroizing::new(std::fs::read_to_string(password_file).unwrap());
        let settings = RdpSettings {
            connection: ConnectionSettings {
                host: "127.0.0.1".into(),
                port: std::env::var("REGULUS_RDP_SMOKE_PORT")
                    .map_or(33991, |port| port.parse().unwrap()),
                username: Some(
                    std::env::var("REGULUS_RDP_SMOKE_USER")
                        .unwrap_or_else(|_| "regulus-smoke".into()),
                ),
            },
            domain: None,
        };
        let mut connection = client
            .connect(
                settings,
                Zeroizing::new(password.trim_end().to_owned()),
                Size::new(1024, 768),
                0x0409,
                None,
                || {},
            )
            .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                timeout(Duration::from_secs(25), async {
                    let Some(Event::Certificate {
                        endpoint,
                        fingerprint,
                        reply,
                    }) = connection.events.recv().await
                    else {
                        panic!("Expected a certificate prompt before authentication");
                    };
                    assert_eq!(fingerprint.len(), 64);
                    reply.send(Trust::Always).ok().unwrap();
                    match connection.events.recv().await {
                        Some(Event::Connected) => {}
                        Some(Event::Closed(Some(error))) => panic!("{error}"),
                        _ => panic!("Expected an active session"),
                    }
                    assert_eq!(
                        Pins::new(dir.path()).get(&endpoint).unwrap(),
                        Some(fingerprint)
                    );
                    loop {
                        connection.frames.changed().await.unwrap();
                        if let Some(frame) = connection.frames.borrow_and_update().as_ref()
                            && frame
                                .rgba
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .any(|pixel| pixel[..3] != [0, 0, 0])
                        {
                            assert_eq!(
                                frame.rgba.len(),
                                usize::from(frame.width) * usize::from(frame.height) * 4
                            );
                            break;
                        }
                    }
                })
                .await
                .expect("Timed out waiting for the remote desktop");
            });
    }
}
