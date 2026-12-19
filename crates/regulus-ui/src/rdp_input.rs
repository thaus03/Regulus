use std::collections::BTreeMap;

use eframe::egui::{self, Event, Key, Modifiers};
use regulus_rdp::{MouseButton, MousePosition, Operation, Scancode};

#[derive(Default)]
pub struct Keyboard {
    pressed: BTreeMap<Key, Scancode>,
    modifiers: Modifiers,
    suppress_shortcut_text: bool,
}

impl Keyboard {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn modifiers(&mut self, modifiers: Modifiers, operations: &mut Vec<Operation>) {
        for (before, after, code) in [
            (self.modifiers.ctrl, modifiers.ctrl, 0x1d),
            (self.modifiers.shift, modifiers.shift, 0x2a),
            (self.modifiers.alt, modifiers.alt, 0x38),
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
    }

    pub fn key(&mut self, event: &Event, next: Option<&Event>) -> Vec<Operation> {
        let suppress_shortcut_text = std::mem::take(&mut self.suppress_shortcut_text);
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
                if !pressed {
                    if let Some(code) = self.pressed.remove(&physical) {
                        operations.push(Operation::KeyReleased(code));
                    }
                } else if let Some((code, printable)) = scancode(physical) {
                    let has_text = matches!(next, Some(Event::Text(_)));
                    let alt_gr_text = modifiers.ctrl && modifiers.alt && has_text;
                    let shortcut = (modifiers.ctrl || modifiers.alt) && !alt_gr_text;
                    if !printable || shortcut {
                        self.modifiers(*modifiers, &mut operations);
                        self.pressed.insert(physical, code);
                        operations.push(Operation::KeyPressed(code));
                        self.suppress_shortcut_text = shortcut && has_text;
                    }
                }
            }
            Event::Text(_) if suppress_shortcut_text => {}
            Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) => {
                self.modifiers(Modifiers::NONE, &mut operations);
                for character in text.chars().filter(|character| !character.is_control()) {
                    operations.extend([
                        Operation::UnicodeKeyPressed(character),
                        Operation::UnicodeKeyReleased(character),
                    ]);
                }
            }
            Event::Copy | Event::Cut => {
                self.modifiers(Modifiers::CTRL, &mut operations);
                let key = Scancode::from_u16(if matches!(event, Event::Copy) {
                    0x2e
                } else {
                    0x2d
                });
                operations.extend([Operation::KeyPressed(key), Operation::KeyReleased(key)]);
                self.modifiers(Modifiers::NONE, &mut operations);
            }
            _ => {}
        }
        operations
    }

    pub fn release_modifiers(&mut self, current: Modifiers) -> Vec<Operation> {
        let mut ops = Vec::new();
        self.modifiers(
            Modifiers {
                ctrl: self.modifiers.ctrl && current.ctrl,
                alt: self.modifiers.alt && current.alt,
                shift: self.modifiers.shift && current.shift,
                ..Modifiers::NONE
            },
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
        self.modifiers(modifiers, operations);
        operations.push(Operation::MouseMove(position));
        operations.push(if pressed {
            Operation::MouseButtonPressed(button)
        } else {
            Operation::MouseButtonReleased(button)
        });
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
                Equals | Plus => 0x0d,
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
    fn shortcuts_use_physical_keys_and_release_even_after_modifier_changes() {
        let mut keyboard = Keyboard::default();
        let press = keyboard.key(&key(Key::A, Key::Q, true, Modifiers::CTRL), None);
        assert!(
            matches!(press.as_slice(), [Operation::KeyPressed(ctrl), Operation::KeyPressed(q)] if ctrl.as_u16() == 0x1d && q.as_u16() == 0x10)
        );
        let release = keyboard.key(&key(Key::A, Key::Q, false, Modifiers::NONE), None);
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
            let keys = keyboard.key(&key(Key::F, Key::F, true, modifier), Some(&text));
            assert!(
                matches!(keys.as_slice(), [Operation::KeyPressed(modifier), Operation::KeyPressed(f)] if modifier.as_u16() == expected && f.as_u16() == 0x21)
            );
            assert!(keyboard.key(&text, None).is_empty());
            assert!(matches!(
                keyboard.key(&text, None).as_slice(),
                [
                    Operation::KeyReleased(_),
                    Operation::UnicodeKeyPressed('f'),
                    Operation::UnicodeKeyReleased('f')
                ]
            ));
        }
    }

    #[test]
    fn text_and_ime_commit_use_unicode_without_duplicate_scancodes() {
        let mut keyboard = Keyboard::default();
        let text = Event::Text("€".into());
        assert!(
            keyboard
                .key(
                    &key(Key::E, Key::E, true, Modifiers::CTRL | Modifiers::ALT),
                    Some(&text)
                )
                .is_empty()
        );
        assert!(matches!(
            keyboard.key(&text, None).as_slice(),
            [
                Operation::UnicodeKeyPressed('€'),
                Operation::UnicodeKeyReleased('€')
            ]
        ));
        assert!(matches!(
            keyboard
                .key(&Event::Ime(egui::ImeEvent::Commit("é".into())), None)
                .as_slice(),
            [
                Operation::UnicodeKeyPressed('é'),
                Operation::UnicodeKeyReleased('é')
            ]
        ));
    }
}
