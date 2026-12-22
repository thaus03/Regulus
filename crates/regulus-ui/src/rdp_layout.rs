use regulus_rdp::KeyboardLocks;

const US: u32 = 0x0409;

pub struct ClientKeyboard {
    pub layout: u32,
    #[cfg(target_os = "linux")]
    abnt2: bool,
    #[cfg(target_os = "linux")]
    x11: Option<linux::Keyboard>,
}

impl ClientKeyboard {
    #[cfg(target_os = "linux")]
    pub fn is_abnt2(&self) -> bool {
        self.abnt2
    }

    pub fn locks(&self) -> Option<KeyboardLocks> {
        #[cfg(target_os = "linux")]
        {
            self.x11.as_ref()?.locks()
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                GetKeyState, VK_CAPITAL, VK_KANA, VK_NUMLOCK, VK_SCROLL,
            };
            let toggled = |key| (unsafe { GetKeyState(i32::from(key)) }) & 1 != 0;
            Some(KeyboardLocks {
                scroll: toggled(VK_SCROLL),
                num: toggled(VK_NUMLOCK),
                caps: toggled(VK_CAPITAL),
                kana: toggled(VK_KANA),
            })
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            None
        }
    }

    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            let x11 = linux::Keyboard::open();
            let (layout, abnt2) = x11
                .as_ref()
                .and_then(linux::Keyboard::layout)
                .unwrap_or_else(|| (linux::locale_layout().unwrap_or(US), false));
            Self { layout, abnt2, x11 }
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                GetKeyboardLayout, GetKeyboardLayoutNameW,
            };
            let mut name = [0u16; 9];
            // GetKeyboardLayoutNameW writes the current thread's eight-digit KLID plus NUL.
            let layout = unsafe {
                let language = GetKeyboardLayout(0) as usize as u32 & 0xffff;
                if GetKeyboardLayoutNameW(name.as_mut_ptr()) != 0 {
                    u32::from_str_radix(&String::from_utf16_lossy(&name[..8]), 16)
                        .unwrap_or(language)
                } else {
                    language
                }
            };
            Self {
                layout: if layout == 0 { US } else { layout },
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Self { layout: US }
        }
    }

    pub fn right_alt(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.x11.as_ref().is_some_and(linux::Keyboard::alt_graph)
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_RMENU};
            // Only the high bit represents the key's current down state.
            (unsafe { GetAsyncKeyState(i32::from(VK_RMENU)) }) < 0
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            false
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use regulus_rdp::KeyboardLocks;
    use x11rb::{
        connection::Connection,
        protocol::{
            xkb::{ConnectionExt as _, ID, NameDetail},
            xproto::{AtomEnum, ConnectionExt as _},
        },
        rust_connection::RustConnection,
    };

    pub struct Keyboard {
        connection: RustConnection,
        root: u32,
        level_three_keys: Vec<u8>,
        lock_masks: Option<[u32; 4]>,
    }

    impl Keyboard {
        pub fn open() -> Option<Self> {
            let (connection, screen) = x11rb::connect(None).ok()?;
            let setup = connection.setup();
            let root = setup.roots.get(screen)?.root;
            let first = setup.min_keycode;
            let count = setup.max_keycode.checked_sub(first)?.checked_add(1)?;
            let mapping = connection
                .get_keyboard_mapping(first, count)
                .ok()?
                .reply()
                .ok()?;
            let level_three_keys = if mapping.keysyms_per_keycode == 0 {
                Vec::new()
            } else {
                mapping
                    .keysyms
                    .chunks(usize::from(mapping.keysyms_per_keycode))
                    .zip(first..=setup.max_keycode)
                    .filter_map(|(symbols, code)| symbols.contains(&0xfe03).then_some(code))
                    .collect()
            };
            let lock_masks = connection
                .xkb_use_extension(1, 0)
                .ok()
                .and_then(|reply| reply.reply().ok())
                .filter(|reply| reply.supported)
                .and_then(|_| Self::lock_masks(&connection));
            Some(Self {
                connection,
                root,
                level_three_keys,
                lock_masks,
            })
        }

        fn lock_masks(connection: &RustConnection) -> Option<[u32; 4]> {
            let reply = connection
                .xkb_get_names(ID::USE_CORE_KBD.into(), NameDetail::INDICATOR_NAMES)
                .ok()?
                .reply()
                .ok()?;
            let names = reply.value_list.indicator_names?;
            let bits = (0..u32::BITS)
                .map(|bit| 1 << bit)
                .filter(|mask| reply.indicators & mask != 0);
            let mut masks = [0; 4];
            for (mask, name) in bits.zip(names) {
                let name = connection.get_atom_name(name).ok()?.reply().ok()?.name;
                match name.as_slice() {
                    b"Scroll Lock" => masks[0] = mask,
                    b"Num Lock" => masks[1] = mask,
                    b"Caps Lock" => masks[2] = mask,
                    b"Kana" | b"Kana Lock" => masks[3] = mask,
                    _ => {}
                }
            }
            (masks[2] != 0).then_some(masks)
        }

        pub fn locks(&self) -> Option<KeyboardLocks> {
            let [scroll, num, caps, kana] = self.lock_masks?;
            let state = self
                .connection
                .xkb_get_indicator_state(ID::USE_CORE_KBD.into())
                .ok()?
                .reply()
                .ok()?
                .state;
            Some(KeyboardLocks {
                scroll: state & scroll != 0,
                num: state & num != 0,
                caps: state & caps != 0,
                kana: state & kana != 0,
            })
        }

        pub fn layout(&self) -> Option<(u32, bool)> {
            let atom = self
                .connection
                .intern_atom(true, b"_XKB_RULES_NAMES")
                .ok()?
                .reply()
                .ok()?
                .atom;
            let names = self
                .connection
                .get_property(false, self.root, atom, AtomEnum::STRING, 0, 1024)
                .ok()?
                .reply()
                .ok()?;
            let names = std::str::from_utf8(&names.value).ok()?;
            let group = self.active_group().unwrap_or(0);
            rules_layout(names, group)
        }

        fn active_group(&self) -> Option<usize> {
            let supported = self
                .connection
                .xkb_use_extension(1, 0)
                .ok()?
                .reply()
                .ok()?
                .supported;
            if !supported {
                return None;
            }
            let state = self
                .connection
                .xkb_get_state(ID::USE_CORE_KBD.into())
                .ok()?
                .reply()
                .ok()?;
            Some(usize::from(u8::from(state.group)))
        }

        pub fn alt_graph(&self) -> bool {
            if self.level_three_keys.is_empty() {
                return false;
            }
            self.connection
                .query_keymap()
                .ok()
                .and_then(|reply| reply.reply().ok())
                .is_some_and(|reply| {
                    self.level_three_keys
                        .iter()
                        .any(|code| reply.keys[usize::from(code / 8)] & (1 << (code % 8)) != 0)
                })
        }
    }

    fn rules_layout(names: &str, group: usize) -> Option<(u32, bool)> {
        let mut fields = names.split('\0').skip(2);
        let layout = fields.next()?.split(',').nth(group)?;
        let variant = fields
            .next()
            .unwrap_or("")
            .split(',')
            .nth(group)
            .unwrap_or("");
        let abnt2 = layout == "br" && matches!(variant, "" | "abnt2" | "nodeadkeys");
        Some((xkb_layout(layout, variant)?, abnt2))
    }

    fn xkb_layout(layout: &str, variant: &str) -> Option<u32> {
        Some(match (layout, variant) {
            ("us", "intl" | "alt-intl") => 0x0002_0409,
            ("us", "dvorak") => 0x0001_0409,
            ("us", _) => super::US,
            ("gb", _) => 0x0809,
            ("pt", _) => 0x0816,
            ("br", _) => 0x0001_0416,
            ("de", _) => 0x0407,
            ("ch", "fr" | "fr_nodeadkeys") => 0x100c,
            ("ch", _) => 0x0807,
            ("fr", _) => 0x040c,
            ("ca", "fr" | "fr-legacy") => 0x0c0c,
            ("es", _) => 0x040a,
            ("latam", _) => 0x080a,
            ("it", _) => 0x0410,
            ("nl", _) => 0x0413,
            ("be", _) => 0x080c,
            ("se", _) => 0x041d,
            ("fi", _) => 0x040b,
            ("no", _) => 0x0414,
            ("dk", _) => 0x0406,
            ("pl", _) => 0x0415,
            ("ru", _) => 0x0419,
            ("jp", _) => 0x0411,
            _ => return None,
        })
    }

    pub fn locale_layout() -> Option<u32> {
        ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
            .as_deref()
            .and_then(layout_for_locale)
    }

    fn layout_for_locale(locale: &str) -> Option<u32> {
        let locale = locale.split(['.', '@']).next()?;
        let (language, region) = locale.split_once(['_', '-']).unwrap_or((locale, ""));
        let layout = match (language, region) {
            ("pt", "BR") => "br",
            ("en", "GB") => "gb",
            ("de" | "fr", "CH") => return xkb_layout("ch", language),
            ("fr", "CA") => return xkb_layout("ca", language),
            ("es", "ES" | "") => "es",
            ("es", _) => "latam",
            ("sv", _) => "se",
            ("ja", _) => "jp",
            ("en", _) => "us",
            _ => language,
        };
        xkb_layout(layout, "")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn selects_the_active_xkb_group_and_variant() {
            let rules = "evdev\0pc105\0us,pt\0intl,\0\0";
            assert_eq!(rules_layout(rules, 0), Some((0x0002_0409, false)));
            assert_eq!(rules_layout(rules, 1), Some((0x0816, false)));
            assert_eq!(rules_layout(rules, 2), None);
        }

        #[test]
        fn selects_abnt2_after_the_active_xkb_group_changes() {
            let rules = "evdev\0pc105\0us,br\0intl,abnt2\0\0";
            assert_eq!(rules_layout(rules, 0), Some((0x0002_0409, false)));
            assert_eq!(rules_layout(rules, 1), Some((0x0001_0416, true)));
        }

        #[test]
        fn brazilian_dvorak_is_not_a_standard_abnt2_keymap() {
            let rules = "evdev\0abnt2\0br,br,br\0dvorak,,nodeadkeys\0\0";
            assert_eq!(rules_layout(rules, 0), Some((0x0001_0416, false)));
            assert_eq!(rules_layout(rules, 1), Some((0x0001_0416, true)));
            assert_eq!(rules_layout(rules, 2), Some((0x0001_0416, true)));
        }

        #[test]
        fn maps_locale_regions_when_xkb_is_unavailable() {
            assert_eq!(layout_for_locale("pt_BR.UTF-8"), Some(0x0001_0416));
            assert_eq!(layout_for_locale("en_GB.UTF-8"), Some(0x0809));
            assert_eq!(layout_for_locale("C.UTF-8"), None);
        }
    }
}
