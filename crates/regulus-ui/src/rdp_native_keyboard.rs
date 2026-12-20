use std::{cell::RefCell, ptr};

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use regulus_rdp::{Operation, PasteModifiers, Scancode};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VIRTUAL_KEY, VK_CAPITAL, VK_DELETE, VK_ESCAPE, VK_F4, VK_INSERT,
            VK_LWIN, VK_NUMLOCK, VK_PACKET, VK_PAUSE, VK_RWIN, VK_SCROLL, VK_TAB,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, HC_ACTION, HHOOK, IsIconic, KBDLLHOOKSTRUCT,
            LLKHF_EXTENDED, LLKHF_UP, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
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
    hook: Option<HHOOK>,
    keys: Keys,
}

struct Capture {
    window: HWND,
    ctx: egui::Context,
    pending: Vec<Packet>,
    overflow: bool,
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
    pub fn enable(&mut self, window: HWND, ctx: &egui::Context) -> bool {
        if !is_foreground(window) {
            self.disable();
            return false;
        }
        if self.hook.is_none() {
            let hook = unsafe {
                SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(on_key),
                    GetModuleHandleW(ptr::null()),
                    0,
                )
            };
            if hook.is_null() {
                return false;
            }
            ACTIVE.with(|state| {
                *state.borrow_mut() = Some(Capture {
                    window,
                    ctx: ctx.clone(),
                    pending: Vec::with_capacity(QUEUE_LIMIT),
                    overflow: false,
                });
            });
            self.hook = Some(hook);
        }
        true
    }

    pub fn disable(&mut self) {
        if let Some(hook) = self.hook.take() {
            let _ = ACTIVE.try_with(|state| *state.borrow_mut() = None);
            unsafe { UnhookWindowsHookEx(hook) };
            self.keys = Keys::default();
        }
    }

    pub fn take_input(&mut self) -> Vec<Input> {
        let (packets, overflow) = ACTIVE.with(|state| {
            let mut state = state.borrow_mut();
            let Some(state) = state.as_mut() else {
                return (Vec::new(), false);
            };
            let packets = if state.pending.is_empty() {
                Vec::new()
            } else {
                std::mem::replace(&mut state.pending, Vec::with_capacity(QUEUE_LIMIT))
            };
            (packets, std::mem::take(&mut state.overflow))
        });
        if overflow {
            self.keys = Keys::default();
            return vec![Input::Reset];
        }
        self.keys.input(&packets)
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
                let Ok(mut state) = state.try_borrow_mut() else {
                    return false;
                };
                let Some(state) = state.as_mut().filter(|state| is_foreground(state.window)) else {
                    return false;
                };
                let keyboard = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
                let Ok(vk) = VIRTUAL_KEY::try_from(keyboard.vkCode) else {
                    return false;
                };
                let pressed = keyboard.flags & LLKHF_UP == 0;
                if pressed && is_local_shortcut(vk) {
                    return false;
                }
                let Some(scan) =
                    scancode(vk, keyboard.scanCode, keyboard.flags & LLKHF_EXTENDED != 0)
                else {
                    return false;
                };
                if state.pending.len() < QUEUE_LIMIT {
                    state.pending.push(Packet {
                        vk,
                        scan,
                        pressed,
                        time: keyboard.time,
                    });
                } else {
                    state.overflow = true;
                }
                state.ctx.request_repaint();
                matches!(vk, VK_LWIN | VK_RWIN)
            })
            .unwrap_or(false);
        if consumed {
            return 1;
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

fn is_local_shortcut(vk: VIRTUAL_KEY) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_LMENU, VK_SHIFT};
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
