use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use regulus_rdp::{Operation, PasteModifiers, Scancode};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_HOOK_HANDLE, GetLastError, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::InvalidateRect,
    System::{
        LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleHandleExW,
        },
        StationsAndDesktops::{GetThreadDesktop, SetThreadDesktop},
        Threading::GetCurrentThreadId,
    },
    UI::{
        Input::{
            KeyboardAndMouse::{
                GetAsyncKeyState, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_F4,
                VK_F11, VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT,
                VK_NUMLOCK, VK_PACKET, VK_PAUSE, VK_PRIOR, VK_RCONTROL, VK_RIGHT, VK_RMENU,
                VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_TAB,
            },
            RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GA_ROOT, GetAncestor, GetForegroundWindow, GetMessageW,
            GetWindowThreadProcessId, HC_ACTION, HHOOK, IsIconic, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
            LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW,
            SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP,
            WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};
use winit::platform::windows::EventLoopBuilderExtWindows;

const QUEUE_LIMIT: usize = 128;
const WAKE_INPUT: u32 = WM_APP + 1;
const REARM_HOOK: u32 = WM_APP + 2;
const LEFT_CTRL: u16 = 0x1d;
const RIGHT_CTRL: u16 = 0xe01d;
const LEFT_ALT: u16 = 0x38;
const RIGHT_ALT: u16 = 0xe038;
const LEFT_SHIFT: u16 = 0x2a;
const RIGHT_SHIFT: u16 = 0x36;
const LEFT_WIN: u16 = 0xe05b;
const RIGHT_WIN: u16 = 0xe05c;
const MODIFIER_KEYS: [(VIRTUAL_KEY, u16); 6] = [
    (VK_LCONTROL, LEFT_CTRL),
    (VK_RCONTROL, RIGHT_CTRL),
    (VK_LSHIFT, LEFT_SHIFT),
    (VK_RSHIFT, RIGHT_SHIFT),
    (VK_LMENU, LEFT_ALT),
    (VK_RMENU, RIGHT_ALT),
];

thread_local! {
    static ACTIVE: RefCell<Option<HookCapture>> = const { RefCell::new(None) };
    static WINDOW_CAPTURE: RefCell<Option<WindowCapture>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub struct Keyboard {
    capture: Option<SessionCapture>,
    keys: Keys,
    unavailable: &'static str,
    diagnostics: Arc<Diagnostics>,
}

#[derive(Default)]
struct Diagnostics {
    calls: AtomicU32,
    foreground: AtomicU32,
    intercepted: AtomicU32,
    window: AtomicU32,
    installs: AtomicU32,
    uninstalls: AtomicU32,
    invalid_handles: AtomicU32,
    error: Mutex<Option<String>>,
}

#[derive(Default)]
struct Worker {
    id: AtomicU32,
    stopped: AtomicBool,
    installed: AtomicBool,
    rearm_requested: AtomicBool,
    focus_mode: AtomicBool,
}

struct SessionCapture {
    window: HWND,
    worker: Arc<Worker>,
    pending: Receiver<Packet>,
    overflow: Arc<AtomicBool>,
}

struct Capture {
    window: HWND,
    root: HWND,
    pending: SyncSender<Packet>,
    overflow: Arc<AtomicBool>,
    workspace_keys: RefCell<WorkspaceKeys>,
}

struct HookCapture {
    keys: Capture,
    worker: Arc<Worker>,
    diagnostics: Arc<Diagnostics>,
    shortcuts: Cell<ShortcutState>,
}

struct WindowCapture {
    keys: Capture,
    worker: Arc<Worker>,
    diagnostics: Arc<Diagnostics>,
}

#[derive(Clone, Copy)]
struct Packet {
    vk: VIRTUAL_KEY,
    scan: u16,
    pressed: bool,
    time: u32,
}

#[derive(Clone, Copy, Default)]
struct ShortcutState {
    left_ctrl_press: Option<u32>,
    right_alt_is_altgr: Option<bool>,
}

#[derive(Default)]
struct WorkspaceKeys {
    local_by_scan: BTreeMap<u16, bool>,
}

#[derive(Default)]
struct Keys {
    held: std::collections::BTreeSet<u16>,
    surrogate: Option<u16>,
}

pub enum Input {
    Key(Operation),
    Text(char),
    Paste(PasteModifiers),
    Reset,
}

impl Keyboard {
    pub fn enable(&mut self, window: HWND, focus_mode: bool) -> bool {
        let root = unsafe { GetAncestor(window, GA_ROOT) };
        if !is_foreground(root) {
            self.disable();
            self.unavailable = if window.is_null() {
                "Janela do Regulus indisponível."
            } else {
                "Janela do Regulus fora do primeiro plano."
            };
            return false;
        }
        if self
            .capture
            .as_ref()
            .is_none_or(|capture| capture.window != window)
        {
            self.disable();
            self.capture = Some(SessionCapture::start(window, root, &self.diagnostics));
        }
        let worker = &self.capture.as_ref().unwrap().worker;
        worker.focus_mode.store(focus_mode, Ordering::Relaxed);
        worker.installed.load(Ordering::Relaxed)
    }

    pub fn disable(&mut self) {
        self.unavailable = "Canvas RDP sem foco ou IME local ativo.";
        if let Some(capture) = self.capture.take() {
            WINDOW_CAPTURE.with(|state| *state.borrow_mut() = None);
            capture.worker.stop();
            self.keys = Keys::default();
        }
    }

    pub fn diagnostic(&self) -> String {
        let hook = match &self.capture {
            None => self.unavailable,
            Some(capture) if capture.worker.installed.load(Ordering::Relaxed) => "Hook instalado.",
            Some(capture) if capture.worker.stopped.load(Ordering::Relaxed) => "Hook encerrado.",
            Some(_) => "Iniciando hook…",
        };
        let stats = &self.diagnostics;
        let count = |value: &AtomicU32| value.load(Ordering::Relaxed);
        let lifecycle = format!(
            "{hook}\nInstalações: {} | Remoções: {} | Hooks já ausentes: {}\nChamadas: {} | Em primeiro plano: {} | Interceptadas: {} | Via janela: {}",
            count(&stats.installs),
            count(&stats.uninstalls),
            count(&stats.invalid_handles),
            count(&stats.calls),
            count(&stats.foreground),
            count(&stats.intercepted),
            count(&stats.window),
        );
        match stats.error.lock().unwrap().as_deref() {
            Some(error) => format!("{lifecycle}\nÚltimo erro: {error}"),
            None => lifecycle,
        }
    }

    pub fn take_input(&mut self) -> Vec<Input> {
        let Some(capture) = &self.capture else {
            return Vec::new();
        };
        let packets: Vec<_> = capture.pending.try_iter().take(QUEUE_LIMIT).collect();
        let mut input = self.keys.input(&packets);
        if capture.overflow.swap(false, Ordering::Relaxed) {
            self.keys = Keys::default();
            input.push(Input::Reset);
        }
        input
    }

    pub fn restore_modifiers(&mut self, ctrl: bool) -> Vec<Operation> {
        self.keys.restore_modifiers(ctrl, key_down)
    }
}

impl SessionCapture {
    fn start(window: HWND, root: HWND, diagnostics: &Arc<Diagnostics>) -> Self {
        // Raw keyboard registration suppresses the hook. No restore is needed:
        // egui uses window keyboard events, and raw mouse registration is untouched.
        let keyboard = RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: ptr::null_mut(),
        };
        if unsafe { RegisterRawInputDevices(&keyboard, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0
        {
            let code = unsafe { GetLastError() };
            *diagnostics.error.lock().unwrap() =
                Some(format!("Remoção do teclado Raw Input (Win32 {code})."));
        }
        let (send, pending) = mpsc::sync_channel(QUEUE_LIMIT);
        let overflow = Arc::new(AtomicBool::new(false));
        let worker = Arc::new(Worker::default());
        WINDOW_CAPTURE.with(|state| {
            *state.borrow_mut() = Some(WindowCapture {
                keys: Capture {
                    window,
                    root,
                    pending: send.clone(),
                    overflow: overflow.clone(),
                    workspace_keys: RefCell::default(),
                },
                worker: worker.clone(),
                diagnostics: diagnostics.clone(),
            });
        });
        worker.start(window, root, send, overflow.clone(), diagnostics.clone());
        Self {
            window,
            worker,
            pending,
            overflow,
        }
    }
}

impl Worker {
    fn start(
        self: &Arc<Self>,
        window: HWND,
        root: HWND,
        send: SyncSender<Packet>,
        overflow: Arc<AtomicBool>,
        diagnostics: Arc<Diagnostics>,
    ) {
        let owner = unsafe { GetWindowThreadProcessId(window, ptr::null_mut()) };
        let window = window as usize;
        let root = root as usize;
        let worker = self.clone();
        let stats = diagnostics.clone();
        if thread::Builder::new()
            .name("rdp-keyboard".into())
            .spawn(move || {
                if let Err(error) = attach_to_window_desktop(owner) {
                    *stats.error.lock().unwrap() = Some(error);
                    worker.stopped.store(true, Ordering::SeqCst);
                    return;
                }
                let mut message = MSG::default();
                unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_NOREMOVE) };
                worker
                    .id
                    .store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
                if worker.stopped.load(Ordering::SeqCst) {
                    worker.id.store(0, Ordering::SeqCst);
                    return;
                }
                let window = window as HWND;
                ACTIVE.with(|state| {
                    *state.borrow_mut() = Some(HookCapture {
                        keys: Capture {
                            window,
                            root: root as HWND,
                            pending: send,
                            overflow,
                            workspace_keys: RefCell::default(),
                        },
                        worker: worker.clone(),
                        diagnostics: stats.clone(),
                        shortcuts: Cell::default(),
                    });
                });
                let mut hook = worker.install(window, &stats);
                while !worker.stopped.load(Ordering::SeqCst)
                    && unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } > 0
                {
                    if message.message == REARM_HOOK
                        && message.hwnd.is_null()
                        && !worker.stopped.load(Ordering::SeqCst)
                    {
                        if let Some(hook) = hook.take() {
                            stats.uninstall(hook);
                        }
                        hook = worker.install(window, &stats);
                    }
                }
                worker.installed.store(false, Ordering::Relaxed);
                worker.id.store(0, Ordering::SeqCst);
                worker.stopped.store(true, Ordering::SeqCst);
                if let Some(hook) = hook {
                    stats.uninstall(hook);
                }
            })
            .is_err()
        {
            self.stopped.store(true, Ordering::SeqCst);
            *diagnostics.error.lock().unwrap() =
                Some("Não foi possível iniciar a thread do hook.".into());
        }
    }

    fn install(&self, window: HWND, stats: &Diagnostics) -> Option<HHOOK> {
        let hook = match install_hook() {
            Ok(hook) => {
                stats.installs.fetch_add(1, Ordering::Relaxed);
                Some(hook)
            }
            Err(error) => {
                *stats.error.lock().unwrap() = Some(error);
                None
            }
        };
        self.installed.store(hook.is_some(), Ordering::Relaxed);
        unsafe { PostMessageW(window, WAKE_INPUT, 0, 0) };
        hook
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let id = self.id.load(Ordering::SeqCst);
        if id != 0 {
            unsafe { PostThreadMessageW(id, WM_QUIT, 0, 0) };
        }
    }

    fn rearm(&self) {
        let id = self.id.load(Ordering::SeqCst);
        if id != 0 && !self.rearm_requested.swap(true, Ordering::Relaxed) {
            unsafe { PostThreadMessageW(id, REARM_HOOK, 0, 0) };
        }
    }
}

impl Diagnostics {
    fn uninstall(&self, hook: HHOOK) {
        if unsafe { UnhookWindowsHookEx(hook) } != 0 {
            self.uninstalls.fetch_add(1, Ordering::Relaxed);
        } else {
            let code = unsafe { GetLastError() };
            if code == ERROR_INVALID_HOOK_HANDLE {
                self.invalid_handles.fetch_add(1, Ordering::Relaxed);
            }
            *self.error.lock().unwrap() = Some(format!("Remoção do hook (Win32 {code})."));
        }
    }
}

fn attach_to_window_desktop(owner: u32) -> Result<(), String> {
    let desktop = unsafe { GetThreadDesktop(owner) };
    if desktop.is_null()
        || (desktop != unsafe { GetThreadDesktop(GetCurrentThreadId()) }
            && unsafe { SetThreadDesktop(desktop) } == 0)
    {
        let code = unsafe { GetLastError() };
        return Err(format!(
            "Área de trabalho do hook indisponível (Win32 {code})."
        ));
    }
    Ok(())
}

fn install_hook() -> Result<HHOOK, String> {
    let mut module = ptr::null_mut();
    if unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            on_key as *const () as *const u16,
            &mut module,
        )
    } == 0
    {
        let code = unsafe { GetLastError() };
        return Err(format!("Módulo do hook indisponível (Win32 {code})."));
    }
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0) };
    if hook.is_null() {
        let code = unsafe { GetLastError() };
        return Err(format!("Falha ao instalar o hook (Win32 {code})."));
    }
    Ok(hook)
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        self.disable();
    }
}

pub fn window(frame: &eframe::Frame) -> HWND {
    match frame.window_handle().map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get() as HWND,
        _ => ptr::null_mut(),
    }
}

fn is_foreground(root: HWND) -> bool {
    !root.is_null() && unsafe { root == GetForegroundWindow() && IsIconic(root) == 0 }
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let consumed = ACTIVE
            .try_with(|state| {
                let state = state.borrow();
                let Some(state) = state.as_ref() else {
                    return false;
                };
                state.diagnostics.calls.fetch_add(1, Ordering::Relaxed);
                if state.worker.stopped.load(Ordering::SeqCst) || !is_foreground(state.keys.root) {
                    return false;
                }
                state.diagnostics.foreground.fetch_add(1, Ordering::Relaxed);
                let keyboard = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
                let Some(packet) = Packet::from_hook(keyboard) else {
                    return false;
                };
                let mut shortcuts = state.shortcuts.get();
                let local = shortcuts.is_local_shortcut(packet, key_down);
                state.shortcuts.set(shortcuts);
                if local
                    || state.keys.workspace_keys.borrow_mut().route_local(
                        packet,
                        state.worker.focus_mode.load(Ordering::Relaxed),
                        key_down,
                    )
                {
                    return false;
                }
                let queued =
                    !state.worker.stopped.load(Ordering::SeqCst) && state.keys.enqueue(packet);
                if queued {
                    unsafe { PostMessageW(state.keys.window, WAKE_INPUT, 0, 0) };
                }
                let intercepted = queued && !updates_local_state(packet.vk);
                if intercepted {
                    state
                        .diagnostics
                        .intercepted
                        .fetch_add(1, Ordering::Relaxed);
                }
                intercepted
            })
            .unwrap_or(false);
        if consumed {
            return 1;
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

pub fn native_options(mut options: eframe::NativeOptions) -> eframe::NativeOptions {
    options.event_loop_builder = Some(Box::new(|builder| {
        // Handle these messages before TranslateMessage can generate duplicate text.
        builder.with_msg_hook(|message| on_window_key(unsafe { &*message.cast::<MSG>() }));
    }));
    options
}

fn on_window_key(message: &MSG) -> bool {
    if message.message == WAKE_INPUT {
        return WINDOW_CAPTURE.with(|state| {
            if state
                .borrow()
                .as_ref()
                .is_some_and(|state| state.keys.window == message.hwnd)
            {
                unsafe { InvalidateRect(message.hwnd, ptr::null(), 0) };
                return true;
            }
            false
        });
    }
    let Some(packet) = Packet::from_window(message.message, message.wParam, message.lParam) else {
        return false;
    };
    WINDOW_CAPTURE
        .try_with(|state| {
            let state = state.borrow();
            let Some(state) = state.as_ref().filter(|state| {
                state.keys.window == message.hwnd && is_foreground(state.keys.root)
            }) else {
                return false;
            };
            if state.keys.workspace_keys.borrow_mut().route_local(
                packet,
                state.worker.focus_mode.load(Ordering::Relaxed),
                key_down,
            ) {
                return false;
            }
            let queued = state.keys.enqueue(packet);
            if queued {
                state.diagnostics.window.fetch_add(1, Ordering::Relaxed);
                if !packet.pressed && matches!(packet.vk, VK_LWIN | VK_RWIN) {
                    state.worker.rearm();
                }
                unsafe { InvalidateRect(state.keys.window, ptr::null(), 0) };
            }
            queued
        })
        .unwrap_or(false)
}

impl Capture {
    fn enqueue(&self, packet: Packet) -> bool {
        let queued = self.pending.try_send(packet).is_ok();
        if !queued {
            self.overflow.store(true, Ordering::Relaxed);
        }
        queued
    }
}

impl Packet {
    fn from_window(message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<Self> {
        let pressed = match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => true,
            WM_KEYUP | WM_SYSKEYUP => false,
            _ => return None,
        };
        let vk = VIRTUAL_KEY::try_from(wparam).ok()?;
        let scan = scancode(vk, ((lparam >> 16) & 0xff) as u32, lparam & (1 << 24) != 0)?;
        if !matches!(
            scan,
            0xe01c | 0xe035 | 0x37 | 0x47..=0x53 | LEFT_WIN | RIGHT_WIN
        ) {
            return None;
        }
        Some(Self {
            vk,
            scan,
            pressed,
            time: 0,
        })
    }

    fn from_hook(keyboard: &KBDLLHOOKSTRUCT) -> Option<Self> {
        let vk = VIRTUAL_KEY::try_from(keyboard.vkCode).ok()?;
        Some(Self {
            vk,
            scan: scancode(vk, keyboard.scanCode, keyboard.flags & LLKHF_EXTENDED != 0)?,
            pressed: keyboard.flags & LLKHF_UP == 0,
            time: keyboard.time,
        })
    }
}

fn updates_local_state(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_CAPITAL
            | VK_NUMLOCK
            | VK_SCROLL
            | VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
    )
}

fn key_down(key: VIRTUAL_KEY) -> bool {
    (unsafe { GetAsyncKeyState(i32::from(key)) }) < 0
}

fn workspace_shortcut(packet: Packet, focused: bool, down: impl Fn(VIRTUAL_KEY) -> bool) -> bool {
    if !packet.pressed
        || !matches!(packet.vk, VK_F11 | VK_TAB | VK_PRIOR | VK_NEXT | VK_RIGHT)
        || !down(VK_CONTROL)
        || down(VK_MENU)
        || down(VK_LWIN)
        || down(VK_RWIN)
    {
        return false;
    }
    match packet.vk {
        VK_F11 => down(VK_SHIFT),
        VK_RIGHT => focused && down(VK_SHIFT),
        _ => focused && !down(VK_SHIFT),
    }
}

impl WorkspaceKeys {
    fn route_local(
        &mut self,
        packet: Packet,
        focused: bool,
        down: impl Fn(VIRTUAL_KEY) -> bool,
    ) -> bool {
        if !matches!(packet.vk, VK_F11 | VK_TAB | VK_PRIOR | VK_NEXT | VK_RIGHT) {
            return false;
        }
        if packet.pressed {
            *self
                .local_by_scan
                .entry(packet.scan)
                .or_insert_with(|| workspace_shortcut(packet, focused, down))
        } else {
            self.local_by_scan.remove(&packet.scan).unwrap_or(false)
        }
    }
}

impl ShortcutState {
    fn is_local_shortcut(&mut self, packet: Packet, down: impl Fn(VIRTUAL_KEY) -> bool) -> bool {
        if packet.scan == RIGHT_ALT {
            if packet.pressed {
                self.right_alt_is_altgr
                    .get_or_insert(self.left_ctrl_press == Some(packet.time));
            } else {
                self.right_alt_is_altgr = None;
            }
        }
        self.left_ctrl_press = (packet.scan == LEFT_CTRL && packet.pressed).then_some(packet.time);
        let vk = packet.vk;
        if !packet.pressed || !matches!(vk, VK_TAB | VK_ESCAPE | VK_F4 | VK_DELETE) {
            return false;
        }
        let alt = down(VK_LMENU)
            || (down(VK_RMENU) && !self.right_alt_is_altgr.unwrap_or_else(|| down(VK_LCONTROL)));
        (matches!(vk, VK_TAB | VK_ESCAPE | VK_F4) && alt)
            || (vk == VK_ESCAPE && down(VK_CONTROL) && down(VK_SHIFT))
            || (vk == VK_DELETE && down(VK_CONTROL) && alt)
    }
}

fn scancode(vk: VIRTUAL_KEY, make: u32, extended: bool) -> Option<u16> {
    match vk {
        VK_LWIN => Some(LEFT_WIN),
        VK_RWIN => Some(RIGHT_WIN),
        VK_PACKET => u16::try_from(make).ok(),
        VK_NUMLOCK => Some(0x45),
        VK_PAUSE => None,
        _ => {
            let make = u8::try_from(make).ok().filter(|&make| make != 0)?;
            Some(u16::from(make) | if extended { 0xe000 } else { 0 })
        }
    }
}

impl Keys {
    fn restore_modifiers(
        &mut self,
        ctrl: bool,
        down: impl Fn(VIRTUAL_KEY) -> bool,
    ) -> Vec<Operation> {
        let altgr = down(VK_RMENU) && !ctrl;
        MODIFIER_KEYS
            .into_iter()
            .filter_map(|(vk, scan)| {
                if down(vk) && !(vk == VK_LCONTROL && altgr) {
                    self.held.insert(scan);
                    Some(Operation::KeyPressed(Scancode::from_u16(scan)))
                } else {
                    self.held.remove(&scan);
                    None
                }
            })
            .collect()
    }

    fn input(&mut self, packets: &[Packet]) -> Vec<Input> {
        let mut input = Vec::with_capacity(packets.len());
        for (index, packet) in packets.iter().enumerate() {
            let Packet {
                vk,
                scan,
                pressed,
                time,
            } = *packet;
            if vk == VK_PACKET {
                if pressed && let Some(character) = self.text(scan) {
                    input.push(Input::Text(character));
                }
                continue;
            }
            if scan == LEFT_CTRL
                && packets.get(index + 1).is_some_and(|next| {
                    next.scan == RIGHT_ALT && time == next.time && pressed == next.pressed
                })
            {
                continue;
            }
            if !pressed {
                if self.held.remove(&scan) {
                    input.push(Input::Key(Operation::KeyReleased(Scancode::from_u16(scan))));
                }
                continue;
            }
            let ctrl = self.held.contains(&LEFT_CTRL) || self.held.contains(&RIGHT_CTRL);
            let shift = self.held.contains(&LEFT_SHIFT) || self.held.contains(&RIGHT_SHIFT);
            let left_alt = self.held.contains(&LEFT_ALT);
            let right_alt = self.held.contains(&RIGHT_ALT);
            let win = self.held.contains(&LEFT_WIN) || self.held.contains(&RIGHT_WIN);
            if !right_alt
                && !win
                && ((vk == u16::from(b'V') && ctrl)
                    || (vk == VK_INSERT && scan == 0xe052 && shift && !ctrl && !left_alt))
            {
                input.push(Input::Paste(PasteModifiers {
                    shift: ctrl && shift,
                    alt: left_alt,
                    right_alt: false,
                }));
            } else if self.held.insert(scan) || !updates_local_state(vk) {
                input.push(Input::Key(Operation::KeyPressed(Scancode::from_u16(scan))));
            }
        }
        input
    }

    fn text(&mut self, unit: u16) -> Option<char> {
        if (0xd800..=0xdbff).contains(&unit) {
            self.surrogate = Some(unit);
            return None;
        }
        let first = self.surrogate.take();
        let text = if (0xdc00..=0xdfff).contains(&unit) {
            char::decode_utf16([first?, unit]).next()?.ok()?
        } else {
            char::from_u32(u32::from(unit))?
        };
        (!text.is_control()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;
    use windows_sys::Win32::UI::WindowsAndMessaging::LLKHF_INJECTED;

    #[test]
    fn native_next_tab_shortcut_is_local_only_in_focus_mode() {
        let ctrl_shift = |key| matches!(key, VK_CONTROL | VK_SHIFT);
        let right = Packet {
            vk: VK_RIGHT,
            scan: 0xe04d,
            pressed: true,
            time: 0,
        };
        assert!(workspace_shortcut(right, true, ctrl_shift));
        assert!(!workspace_shortcut(right, false, ctrl_shift));
        assert!(!workspace_shortcut(right, true, |key| key == VK_CONTROL));
    }

    #[test]
    fn native_focus_shortcut_does_not_consume_a_remote_key_release() {
        let page_down = Packet {
            vk: VK_NEXT,
            scan: 0xe051,
            pressed: true,
            time: 0,
        };
        let ctrl = |key| key == VK_CONTROL;
        let mut keys = WorkspaceKeys::default();
        assert!(!keys.route_local(page_down, true, |_| false));
        assert!(!keys.route_local(page_down, true, ctrl));
        assert!(!keys.route_local(
            Packet {
                pressed: false,
                ..page_down
            },
            true,
            ctrl
        ));
        assert!(keys.route_local(page_down, true, ctrl));
    }

    #[test]
    fn native_focus_toggle_sends_two_complete_presses_to_egui() {
        let mut keys = WorkspaceKeys::default();
        let ctrl_shift = |key| matches!(key, VK_CONTROL | VK_SHIFT);
        let press = Packet {
            vk: VK_F11,
            scan: 0x57,
            pressed: true,
            time: 0,
        };
        let release = Packet {
            pressed: false,
            ..press
        };
        let ctx = egui::Context::default();
        for focused in [false, true] {
            assert!(keys.route_local(press, focused, ctrl_shift));
            let _ = ctx.run(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: egui::Key::F11,
                        physical_key: Some(egui::Key::F11),
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                    }],
                    ..Default::default()
                },
                |ctx| {
                    assert!(ctx.input(|input| input.events.iter().any(|event| matches!(
                        event,
                        egui::Event::Key {
                            key: egui::Key::F11,
                            pressed: true,
                            repeat: false,
                            ..
                        }
                    ))))
                },
            );
            assert!(keys.route_local(release, !focused, |_| false));
            let _ = ctx.run(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: egui::Key::F11,
                        physical_key: Some(egui::Key::F11),
                        pressed: false,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ctx| assert!(!ctx.input(|input| input.key_down(egui::Key::F11))),
            );
        }
    }

    #[test]
    fn window_fallback_preserves_keypad_positions_without_taking_main_keys() {
        let message_data = |scan: u16| {
            LPARAM::from(scan as u8) << 16 | (if scan & 0xe000 != 0 { 1 << 24 } else { 0 })
        };
        for (vk, scan) in [
            (0x0d, 0xe01c),
            (0x6f, 0xe035),
            (0x6d, 0x004a),
            (0x6b, 0x004e),
            (0x6a, 0x0037),
            (0x61, 0x004f),
            (0x23, 0x004f),
            (VK_LWIN, LEFT_WIN),
            (VK_RWIN, RIGHT_WIN),
        ] {
            let press =
                Packet::from_window(WM_KEYDOWN, usize::from(vk), message_data(scan)).unwrap();
            let release =
                Packet::from_window(WM_KEYUP, usize::from(vk), message_data(scan)).unwrap();
            assert!(
                matches!(Keys::default().input(&[press, release]).as_slice(),
                    [Input::Key(Operation::KeyPressed(a)), Input::Key(Operation::KeyReleased(b))]
                    if a.as_u16() == scan && b.as_u16() == scan
                )
            );
        }
        for (vk, scan) in [
            (0x0du16, 0x001c),
            (0x31, 0x0002),
            (0x23, 0xe04f),
            (0xbf, 0x0035),
        ] {
            assert!(Packet::from_window(WM_KEYDOWN, usize::from(vk), message_data(scan)).is_none());
        }
    }

    #[test]
    fn missing_window_does_not_activate_native_capture() {
        let mut keyboard = Keyboard::default();
        assert!(!keyboard.enable(ptr::null_mut(), false));
        assert!(keyboard.take_input().is_empty());
    }

    #[test]
    fn accepts_injected_extended_key_press_and_release() {
        let mut keys = Keys::default();
        let mut event = KBDLLHOOKSTRUCT {
            vkCode: u32::from(b'\r'),
            scanCode: 0x1c,
            flags: LLKHF_INJECTED | LLKHF_EXTENDED,
            ..Default::default()
        };
        let press = Packet::from_hook(&event).unwrap();
        event.flags |= LLKHF_UP;
        let release = Packet::from_hook(&event).unwrap();
        assert!(matches!(keys.input(&[press, release]).as_slice(),
            [Input::Key(Operation::KeyPressed(a)), Input::Key(Operation::KeyReleased(b))]
            if a.as_u16() == 0xe01c && b.as_u16() == 0xe01c
        ));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop; run without typing during the test"]
    fn win_keys_reach_the_hook_without_leaving_the_foreground_window() {
        use std::time::Duration;
        use windows_sys::Win32::{
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Input::KeyboardAndMouse::{
                    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
                    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, SendInput,
                },
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, SetForegroundWindow, WS_OVERLAPPEDWINDOW,
                    WS_VISIBLE,
                },
            },
        };

        struct Window(HWND);
        impl Drop for Window {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }
        let window = Window(unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!("Regulus keyboard test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                20,
                20,
                320,
                200,
                ptr::null_mut(),
                ptr::null_mut(),
                GetModuleHandleW(ptr::null()),
                ptr::null(),
            )
        });
        assert!(!window.0.is_null());
        unsafe { SetForegroundWindow(window.0) };
        assert!(
            is_foreground(window.0),
            "The test window needs foreground focus"
        );

        let raw_keyboard = RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            hwndTarget: window.0,
            ..Default::default()
        };
        assert_ne!(
            unsafe {
                RegisterRawInputDevices(&raw_keyboard, 1, size_of::<RAWINPUTDEVICE>() as u32)
            },
            0,
            "Raw keyboard registration failed (Win32 {})",
            unsafe { GetLastError() }
        );

        let mut keyboard = Keyboard::default();
        let wait_for_install = |keyboard: &mut Keyboard, expected_installs| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if keyboard.enable(window.0, false)
                    && keyboard.diagnostics.installs.load(Ordering::Relaxed) >= expected_installs
                {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            panic!("{}", keyboard.diagnostic());
        };
        wait_for_install(&mut keyboard, 1);
        for scan in [LEFT_WIN, RIGHT_WIN] {
            let keys = [0, KEYEVENTF_KEYUP].map(|flag| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wScan: scan & 0xff,
                        dwFlags: KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | flag,
                        ..Default::default()
                    },
                },
            });
            assert!(is_foreground(window.0));
            assert_eq!(
                unsafe { SendInput(2, keys.as_ptr(), size_of::<INPUT>() as i32) },
                2
            );
            let capture = keyboard.capture.as_ref().unwrap();
            for pressed in [true, false] {
                let packet = capture
                    .pending
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap_or_else(|error| panic!("{error}: {}", keyboard.diagnostic()));
                assert_eq!((packet.scan, packet.pressed), (scan, pressed));
            }
            assert!(keyboard.diagnostics.intercepted.load(Ordering::Relaxed) >= 2);
            assert!(is_foreground(window.0), "Local Start menu stole focus");
        }
        keyboard.disable();
        assert_eq!(keyboard.diagnostics.installs.load(Ordering::Relaxed), 1);
        wait_for_install(&mut keyboard, 2);
        assert!(keyboard.diagnostics.calls.load(Ordering::Relaxed) >= 4);
    }

    #[test]
    fn windows_make_codes_preserve_the_extended_bit_and_keypad_codes() {
        for (vk, make, extended, expected) in [
            (0x0d, 0x1c, false, 0x001c),
            (0x0d, 0x1c, true, 0xe01c),
            (0x31, 0x02, false, 0x0002),
            (0x61, 0x4f, false, 0x004f),
            (0x6f, 0x35, true, 0xe035),
            (0x6d, 0x4a, false, 0x004a),
            (0xa5, 0x38, true, 0xe038),
            (VK_NUMLOCK, 0x45, true, 0x0045),
            (VK_NUMLOCK, 0x45, false, 0x0045),
            (VK_LWIN, 0x5b, true, 0xe05b),
            (VK_RWIN, 0x5c, true, 0xe05c),
        ] {
            assert_eq!(scancode(vk, make, extended), Some(expected));
        }
        assert_eq!(scancode(0, 0, false), None);
        assert_eq!(scancode(VK_PAUSE, 0x45, false), None);
    }

    #[test]
    fn altgr_drops_the_synthetic_left_control_and_preserves_the_extended_alt() {
        let mut keys = Keys::default();
        let packets = [
            Packet {
                vk: 0xa2,
                scan: LEFT_CTRL,
                pressed: true,
                time: 10,
            },
            Packet {
                vk: 0xa5,
                scan: RIGHT_ALT,
                pressed: true,
                time: 10,
            },
            Packet {
                vk: 0x51,
                scan: 0x10,
                pressed: true,
                time: 12,
            },
        ];
        assert!(matches!(keys.input(&packets).as_slice(),
            [Input::Key(Operation::KeyPressed(alt)), Input::Key(Operation::KeyPressed(q))]
            if alt.as_u16() == 0xe038 && q.as_u16() == 0x10
        ));
    }

    #[test]
    fn right_alt_tab_is_local_unless_right_alt_is_altgr() {
        let packet = |vk, scan, time| Packet {
            vk,
            scan,
            time,
            pressed: true,
        };
        let right_alt_down = |vk| matches!(vk, VK_RMENU | VK_LCONTROL | VK_CONTROL);
        for (ctrl_time, expected_local) in [(10, false), (5, true)] {
            let mut shortcuts = ShortcutState::default();
            assert!(
                !shortcuts
                    .is_local_shortcut(packet(VK_LCONTROL, LEFT_CTRL, ctrl_time), right_alt_down)
            );
            assert!(!shortcuts.is_local_shortcut(packet(VK_RMENU, RIGHT_ALT, 10), right_alt_down));
            assert_eq!(
                shortcuts.is_local_shortcut(packet(VK_TAB, 0x0f, 11), right_alt_down),
                expected_local
            );
        }
    }

    #[test]
    fn capture_restores_held_modifiers_without_repeating_them_or_sending_altgrs_ctrl() {
        let mut keys = Keys::default();
        assert!(matches!(
            keys.restore_modifiers(true, |vk| vk == VK_RCONTROL).as_slice(),
            [Operation::KeyPressed(key)] if key.as_u16() == RIGHT_CTRL
        ));
        let ctrl = Packet {
            vk: VK_RCONTROL,
            scan: RIGHT_CTRL,
            pressed: true,
            time: 0,
        };
        assert!(keys.input(&[ctrl]).is_empty());
        assert!(matches!(
            keys.input(&[Packet { pressed: false, ..ctrl }]).as_slice(),
            [Input::Key(Operation::KeyReleased(key))] if key.as_u16() == RIGHT_CTRL
        ));
        assert!(matches!(
            keys.restore_modifiers(false, |vk| matches!(vk, VK_LCONTROL | VK_RMENU)).as_slice(),
            [Operation::KeyPressed(key)] if key.as_u16() == RIGHT_ALT
        ));
    }

    #[test]
    fn lock_keys_toggle_only_once_per_press() {
        for (vk, scan) in [(VK_CAPITAL, 0x3a), (VK_NUMLOCK, 0x45), (VK_SCROLL, 0x46)] {
            let press = Packet {
                vk,
                scan,
                pressed: true,
                time: 0,
            };
            let release = Packet {
                pressed: false,
                ..press
            };
            let events = Keys::default().input(&[press, press, release, press, release]);
            assert!(matches!(events.as_slice(),
                [Input::Key(Operation::KeyPressed(a)), Input::Key(Operation::KeyReleased(b)),
                 Input::Key(Operation::KeyPressed(c)), Input::Key(Operation::KeyReleased(d))]
                if [a, b, c, d].iter().all(|key| key.as_u16() == scan)
            ));
        }
    }
}
