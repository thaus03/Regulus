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
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::InvalidateRect,
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_F4,
            VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NUMLOCK, VK_PACKET,
            VK_PAUSE, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_TAB,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, HC_ACTION, IsIconic, KBDLLHOOKSTRUCT,
            LLKHF_EXTENDED, LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
            SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_QUIT,
        },
    },
};

const QUEUE_LIMIT: usize = 128;
const LEFT_CTRL: u16 = 0x1d;
const RIGHT_CTRL: u16 = 0xe01d;
const LEFT_ALT: u16 = 0x38;
const RIGHT_ALT: u16 = 0xe038;
const LEFT_SHIFT: u16 = 0x2a;
const RIGHT_SHIFT: u16 = 0x36;
const LEFT_WIN: u16 = 0xe05b;
const RIGHT_WIN: u16 = 0xe05c;

thread_local! {
    static ACTIVE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub struct Keyboard {
    worker: Option<Worker>,
    keys: Keys,
}

struct Worker {
    id: u32,
    thread: JoinHandle<()>,
    pending: Receiver<Packet>,
    overflow: Arc<AtomicBool>,
}

struct Capture {
    window: HWND,
    pending: SyncSender<Packet>,
    overflow: Arc<AtomicBool>,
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
        if !is_foreground(window) {
            self.disable();
            return false;
        }
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.thread.is_finished())
        {
            return true;
        }
        self.disable();
        self.worker = Worker::start(window);
        self.worker.is_some()
    }

    pub fn disable(&mut self) {
        if let Some(worker) = self.worker.take() {
            unsafe { PostThreadMessageW(worker.id, WM_QUIT, 0, 0) };
            let _ = worker.thread.join();
            self.keys = Keys::default();
        }
    }

    pub fn take_input(&mut self) -> Vec<Input> {
        let Some(worker) = &self.worker else {
            return Vec::new();
        };
        let packets: Vec<_> = worker.pending.try_iter().take(QUEUE_LIMIT).collect();
        let mut input = self.keys.input(&packets);
        if worker.overflow.swap(false, Ordering::Relaxed) {
            self.keys = Keys::default();
            input.push(Input::Reset);
        }
        input
    }
}

impl Worker {
    fn start(window: HWND) -> Option<Self> {
        let (ready, started) = mpsc::channel();
        let (send, pending) = mpsc::sync_channel(QUEUE_LIMIT);
        let overflow = Arc::new(AtomicBool::new(false));
        let worker_overflow = overflow.clone();
        let window = window as usize;
        let thread = thread::Builder::new()
            .name("rdp-keyboard".into())
            .spawn(move || {
                let mut message = MSG::default();
                unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_NOREMOVE) };
                ACTIVE.with(|state| {
                    *state.borrow_mut() = Some(Capture {
                        window: window as HWND,
                        pending: send,
                        overflow: worker_overflow,
                    });
                });
                let hook = unsafe {
                    SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(on_key),
                        GetModuleHandleW(ptr::null()),
                        0,
                    )
                };
                if hook.is_null() {
                    return;
                }
                if ready.send(unsafe { GetCurrentThreadId() }).is_ok() {
                    while unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } > 0 {}
                }
                unsafe { UnhookWindowsHookEx(hook) };
            })
            .ok()?;
        let id = started.recv().ok()?;
        Some(Self {
            id,
            thread,
            pending,
            overflow,
        })
    }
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

fn is_foreground(window: HWND) -> bool {
    !window.is_null() && unsafe { GetForegroundWindow() == window && IsIconic(window) == 0 }
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let consumed = ACTIVE
            .try_with(|state| {
                let state = state.borrow();
                let Some(state) = state.as_ref().filter(|state| is_foreground(state.window)) else {
                    return false;
                };
                let keyboard = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
                let Some(packet) = Packet::from_hook(keyboard) else {
                    return false;
                };
                if packet.pressed && is_local_shortcut(packet.vk) {
                    return false;
                }
                let queued = state.pending.try_send(packet).is_ok();
                if !queued {
                    state.overflow.store(true, Ordering::Relaxed);
                }
                unsafe { InvalidateRect(state.window, ptr::null(), 0) };
                queued && !updates_local_state(packet.vk)
            })
            .unwrap_or(false);
        if consumed {
            return 1;
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

impl Packet {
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
