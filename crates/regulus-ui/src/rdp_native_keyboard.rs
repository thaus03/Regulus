use std::{
    cell::RefCell,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use regulus_rdp::{Operation, PasteModifiers, Scancode};
use windows_sys::Win32::{
    Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM},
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
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_F4,
            VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NUMLOCK, VK_PACKET,
            VK_PAUSE, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_TAB,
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
const LEFT_CTRL: u16 = 0x1d;
const RIGHT_CTRL: u16 = 0xe01d;
const LEFT_ALT: u16 = 0x38;
const RIGHT_ALT: u16 = 0xe038;
const LEFT_SHIFT: u16 = 0x2a;
const RIGHT_SHIFT: u16 = 0x36;
const LEFT_WIN: u16 = 0xe05b;
const RIGHT_WIN: u16 = 0xe05c;

thread_local! {
    static ACTIVE: RefCell<Option<HookCapture>> = const { RefCell::new(None) };
    static WINDOW_CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub struct Keyboard {
    capture: Option<SessionCapture>,
    keys: Keys,
    unavailable: &'static str,
}

struct Worker {
    id: u32,
    thread: JoinHandle<()>,
}

struct SessionCapture {
    window: HWND,
    worker: Result<Worker, String>,
    pending: Receiver<Packet>,
    overflow: Arc<AtomicBool>,
    intercepted: Arc<AtomicBool>,
    callback_entered: Arc<AtomicBool>,
    hook_delivered: Arc<AtomicBool>,
    window_delivered: Arc<AtomicBool>,
}

struct Capture {
    window: HWND,
    root: HWND,
    pending: SyncSender<Packet>,
    overflow: Arc<AtomicBool>,
    delivered: Arc<AtomicBool>,
}

struct HookCapture {
    keys: Capture,
    called: Arc<AtomicBool>,
    intercepted: Arc<AtomicBool>,
}

#[derive(Clone, Copy)]
struct Packet {
    vk: VIRTUAL_KEY,
    scan: u16,
    pressed: bool,
    time: u32,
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
    pub fn enable(&mut self, window: HWND) -> bool {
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
            self.capture = Some(SessionCapture::start(window, root));
        }
        self.capture
            .as_ref()
            .unwrap()
            .worker
            .as_ref()
            .is_ok_and(|worker| !worker.thread.is_finished())
    }

    pub fn disable(&mut self) {
        self.unavailable = "Canvas RDP sem foco ou IME local ativo.";
        if let Some(capture) = self.capture.take() {
            WINDOW_CAPTURE.with(|state| *state.borrow_mut() = None);
            if let Ok(worker) = capture.worker {
                unsafe { PostThreadMessageW(worker.id, WM_QUIT, 0, 0) };
                let _ = worker.thread.join();
            }
            self.keys = Keys::default();
        }
    }

    pub fn diagnostic(&self) -> String {
        let Some(capture) = &self.capture else {
            return self.unavailable.to_owned();
        };
        let hook = match &capture.worker {
            Err(error) => error.as_str(),
            Ok(worker) if worker.thread.is_finished() => "Hook encerrado.",
            Ok(_) if capture.intercepted.load(Ordering::Relaxed) => "Hook interceptou entrada.",
            Ok(_) if capture.hook_delivered.load(Ordering::Relaxed) => {
                "Hook recebeu entrada, sem interceptação."
            }
            Ok(_) if capture.callback_entered.load(Ordering::Relaxed) => {
                "Hook chamado, sem entrada para a janela em primeiro plano."
            }
            Ok(_) => "Hook instalado, sem entrada recebida.",
        };
        let window = if capture.window_delivered.load(Ordering::Relaxed) {
            "Captura da janela recebeu entrada."
        } else {
            "Captura da janela ativa, sem entrada recebida."
        };
        format!("{hook}\n{window}")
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
}

impl SessionCapture {
    fn start(window: HWND, root: HWND) -> Self {
        let (send, pending) = mpsc::sync_channel(QUEUE_LIMIT);
        let overflow = Arc::new(AtomicBool::new(false));
        let intercepted = Arc::new(AtomicBool::new(false));
        let callback_entered = Arc::new(AtomicBool::new(false));
        let hook_delivered = Arc::new(AtomicBool::new(false));
        let window_delivered = Arc::new(AtomicBool::new(false));
        WINDOW_CAPTURE.with(|state| {
            *state.borrow_mut() = Some(Capture {
                window,
                root,
                pending: send.clone(),
                overflow: overflow.clone(),
                delivered: window_delivered.clone(),
            });
        });
        let worker = Worker::start(
            window,
            root,
            send,
            overflow.clone(),
            hook_delivered.clone(),
            callback_entered.clone(),
            intercepted.clone(),
        );
        Self {
            window,
            worker,
            pending,
            overflow,
            intercepted,
            callback_entered,
            hook_delivered,
            window_delivered,
        }
    }
}

impl Worker {
    fn start(
        window: HWND,
        root: HWND,
        send: SyncSender<Packet>,
        overflow: Arc<AtomicBool>,
        delivered: Arc<AtomicBool>,
        called: Arc<AtomicBool>,
        intercepted: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let (ready, started) = mpsc::channel();
        let owner = unsafe { GetWindowThreadProcessId(window, ptr::null_mut()) };
        let window = window as usize;
        let root = root as usize;
        let thread = thread::Builder::new()
            .name("rdp-keyboard".into())
            .spawn(move || {
                if let Err(error) = attach_to_window_desktop(owner) {
                    let _ = ready.send(Err(error));
                    return;
                }
                let mut message = MSG::default();
                unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_NOREMOVE) };
                ACTIVE.with(|state| {
                    *state.borrow_mut() = Some(HookCapture {
                        keys: Capture {
                            window: window as HWND,
                            root: root as HWND,
                            pending: send,
                            overflow,
                            delivered,
                        },
                        called,
                        intercepted,
                    });
                });
                let hook = match install_hook() {
                    Ok(hook) => hook,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                if ready.send(Ok(unsafe { GetCurrentThreadId() })).is_ok() {
                    while unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } > 0 {}
                }
                unsafe { UnhookWindowsHookEx(hook) };
            })
            .map_err(|_| "Não foi possível iniciar a thread do hook.".to_owned())?;
        let id = started
            .recv()
            .map_err(|_| "A thread do hook encerrou antes da instalação.".to_owned())??;
        Ok(Self { id, thread })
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
                state.called.store(true, Ordering::Relaxed);
                if !is_foreground(state.keys.root) {
                    return false;
                }
                state.keys.delivered.store(true, Ordering::Relaxed);
                let keyboard = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
                let Some(packet) = Packet::from_hook(keyboard) else {
                    return false;
                };
                if packet.pressed && is_local_shortcut(packet.vk) {
                    return false;
                }
                let queued = state.keys.enqueue(packet);
                if queued {
                    unsafe { PostMessageW(state.keys.window, WAKE_INPUT, 0, 0) };
                }
                let intercepted = queued && !updates_local_state(packet.vk);
                if intercepted {
                    state.intercepted.store(true, Ordering::Relaxed);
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
                .is_some_and(|state| state.window == message.hwnd)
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
            let Some(state) = state
                .as_ref()
                .filter(|state| state.window == message.hwnd && is_foreground(state.root))
            else {
                return false;
            };
            let queued = state.enqueue(packet);
            if queued {
                state.delivered.store(true, Ordering::Relaxed);
                unsafe { InvalidateRect(state.window, ptr::null(), 0) };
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

fn is_local_shortcut(vk: VIRTUAL_KEY) -> bool {
    let down = |key| (unsafe { GetAsyncKeyState(i32::from(key)) }) < 0;
    (matches!(vk, VK_TAB | VK_ESCAPE | VK_F4) && down(VK_LMENU))
        || (vk == VK_ESCAPE && down(VK_CONTROL) && down(VK_SHIFT))
        || (vk == VK_DELETE && down(VK_CONTROL) && down(VK_LMENU))
}

fn scancode(vk: VIRTUAL_KEY, make: u32, extended: bool) -> Option<u16> {
    match vk {
        VK_LWIN => Some(LEFT_WIN),
        VK_RWIN => Some(RIGHT_WIN),
        VK_PACKET => u16::try_from(make).ok(),
        VK_PAUSE => None,
        _ => {
            let make = u8::try_from(make).ok().filter(|&make| make != 0)?;
            Some(u16::from(make) | if extended { 0xe000 } else { 0 })
        }
    }
}

impl Keys {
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
            } else if self.held.insert(scan) || !matches!(vk, VK_CAPITAL | VK_NUMLOCK | VK_SCROLL) {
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
    use windows_sys::Win32::UI::WindowsAndMessaging::LLKHF_INJECTED;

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
        assert!(!keyboard.enable(ptr::null_mut()));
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

        let mut keyboard = Keyboard::default();
        assert!(keyboard.enable(window.0), "{}", keyboard.diagnostic());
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
            assert!(capture.intercepted.load(Ordering::Relaxed));
            assert!(is_foreground(window.0), "Local Start menu stole focus");
        }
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
            (VK_LWIN, 0x5b, true, 0xe05b),
            (VK_RWIN, 0x5c, true, 0xe05c),
        ] {
            assert_eq!(scancode(vk, make, extended), Some(expected));
        }
        assert_eq!(scancode(0, 0, false), None);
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
    fn lock_keys_toggle_only_once_per_press() {
        for (vk, scan) in [(VK_CAPITAL, 0x3a), (VK_NUMLOCK, 0xe045), (VK_SCROLL, 0x46)] {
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
