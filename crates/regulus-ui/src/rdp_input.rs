use std::collections::BTreeMap;

use eframe::egui::{self, Event, Key, Modifiers};
use regulus_rdp::{
    ClipboardShortcut, KeyboardLocks, MouseButton, MousePosition, Operation, Scancode,
};

#[derive(Default)]
pub struct Keyboard {
    pressed: BTreeMap<PressedKey, Scancode>,
    #[cfg(target_os = "linux")]
    abnt2: bool,
    modifiers: Modifiers,
    right_alt: bool,
    suppress_paired_text: bool,
    composing: bool,
    locks: Option<KeyboardLocks>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PressedKey {
    Egui(Key),
    #[cfg(target_os = "linux")]
    KeypadDivide,
}

enum Abnt2Key {
    #[cfg(target_os = "linux")]
    Tap(u16),
    #[cfg(target_os = "linux")]
    KeypadDivide,
}

impl Keyboard {
    #[cfg(target_os = "linux")]
    pub fn set_abnt2(&mut self, abnt2: bool) {
        self.abnt2 = abnt2;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn changed_locks(&mut self, locks: KeyboardLocks) -> bool {
        self.locks.replace(locks) != Some(locks)
    }

    fn modifiers(
        &mut self,
        mut modifiers: Modifiers,
        right_alt: bool,
        operations: &mut Vec<Operation>,
    ) {
        if right_alt {
            modifiers.ctrl &= !modifiers.alt;
            modifiers.alt = false;
        }
        for (before, after, code) in [
            (self.modifiers.ctrl, modifiers.ctrl, 0x1d),
            (self.modifiers.shift, modifiers.shift, 0x2a),
            (self.modifiers.alt, modifiers.alt, 0x38),
            (self.right_alt, right_alt, 0xe038),
        ] {
            if before != after {
                let key = Scancode::from_u16(code);
                operations.push(if after {
                    Operation::KeyPressed(key)
                } else {
                    Operation::KeyReleased(key)
                });
            }
        }
        self.modifiers = modifiers;
        self.right_alt = right_alt;
    }

    pub fn key(&mut self, event: &Event, next: Option<&Event>, right_alt: bool) -> Vec<Operation> {
        let suppress_paired_text = std::mem::take(&mut self.suppress_paired_text);
        let mut operations = Vec::new();
        match event {
            Event::Key {
                key,
                physical_key,
                pressed,
                modifiers,
                ..
            } => {
                let physical = physical_key.unwrap_or(*key);
                #[cfg(target_os = "linux")]
                let abnt2_code = self
                    .abnt2
                    .then(|| abnt2_scancode(*key, *physical_key))
                    .flatten();
                #[cfg(not(target_os = "linux"))]
                let abnt2_code: Option<Abnt2Key> = None;
                let (physical, mapping, tap) = match abnt2_code {
                    #[cfg(target_os = "linux")]
                    Some(Abnt2Key::Tap(code)) => (
                        PressedKey::Egui(physical),
                        Some((Scancode::from_u16(code), true)),
                        true,
                    ),
                    #[cfg(target_os = "linux")]
                    Some(Abnt2Key::KeypadDivide) => (
                        PressedKey::KeypadDivide,
                        Some((Scancode::from_u16(0xe035), true)),
                        false,
                    ),
                    None => (PressedKey::Egui(physical), scancode(physical), false),
                };
                if !pressed {
                    if !tap && let Some(code) = self.pressed.remove(&physical) {
                        operations.push(Operation::KeyReleased(code));
                    }
                } else if let Some((code, printable)) = mapping {
                    let has_text = matches!(next, Some(Event::Text(_)));
                    let ime_input = matches!(
                        next,
                        Some(Event::Ime(
                            egui::ImeEvent::Preedit(_) | egui::ImeEvent::Commit(_)
                        ))
                    );
                    let shortcut = modifiers.ctrl || modifiers.alt;
                    if !self.composing
                        && !ime_input
                        && (abnt2_code.is_some()
                            || physical_key.is_some()
                            || !printable
                            || shortcut)
                    {
                        let alt_gr = cfg!(windows) && modifiers.ctrl && modifiers.alt && has_text;
                        self.modifiers(*modifiers, right_alt || alt_gr, &mut operations);
                        operations.push(Operation::KeyPressed(code));
                        if tap {
                            operations.push(Operation::KeyReleased(code));
                        } else {
                            self.pressed.insert(physical, code);
                        }
                        self.suppress_paired_text = has_text;
                    }
                }
            }
            Event::Text(_) if suppress_paired_text => {}
            Event::Ime(egui::ImeEvent::Preedit(text)) => self.composing = !text.is_empty(),
            Event::Ime(egui::ImeEvent::Disabled) => self.composing = false,
            Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) => {
                self.composing = false;
                self.modifiers(Modifiers::NONE, false, &mut operations);
                for character in text.chars().filter(|character| !character.is_control()) {
                    operations.extend([
                        Operation::UnicodeKeyPressed(character),
                        Operation::UnicodeKeyReleased(character),
                    ]);
                }
            }
            _ => {}
        }
        operations
    }

    pub fn copy_or_cut(
        &mut self,
        shortcut: ClipboardShortcut,
        keyboard_layout: u32,
        mut modifiers: Modifiers,
        right_alt: bool,
        operations: &mut Vec<Operation>,
    ) {
        let previous = (self.modifiers, self.right_alt);
        let right_alt = modifiers.alt && right_alt;
        modifiers.alt &= !right_alt;
        self.modifiers(modifiers, right_alt, operations);
        let key = shortcut.scancode(keyboard_layout);
        operations.extend([Operation::KeyPressed(key), Operation::KeyReleased(key)]);
        self.modifiers(previous.0, previous.1, operations);
    }

    pub fn right_alt_down(&self) -> bool {
        self.right_alt
    }

    pub fn is_pressed(&self, physical: Key) -> bool {
        self.pressed.contains_key(&PressedKey::Egui(physical))
    }

    pub fn release_modifiers(&mut self, current: Modifiers, right_alt: bool) -> Vec<Operation> {
        let mut ops = Vec::new();
        self.modifiers(
            Modifiers {
                ctrl: self.modifiers.ctrl && current.ctrl,
                alt: self.modifiers.alt && current.alt,
                shift: self.modifiers.shift && current.shift,
                ..Modifiers::NONE
            },
            self.right_alt && right_alt,
            &mut ops,
        );
        ops
    }

    pub fn pointer_button(
        &mut self,
        position: MousePosition,
        button: MouseButton,
        pressed: bool,
        modifiers: Modifiers,
        operations: &mut Vec<Operation>,
    ) {
        self.modifiers(modifiers, self.right_alt, operations);
        operations.push(Operation::MouseMove(position));
        operations.push(if pressed {
            Operation::MouseButtonPressed(button)
        } else {
            Operation::MouseButtonReleased(button)
        });
    }
}

#[cfg(target_os = "linux")]
fn abnt2_scancode(logical: Key, physical: Option<Key>) -> Option<Abnt2Key> {
    // Compose can change the logical key between press and release when egui drops its physical key.
    match (logical, physical) {
        (Key::Slash | Key::Questionmark, None) => Some(Abnt2Key::Tap(0x73)),
        (Key::Backslash | Key::Pipe, None) => Some(Abnt2Key::Tap(0x56)),
        (Key::Slash, Some(Key::Slash)) => Some(Abnt2Key::KeypadDivide),
        _ => None,
    }
}

fn scancode(key: Key) -> Option<(Scancode, bool)> {
    use Key::*;
    let code = match key {
        Escape => 0x01,
        Backspace => 0x0e,
        Tab => 0x0f,
        Enter => 0x1c,
        F1 => 0x3b,
        F2 => 0x3c,
        F3 => 0x3d,
        F4 => 0x3e,
        F5 => 0x3f,
        F6 => 0x40,
        F7 => 0x41,
        F8 => 0x42,
        F9 => 0x43,
        F10 => 0x44,
        F11 => 0x57,
        F12 => 0x58,
        Home => 0xe047,
        ArrowUp => 0xe048,
        PageUp => 0xe049,
        ArrowLeft => 0xe04b,
        ArrowRight => 0xe04d,
        End => 0xe04f,
        ArrowDown => 0xe050,
        PageDown => 0xe051,
        Insert => 0xe052,
        Delete => 0xe053,
        _ => {
            let code = match key {
                Num1 => 0x02,
                Num2 => 0x03,
                Num3 => 0x04,
                Num4 => 0x05,
                Num5 => 0x06,
                Num6 => 0x07,
                Num7 => 0x08,
                Num8 => 0x09,
                Num9 => 0x0a,
                Num0 => 0x0b,
                Minus => 0x0c,
                Equals => 0x0d,
                Plus => 0x4e,
                Q => 0x10,
                W => 0x11,
                E => 0x12,
                R => 0x13,
                T => 0x14,
                Y => 0x15,
                U => 0x16,
                I => 0x17,
                O => 0x18,
                P => 0x19,
                OpenBracket => 0x1a,
                CloseBracket => 0x1b,
                A => 0x1e,
                S => 0x1f,
                D => 0x20,
                F => 0x21,
                G => 0x22,
                H => 0x23,
                J => 0x24,
                K => 0x25,
                L => 0x26,
                Semicolon => 0x27,
                Quote => 0x28,
                Backtick => 0x29,
                Backslash => 0x2b,
                Z => 0x2c,
                X => 0x2d,
                C => 0x2e,
                V => 0x2f,
                B => 0x30,
                N => 0x31,
                M => 0x32,
                Comma => 0x33,
                Period => 0x34,
                Slash => 0x35,
                Space => 0x39,
                _ => return None,
            };
            return Some((Scancode::from_u16(code), true));
        }
    };
    Some((Scancode::from_u16(code), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_synchronize_on_first_input_change_and_refocus() {
        let mut keyboard = Keyboard::default();
        let off = KeyboardLocks {
            scroll: false,
            num: false,
            caps: false,
            kana: false,
        };
        let caps = KeyboardLocks { caps: true, ..off };
        assert!(keyboard.changed_locks(off));
        assert!(!keyboard.changed_locks(off));
        assert!(keyboard.changed_locks(caps));
        assert!(!keyboard.changed_locks(caps));
        keyboard.reset();
        assert!(keyboard.changed_locks(caps));
    }

    fn key(key: Key, physical_key: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: Some(physical_key),
            pressed,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn copy_and_cut_preserve_shift() {
        for (shortcut, layout, code) in [
            (ClipboardShortcut::Copy, 0x0409, 0x2e),
            (ClipboardShortcut::Cut, 0x0409, 0x2d),
            (ClipboardShortcut::Copy, 0x0001_0409, 0x17),
            (ClipboardShortcut::Cut, 0x0001_0409, 0x30),
        ] {
            let mut keyboard = Keyboard::default();
            let mut ops = Vec::new();
            keyboard.copy_or_cut(
                shortcut,
                layout,
                Modifiers::CTRL | Modifiers::SHIFT,
                false,
                &mut ops,
            );
            assert!(matches!(
                ops.as_slice(),
                [Operation::KeyPressed(ctrl), Operation::KeyPressed(shift), Operation::KeyPressed(key), Operation::KeyReleased(released), Operation::KeyReleased(ctrl_up), Operation::KeyReleased(shift_up)]
                if ctrl.as_u16() == 0x1d && shift.as_u16() == 0x2a && key.as_u16() == code && key == released && ctrl == ctrl_up && shift == shift_up
            ));
        }
    }

    #[test]
    fn shortcuts_use_physical_keys_and_release_even_after_modifier_changes() {
        let mut keyboard = Keyboard::default();
        let press = keyboard.key(&key(Key::A, Key::Q, true, Modifiers::CTRL), None, false);
        assert!(
            matches!(press.as_slice(), [Operation::KeyPressed(ctrl), Operation::KeyPressed(q)] if ctrl.as_u16() == 0x1d && q.as_u16() == 0x10)
        );
        let release = keyboard.key(&key(Key::A, Key::Q, false, Modifiers::NONE), None, false);
        assert!(matches!(release.as_slice(), [Operation::KeyReleased(q)] if q.as_u16() == 0x10));
        assert_eq!(scancode(Key::ArrowLeft).unwrap().0.as_u16(), 0xe04b);
    }

    #[test]
    fn pointer_buttons_send_held_modifiers_first() {
        let mut keyboard = Keyboard::default();
        let mut operations = Vec::new();
        keyboard.pointer_button(
            MousePosition { x: 25, y: 50 },
            MouseButton::Left,
            true,
            Modifiers::CTRL | Modifiers::SHIFT | Modifiers::ALT,
            &mut operations,
        );
        assert!(matches!(operations.as_slice(), [
            Operation::KeyPressed(ctrl),
            Operation::KeyPressed(shift),
            Operation::KeyPressed(alt),
            Operation::MouseMove(MousePosition { x: 25, y: 50 }),
            Operation::MouseButtonPressed(MouseButton::Left)
        ] if ctrl.as_u16() == 0x1d && shift.as_u16() == 0x2a && alt.as_u16() == 0x38));
    }

    #[test]
    fn alt_and_ctrl_shortcuts_suppress_their_paired_text_only() {
        for (modifier, expected) in [(Modifiers::ALT, 0x38), (Modifiers::CTRL, 0x1d)] {
            let mut keyboard = Keyboard::default();
            let text = Event::Text("f".into());
            let keys = keyboard.key(&key(Key::F, Key::F, true, modifier), Some(&text), false);
            assert!(
                matches!(keys.as_slice(), [Operation::KeyPressed(modifier), Operation::KeyPressed(f)] if modifier.as_u16() == expected && f.as_u16() == 0x21)
            );
            assert!(keyboard.key(&text, None, false).is_empty());
            assert!(matches!(
                keyboard.key(&text, None, false).as_slice(),
                [
                    Operation::KeyReleased(_),
                    Operation::UnicodeKeyPressed('f'),
                    Operation::UnicodeKeyReleased('f')
                ]
            ));
        }
    }

    #[test]
    fn keypad_add_is_not_the_top_row_equals_key() {
        let mut keyboard = Keyboard::default();
        let text = Event::Text("+".into());
        let ops = keyboard.key(
            &key(Key::Plus, Key::Plus, true, Modifiers::NONE),
            Some(&text),
            false,
        );
        assert!(matches!(ops.as_slice(), [Operation::KeyPressed(key)] if key.as_u16() == 0x4e));
        assert!(keyboard.key(&text, None, false).is_empty());
        assert_eq!(scancode(Key::Equals).unwrap().0.as_u16(), 0x0d);
    }

    #[test]
    fn printable_physical_keys_use_scancodes_and_suppress_paired_text() {
        for (logical, physical, modifiers, text, expected) in [
            (Key::Space, Key::Space, Modifiers::NONE, " ", 0x39),
            (Key::Q, Key::Q, Modifiers::SHIFT, "Q", 0x10),
            (Key::Quote, Key::OpenBracket, Modifiers::NONE, "", 0x1a),
            (Key::E, Key::E, Modifiers::NONE, "é", 0x12),
        ] {
            let mut keyboard = Keyboard::default();
            let text = (!text.is_empty()).then(|| Event::Text(text.into()));
            let ops = keyboard.key(
                &key(logical, physical, true, modifiers),
                text.as_ref(),
                false,
            );
            if modifiers.shift {
                assert!(
                    matches!(ops.first(), Some(Operation::KeyPressed(key)) if key.as_u16() == 0x2a)
                );
            }
            assert!(
                matches!(ops.last(), Some(Operation::KeyPressed(key)) if key.as_u16() == expected)
            );
            if let Some(text) = text {
                assert!(keyboard.key(&text, None, false).is_empty());
            }
            let ops = keyboard.key(&key(logical, physical, false, modifiers), None, false);
            assert!(
                matches!(ops.as_slice(), [Operation::KeyReleased(key)] if key.as_u16() == expected)
            );
        }
    }

    #[test]
    fn altgr_uses_right_alt_and_releases_it() {
        let mut keyboard = Keyboard::default();
        let text = Event::Text("€".into());
        let operations = keyboard.key(
            &key(Key::E, Key::E, true, Modifiers::CTRL | Modifiers::ALT),
            Some(&text),
            true,
        );
        assert!(
            matches!(operations.as_slice(), [Operation::KeyPressed(alt), Operation::KeyPressed(e)]
            if alt.as_u16() == 0xe038 && e.as_u16() == 0x12)
        );
        assert!(keyboard.key(&text, None, true).is_empty());
        assert!(
            matches!(keyboard.release_modifiers(Modifiers::NONE, false).as_slice(),
            [Operation::KeyReleased(alt)] if alt.as_u16() == 0xe038)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn abnt2_recovers_extra_scancodes_without_unicode_duplicates() {
        for (logical, release, physical_key, modifiers, text, expected) in [
            (Key::Slash, Key::Slash, None, Modifiers::NONE, "/", 0x73),
            (
                Key::Questionmark,
                Key::Slash,
                None,
                Modifiers::SHIFT,
                "?",
                0x73,
            ),
            (
                Key::Backslash,
                Key::Backslash,
                None,
                Modifiers::NONE,
                "\\",
                0x56,
            ),
            (Key::Pipe, Key::Backslash, None, Modifiers::SHIFT, "|", 0x56),
            (
                Key::Slash,
                Key::Slash,
                Some(Key::Slash),
                Modifiers::NONE,
                "/",
                0xe035,
            ),
            (
                Key::Semicolon,
                Key::Semicolon,
                Some(Key::Slash),
                Modifiers::NONE,
                ";",
                0x35,
            ),
        ] {
            let mut keyboard = Keyboard::default();
            keyboard.set_abnt2(true);
            let event = |key, pressed| Event::Key {
                key,
                physical_key,
                pressed,
                repeat: false,
                modifiers,
            };
            let text = Event::Text(text.into());
            let ops = keyboard.key(&event(logical, true), Some(&text), false);
            let tap = physical_key.is_none();
            let press = if tap {
                assert!(
                    matches!(ops.last(), Some(Operation::KeyReleased(code)) if code.as_u16() == expected)
                );
                ops.get(ops.len() - 2)
            } else {
                ops.last()
            };
            assert!(
                matches!(press, Some(Operation::KeyPressed(code)) if code.as_u16() == expected)
            );
            assert!(keyboard.key(&text, None, false).is_empty());
            let ops = keyboard.key(&event(release, false), None, false);
            if tap {
                assert!(ops.is_empty());
            } else {
                assert!(
                    matches!(ops.as_slice(), [Operation::KeyReleased(code)] if code.as_u16() == expected)
                );
            }
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn abnt2_compose_slash_slash_does_not_leave_any_key_pressed() {
        let mut keyboard = Keyboard::default();
        keyboard.set_abnt2(true);
        let extra_key = |key, pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        // The Compose key and the first slash press do not produce a mapped egui key.
        assert!(
            keyboard
                .key(&extra_key(Key::Slash, false), None, false)
                .is_empty()
        );
        let text = Event::Text("\\".into());
        let ops = keyboard.key(&extra_key(Key::Backslash, true), Some(&text), false);
        assert!(
            matches!(ops.as_slice(), [Operation::KeyPressed(down), Operation::KeyReleased(up)] if down.as_u16() == 0x56 && up == down)
        );
        assert!(keyboard.key(&text, None, false).is_empty());
        assert!(
            keyboard
                .key(&extra_key(Key::Slash, false), None, false)
                .is_empty()
        );
        assert!(keyboard.pressed.is_empty());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn abnt2_releases_keypad_divide_and_semicolon_independently() {
        let mut keyboard = Keyboard::default();
        keyboard.set_abnt2(true);
        let mut send = |logical, pressed| {
            keyboard.key(
                &key(logical, Key::Slash, pressed, Modifiers::NONE),
                None,
                false,
            )
        };
        for (logical, expected) in [(Key::Semicolon, 0x35), (Key::Slash, 0xe035)] {
            assert!(
                matches!(send(logical, true).as_slice(), [Operation::KeyPressed(code)] if code.as_u16() == expected)
            );
        }
        for (logical, expected) in [(Key::Slash, 0xe035), (Key::Semicolon, 0x35)] {
            assert!(
                matches!(send(logical, false).as_slice(), [Operation::KeyReleased(code)] if code.as_u16() == expected)
            );
        }
    }

    #[test]
    fn text_and_ime_commit_use_unicode_without_duplicate_scancodes() {
        let mut keyboard = Keyboard::default();
        let unmatched = Event::Key {
            key: Key::E,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let text = Event::Text("€".into());
        assert!(keyboard.key(&unmatched, Some(&text), false).is_empty());
        assert!(matches!(
            keyboard.key(&text, None, false).as_slice(),
            [
                Operation::UnicodeKeyPressed('€'),
                Operation::UnicodeKeyReleased('€')
            ]
        ));
        let preedit = Event::Ime(egui::ImeEvent::Preedit("e".into()));
        let commit = Event::Ime(egui::ImeEvent::Commit("é".into()));
        assert!(
            keyboard
                .key(
                    &key(Key::E, Key::E, true, Modifiers::NONE),
                    Some(&preedit),
                    false
                )
                .is_empty()
        );
        assert!(keyboard.key(&preedit, None, false).is_empty());
        assert!(
            keyboard
                .key(
                    &key(Key::Enter, Key::Enter, true, Modifiers::NONE),
                    Some(&commit),
                    false
                )
                .is_empty()
        );
        assert!(matches!(
            keyboard.key(&commit, None, false).as_slice(),
            [
                Operation::UnicodeKeyPressed('é'),
                Operation::UnicodeKeyReleased('é')
            ]
        ));
    }
}
